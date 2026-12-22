#!/usr/bin/env python3
"""Atomically check or bump Grafr workspace and Studio versions in lockstep."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

from classify_release import parse_semver

SECTION_HEADER_RE = re.compile(r"^\s*\[([^\]]+)\]\s*$")
WORKSPACE_VERSION_LINE_RE = re.compile(
    r'^(\s*version\s*=\s*")([^"]+)(".*)$'
)
PINNED_DEP_LINE_RE = re.compile(
    r'^(\s*[A-Za-z0-9_-]+\s*=\s*\{[^}]*\bversion\s*=\s*"=)([^"]+)("[^}]*\bpath\s*=\s*"[^"]+"[^}]*\}.*)$'
)
PINNED_DEP_LINE_RE_PATH_FIRST = re.compile(
    r'^(\s*[A-Za-z0-9_-]+\s*=\s*\{[^}]*\bpath\s*=\s*"[^"]+"[^}]*\bversion\s*=\s*"=)([^"]+)("[^}]*\}.*)$'
)


def check_versions(repo_root: Path) -> str:
    """Validate that Cargo.toml, internal '=' pins, web/package.json, and web/package-lock.json match."""
    errors: list[str] = []

    cargo_path = repo_root / "Cargo.toml"
    cargo_doc = tomllib.loads(cargo_path.read_text(encoding="utf-8"))
    ws_version = cargo_doc.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(ws_version, str) or not ws_version:
        raise ValueError(f"Missing [workspace.package].version in {cargo_path}")

    parse_semver(ws_version, require_v_prefix=False)
    expected_pin = f"={ws_version}"

    ws_deps = cargo_doc.get("workspace", {}).get("dependencies", {})
    if isinstance(ws_deps, dict):
        for name, spec in sorted(ws_deps.items()):
            if isinstance(spec, dict) and "path" in spec and "version" in spec:
                actual_pin = spec.get("version")
                if actual_pin != expected_pin:
                    errors.append(
                        f"Cargo.toml [workspace.dependencies].{name}.version is {actual_pin!r}, expected {expected_pin!r}"
                    )

    web_pkg_path = repo_root / "web" / "package.json"
    web_pkg = json.loads(web_pkg_path.read_text(encoding="utf-8"))
    if web_pkg.get("version") != ws_version:
        errors.append(
            f"web/package.json version is {web_pkg.get('version')!r}, expected {ws_version!r}"
        )

    web_lock_path = repo_root / "web" / "package-lock.json"
    web_lock = json.loads(web_lock_path.read_text(encoding="utf-8"))
    if web_lock.get("version") != ws_version:
        errors.append(
            f"web/package-lock.json root version is {web_lock.get('version')!r}, expected {ws_version!r}"
        )
    root_pkg_entry = web_lock.get("packages", {}).get("")
    if not isinstance(root_pkg_entry, dict) or root_pkg_entry.get("version") != ws_version:
        actual_root_pkg = (
            root_pkg_entry.get("version") if isinstance(root_pkg_entry, dict) else None
        )
        errors.append(
            f'web/package-lock.json packages[""].version is {actual_root_pkg!r}, expected {ws_version!r}'
        )

    if errors:
        raise ValueError("Version consistency check failed:\n- " + "\n- ".join(errors))

    return ws_version


def update_cargo_toml_text(raw: str, new_version: str) -> tuple[str, int]:
    """Update [workspace.package].version and internal pinned workspace dependencies."""
    lines = raw.splitlines(keepends=True)
    current_section: str | None = None
    updated_lines: list[str] = []
    replacements = 0
    ws_pkg_updated = False

    for line in lines:
        header_match = SECTION_HEADER_RE.match(line.rstrip("\r\n"))
        if header_match:
            current_section = header_match.group(1).strip()
            updated_lines.append(line)
            continue

        ending = ""
        body = line
        if line.endswith("\r\n"):
            body, ending = line[:-2], "\r\n"
        elif line.endswith("\n"):
            body, ending = line[:-1], "\n"

        if current_section == "workspace.package" and not ws_pkg_updated:
            m = WORKSPACE_VERSION_LINE_RE.match(body)
            if m:
                body = f"{m.group(1)}{new_version}{m.group(3)}"
                ws_pkg_updated = True
                replacements += 1
        elif current_section == "workspace.dependencies":
            m = PINNED_DEP_LINE_RE.match(body) or PINNED_DEP_LINE_RE_PATH_FIRST.match(body)
            if m:
                body = f"{m.group(1)}{new_version}{m.group(3)}"
                replacements += 1

        updated_lines.append(body + ending)

    if not ws_pkg_updated:
        raise ValueError("Could not locate `version = \"...\"` in [workspace.package] of Cargo.toml")

    new_raw = "".join(updated_lines)
    reparsed = tomllib.loads(new_raw)
    actual_ws_version = reparsed.get("workspace", {}).get("package", {}).get("version")
    if actual_ws_version != new_version:
        raise ValueError(
            f"Post-update Cargo.toml validation failed: got {actual_ws_version!r}, expected {new_version!r}"
        )
    expected_pin = f"={new_version}"
    for name, spec in sorted(reparsed.get("workspace", {}).get("dependencies", {}).items()):
        if isinstance(spec, dict) and "path" in spec and "version" in spec:
            if spec.get("version") != expected_pin:
                raise ValueError(
                    f"Post-update Cargo.toml pin mismatch for {name}: got {spec.get('version')!r}, expected {expected_pin!r}"
                )

    return new_raw, replacements


def update_json_version(path: Path, new_version: str, *, is_lockfile: bool) -> str:
    data = json.loads(path.read_text(encoding="utf-8"))
    data["version"] = new_version
    if is_lockfile:
        packages = data.get("packages")
        if not isinstance(packages, dict) or not isinstance(packages.get(""), dict):
            raise ValueError(f'Missing packages[""] object in {path}')
        packages[""]["version"] = new_version
    return json.dumps(data, indent=2, ensure_ascii=False) + "\n"


def bump_version(
    repo_root: Path, new_version: str, *, dry_run: bool, skip_cargo_lock: bool
) -> None:
    parse_semver(new_version, require_v_prefix=False)

    cargo_path = repo_root / "Cargo.toml"
    web_pkg_path = repo_root / "web" / "package.json"
    web_lock_path = repo_root / "web" / "package-lock.json"

    new_cargo, count = update_cargo_toml_text(
        cargo_path.read_text(encoding="utf-8"), new_version
    )
    new_web_pkg = update_json_version(web_pkg_path, new_version, is_lockfile=False)
    new_web_lock = update_json_version(web_lock_path, new_version, is_lockfile=True)

    if dry_run:
        print(
            f"[dry-run] Would bump Cargo.toml ({count} version fields), "
            f"web/package.json, and web/package-lock.json to {new_version}"
        )
        if not skip_cargo_lock:
            print("[dry-run] Would run: cargo update --workspace --offline")
        return

    cargo_path.write_text(new_cargo, encoding="utf-8")
    web_pkg_path.write_text(new_web_pkg, encoding="utf-8")
    web_lock_path.write_text(new_web_lock, encoding="utf-8")

    if not skip_cargo_lock:
        subprocess.run(
            ["cargo", "update", "--workspace", "--offline"],
            cwd=repo_root,
            check=True,
        )

    verified = check_versions(repo_root)
    print(f"Bumped workspace and Studio manifests to {verified}")


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "new_version",
        nargs="?",
        help="Target SemVer version without leading 'v' (e.g. 0.2.0-dev, 0.2.0-rc.1, 0.2.0).",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify all manifests match without modifying files.",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path("."),
        help="Repository root directory (default: current directory).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate and report changes without writing files.",
    )
    parser.add_argument(
        "--skip-cargo-lock",
        action="store_true",
        help="Skip running `cargo update --workspace --offline`.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    repo_root = args.repo_root.resolve()

    try:
        if args.check:
            if args.new_version is not None:
                raise ValueError("Do not pass <new_version> together with --check")
            version = check_versions(repo_root)
            print(f"Version manifests are consistent at {version}")
            return 0

        if not args.new_version:
            raise ValueError("Specify <new_version> or --check")

        bump_version(
            repo_root,
            args.new_version,
            dry_run=args.dry_run,
            skip_cargo_lock=args.skip_cargo_lock,
        )
        return 0
    except (ValueError, OSError, subprocess.CalledProcessError, tomllib.TOMLDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

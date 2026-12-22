#!/usr/bin/env python3
"""Classify a SemVer release tag and validate release invariants for Grafr CI."""

from __future__ import annotations

import argparse
import functools
import json
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

STRICT_SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?$"
)


@dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    prerelease: tuple[str, ...] = ()

    @property
    def is_prerelease(self) -> bool:
        return bool(self.prerelease)

    @property
    def version_str(self) -> str:
        base = f"{self.major}.{self.minor}.{self.patch}"
        if self.prerelease:
            return f"{base}-{'.'.join(self.prerelease)}"
        return base

    @property
    def tag_str(self) -> str:
        return f"v{self.version_str}"

    @property
    def release_branch(self) -> str:
        return f"release/{self.major}.{self.minor}"

    @property
    def minor_line(self) -> str:
        return f"{self.major}.{self.minor}"


def parse_semver(raw: str, *, require_v_prefix: bool = False) -> SemVer:
    """Parse a strict SemVer 2.0.0 version (without build metadata)."""
    if require_v_prefix:
        if not raw.startswith("v"):
            raise ValueError(f"Release tag must start with 'v': {raw!r}")
        text = raw[1:]
    else:
        if raw.startswith("v"):
            raise ValueError(f"Version must not include leading 'v': {raw!r}")
        text = raw

    match = STRICT_SEMVER_RE.fullmatch(text)
    if not match:
        raise ValueError(f"Invalid strict SemVer 2.0.0 value: {raw!r}")

    major, minor, patch = int(match.group(1)), int(match.group(2)), int(match.group(3))
    pre_raw = match.group(4)
    prerelease: tuple[str, ...] = ()
    if pre_raw is not None:
        parts = pre_raw.split(".")
        for part in parts:
            if not part:
                raise ValueError(f"Empty prerelease identifier in SemVer: {raw!r}")
            if part.isdigit() and len(part) > 1 and part.startswith("0"):
                raise ValueError(
                    f"Leading zero in numeric prerelease identifier {part!r}: {raw!r}"
                )
        prerelease = tuple(parts)

    return SemVer(major=major, minor=minor, patch=patch, prerelease=prerelease)


def compare_semver(a: SemVer, b: SemVer) -> int:
    """Compare two SemVer values according to SemVer 2.0.0 precedence rules."""
    for left, right in ((a.major, b.major), (a.minor, b.minor), (a.patch, b.patch)):
        if left != right:
            return -1 if left < right else 1

    if not a.prerelease and not b.prerelease:
        return 0
    if not a.prerelease:
        return 1
    if not b.prerelease:
        return -1

    for left, right in zip(a.prerelease, b.prerelease):
        if left == right:
            continue
        left_num = left.isdigit()
        right_num = right.isdigit()
        if left_num and right_num:
            li, ri = int(left), int(right)
            if li != ri:
                return -1 if li < ri else 1
        elif left_num != right_num:
            return -1 if left_num else 1
        else:
            return -1 if left < right else 1

    if len(a.prerelease) == len(b.prerelease):
        return 0
    return -1 if len(a.prerelease) < len(b.prerelease) else 1


def semver_sort_key(ver: SemVer):
    return functools.cmp_to_key(compare_semver)(ver)


def git_list_tags(repo_root: Path) -> list[str]:
    result = subprocess.run(
        ["git", "tag", "--list", "v*"],
        cwd=repo_root,
        check=True,
        capture_output=True,
        text=True,
    )
    return [line.strip() for line in result.stdout.splitlines() if line.strip()]


def parse_existing_semver_tags(raw_tags: list[str]) -> list[SemVer]:
    parsed: list[SemVer] = []
    for raw in raw_tags:
        try:
            parsed.append(parse_semver(raw, require_v_prefix=True))
        except ValueError:
            continue
    return parsed


def classify_release(tag: str, existing_tags: list[str]) -> dict[str, object]:
    """Compute release metadata and per-channel publish gates."""
    target = parse_semver(tag, require_v_prefix=True)
    parsed_existing = parse_existing_semver_tags(existing_tags)

    stable_existing = [v for v in parsed_existing if not v.is_prerelease]
    max_stable = max(stable_existing, key=semver_sort_key) if stable_existing else None

    is_prerelease = target.is_prerelease
    if is_prerelease:
        is_highest_stable = False
    elif max_stable is None:
        is_highest_stable = True
    else:
        is_highest_stable = compare_semver(target, max_stable) >= 0

    older_all = [v for v in parsed_existing if compare_semver(v, target) < 0]
    older_stable = [v for v in stable_existing if compare_semver(v, target) < 0]

    previous: SemVer | None = None
    if is_prerelease:
        same_tuple = [
            v
            for v in older_all
            if (v.major, v.minor, v.patch) == (target.major, target.minor, target.patch)
        ]
        if same_tuple:
            previous = max(same_tuple, key=semver_sort_key)
        elif older_stable:
            previous = max(older_stable, key=semver_sort_key)
    elif target.patch > 0:
        same_minor = [
            v
            for v in older_stable
            if (v.major, v.minor) == (target.major, target.minor)
        ]
        if same_minor:
            previous = max(same_minor, key=semver_sort_key)
        elif older_stable:
            previous = max(older_stable, key=semver_sort_key)
    elif older_stable:
        previous = max(older_stable, key=semver_sort_key)

    def tf(flag: bool) -> str:
        return "true" if flag else "false"

    return {
        "tag": target.tag_str,
        "version": target.version_str,
        "major": target.major,
        "minor": target.minor,
        "patch": target.patch,
        "prerelease": ".".join(target.prerelease),
        "release_branch": target.release_branch,
        "is_prerelease": is_prerelease,
        "is_highest_stable": is_highest_stable,
        "previous_tag": previous.tag_str if previous is not None else "",
        "make_latest": tf(is_highest_stable),
        "build_linux_packages": tf(not is_prerelease),
        "publish_homebrew": tf(is_highest_stable),
        "publish_scoop": tf(is_highest_stable),
        "publish_arch": tf(is_highest_stable),
        "publish_apt": tf(not is_prerelease),
        "publish_rpm": tf(not is_prerelease),
        "publish_crates_io": tf(not is_prerelease),
    }


def read_workspace_version(repo_root: Path) -> str:
    cargo_path = repo_root / "Cargo.toml"
    doc = tomllib.loads(cargo_path.read_text(encoding="utf-8"))
    version = doc.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str) or not version:
        raise ValueError(f"Missing [workspace.package].version in {cargo_path}")
    return version


def verify_manifests(repo_root: Path, expected_version: str) -> None:
    """Fail if Cargo.toml workspace version, internal '=' pins, or web/package.json drift."""
    errors: list[str] = []

    cargo_path = repo_root / "Cargo.toml"
    cargo_doc = tomllib.loads(cargo_path.read_text(encoding="utf-8"))
    ws_version = cargo_doc.get("workspace", {}).get("package", {}).get("version")
    if ws_version != expected_version:
        errors.append(
            f"Cargo.toml [workspace.package].version is {ws_version!r}, expected {expected_version!r}"
        )

    expected_pin = f"={expected_version}"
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
    web_version = web_pkg.get("version")
    if web_version != expected_version:
        errors.append(
            f"web/package.json version is {web_version!r}, expected {expected_version!r}"
        )

    if errors:
        raise ValueError("Release manifest version mismatch:\n- " + "\n- ".join(errors))


def verify_branch_ancestry(
    repo_root: Path, release_branch: str, commit: str, remote: str
) -> None:
    """Fail unless commit is an ancestor of the expected release branch ref."""
    if remote:
        branch_ref = f"refs/remotes/{remote}/{release_branch}"
        display_branch = f"{remote}/{release_branch}"
    else:
        branch_ref = f"refs/heads/{release_branch}"
        display_branch = release_branch

    exists = subprocess.run(
        ["git", "show-ref", "--verify", "--quiet", branch_ref],
        cwd=repo_root,
        check=False,
    )
    if exists.returncode != 0:
        raise ValueError(
            f"Release branch {display_branch!r} ({branch_ref}) does not exist. "
            f"Create and push {release_branch!r} from main before tagging this release line."
        )

    ancestor = subprocess.run(
        ["git", "merge-base", "--is-ancestor", commit, branch_ref],
        cwd=repo_root,
        check=False,
    )
    if ancestor.returncode != 0:
        raise ValueError(
            f"Commit {commit} is not an ancestor of {display_branch!r}. "
            f"Tag releases from {release_branch!r} (land fixes on main first, then backport if needed)."
        )


def write_github_output(output_path: Path, data: dict[str, object]) -> None:
    lines: list[str] = []
    for key, value in data.items():
        if isinstance(value, bool):
            rendered = "true" if value else "false"
        else:
            rendered = str(value)
        lines.append(f"{key}={rendered}\n")
    with output_path.open("a", encoding="utf-8") as fh:
        fh.writelines(lines)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--tag",
        help="Release tag (e.g. v0.1.2 or v0.2.0-rc.1). Defaults to v<workspace.package.version>.",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path("."),
        help="Repository root directory (default: current directory).",
    )
    parser.add_argument(
        "--existing-tags",
        action="append",
        default=None,
        help="Override Git tag discovery (repeatable or comma-separated list).",
    )
    parser.add_argument(
        "--verify-manifests",
        action="store_true",
        help="Verify Cargo.toml workspace version, internal '=' pins, and web/package.json match the tag.",
    )
    parser.add_argument(
        "--verify-branch-ancestry",
        action="store_true",
        help="Verify --commit is an ancestor of release/<major>.<minor>.",
    )
    parser.add_argument(
        "--commit",
        default="HEAD",
        help="Commitish to verify for branch ancestry (default: HEAD).",
    )
    parser.add_argument(
        "--remote",
        default="origin",
        help="Git remote name containing release/* branches (use empty string '' for local refs/heads).",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=None,
        help="Append key=value outputs to the given GITHUB_OUTPUT file.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    repo_root = args.repo_root.resolve()

    try:
        tag = args.tag
        if not tag:
            tag = f"v{read_workspace_version(repo_root)}"

        if args.existing_tags is not None:
            existing_tags: list[str] = []
            for entry in args.existing_tags:
                for item in entry.split(","):
                    stripped = item.strip()
                    if stripped:
                        existing_tags.append(stripped)
        else:
            existing_tags = git_list_tags(repo_root)

        result = classify_release(tag, existing_tags)

        if args.verify_manifests:
            verify_manifests(repo_root, str(result["version"]))

        if args.verify_branch_ancestry:
            verify_branch_ancestry(
                repo_root,
                str(result["release_branch"]),
                args.commit,
                args.remote,
            )

        if args.github_output is not None:
            write_github_output(args.github_output, result)

        print(json.dumps(result, indent=2))
        return 0
    except (ValueError, OSError, subprocess.CalledProcessError, tomllib.TOMLDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

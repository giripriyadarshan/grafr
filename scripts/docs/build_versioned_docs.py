#!/usr/bin/env python3
"""Assemble stateless multi-version mdBook documentation for GitHub Pages."""

from __future__ import annotations

import argparse
import html
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlparse

RELEASE_SCRIPTS_DIR = Path(__file__).resolve().parent.parent / "release"
if str(RELEASE_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(RELEASE_SCRIPTS_DIR))

from classify_release import (  # noqa: E402
    SemVer,
    compare_semver,
    git_list_tags,
    parse_existing_semver_tags,
)

ASSETS_DIR = Path(__file__).resolve().parent / "assets"
MARKER_COMMENT = "<!-- grafr-version-switcher -->"
REPO_SLUG = "giripriyadarshan/grafr"


@dataclass(frozen=True)
class VersionTarget:
    id: str
    dir_name: str
    label: str
    status: str  # "latest" | "maintained" | "eol" | "dev" | "preview"
    ref: str
    edit_branch: str
    latest_tag: str | None
    aliases: tuple[str, ...] = ()
    noindex: bool = False


def validate_manifest(manifest: object) -> dict[str, object]:
    if not isinstance(manifest, dict):
        raise ValueError("docs/versions.json must be a JSON object")

    base_url = manifest.get("base_url")
    if (
        not isinstance(base_url, str)
        or not base_url.startswith("/")
        or not base_url.endswith("/")
    ):
        raise ValueError(
            f"docs/versions.json base_url must start and end with '/': {base_url!r}"
        )

    canonical_origin = manifest.get("canonical_origin")
    if not isinstance(canonical_origin, str):
        raise ValueError("docs/versions.json canonical_origin must be a string URL")
    parsed = urlparse(canonical_origin)
    if parsed.scheme not in ("http", "https") or not parsed.netloc:
        raise ValueError(
            f"docs/versions.json canonical_origin must be a valid HTTP(S) URL: {canonical_origin!r}"
        )

    for key in ("eol_lines", "exclude_lines"):
        val = manifest.get(key, [])
        if not isinstance(val, list) or not all(isinstance(x, str) for x in val):
            raise ValueError(f"docs/versions.json {key} must be a list of strings")

    pinned_refs = manifest.get("pinned_refs", {})
    if not isinstance(pinned_refs, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in pinned_refs.items()
    ):
        raise ValueError(
            "docs/versions.json pinned_refs must be an object mapping strings to strings"
        )

    dev = manifest.get("dev", {})
    if not isinstance(dev, dict):
        raise ValueError("docs/versions.json dev must be an object")
    if "enabled" in dev and not isinstance(dev["enabled"], bool):
        raise ValueError("docs/versions.json dev.enabled must be a boolean")

    return manifest


def git_ref_exists(repo_root: Path, ref: str) -> bool:
    result = subprocess.run(
        ["git", "show-ref", "--verify", "--quiet", ref],
        cwd=repo_root,
        check=False,
    )
    return result.returncode == 0


def git_commit_exists(repo_root: Path, rev: str) -> bool:
    result = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}"],
        cwd=repo_root,
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return result.returncode == 0


def resolve_branch_ref(repo_root: Path, branch_name: str) -> tuple[str | None, bool]:
    """Return (git_ref, branch_exists) preferring origin/<branch> then local <branch>."""
    remote_ref = f"refs/remotes/origin/{branch_name}"
    if git_ref_exists(repo_root, remote_ref):
        return remote_ref, True
    local_ref = f"refs/heads/{branch_name}"
    if git_ref_exists(repo_root, local_ref):
        return local_ref, True
    return None, False


def discover_versions(repo_root: Path, manifest: dict[str, object]) -> list[VersionTarget]:
    base_url = str(manifest["base_url"])
    eol_lines = set(manifest.get("eol_lines", []))  # type: ignore[arg-type]
    exclude_lines = set(manifest.get("exclude_lines", []))  # type: ignore[arg-type]
    pinned_refs: dict[str, str] = manifest.get("pinned_refs", {})  # type: ignore[assignment]
    dev_cfg: dict[str, object] = manifest.get("dev", {})  # type: ignore[assignment]

    all_tags = parse_existing_semver_tags(git_list_tags(repo_root))
    stable_tags = [t for t in all_tags if not t.is_prerelease]

    by_line: dict[tuple[int, int], SemVer] = {}
    for tag in stable_tags:
        key = (tag.major, tag.minor)
        if f"{tag.major}.{tag.minor}" in exclude_lines:
            continue
        prev = by_line.get(key)
        if prev is None or compare_semver(tag, prev) > 0:
            by_line[key] = tag

    sorted_keys = sorted(by_line.keys(), reverse=True)

    # First non-EOL minor line is marked "latest".
    latest_key: tuple[int, int] | None = None
    for key in sorted_keys:
        line = f"{key[0]}.{key[1]}"
        if line not in eol_lines:
            latest_key = key
            break

    targets: list[VersionTarget] = []

    if dev_cfg.get("enabled", True):
        dev_id = str(dev_cfg.get("id", "dev"))
        dev_label = str(dev_cfg.get("label", "dev (main)"))
        dev_branch = str(dev_cfg.get("ref", "main"))
        dev_edit_branch = str(dev_cfg.get("edit_branch", dev_branch))
        resolved_dev_ref, _ = resolve_branch_ref(repo_root, dev_branch)
        if resolved_dev_ref is None:
            resolved_dev_ref = "HEAD"
        targets.append(
            VersionTarget(
                id=dev_id,
                dir_name=dev_id,
                label=dev_label,
                status="dev",
                ref=resolved_dev_ref,
                edit_branch=dev_edit_branch,
                latest_tag=None,
                aliases=(),
                noindex=True,
            )
        )

    for key in sorted_keys:
        line = f"{key[0]}.{key[1]}"
        version_id = f"v{line}"
        latest_tag = by_line[key].tag_str
        release_branch = f"release/{line}"

        branch_ref, branch_exists = resolve_branch_ref(repo_root, release_branch)
        if version_id in pinned_refs:
            ref = pinned_refs[version_id]
        elif branch_ref is not None:
            ref = branch_ref
        else:
            ref = f"refs/tags/{latest_tag}"

        edit_branch = release_branch if branch_exists else "main"

        if line in eol_lines:
            status = "eol"
            label = f"{version_id} ({latest_tag}, EOL)"
            aliases: tuple[str, ...] = ()
            noindex = True
        elif key == latest_key:
            status = "latest"
            label = f"{version_id} (latest — {latest_tag})"
            aliases = (f"{base_url}latest/",)
            noindex = False
        else:
            status = "maintained"
            label = f"{version_id} ({latest_tag})"
            aliases = ()
            noindex = False

        targets.append(
            VersionTarget(
                id=version_id,
                dir_name=version_id,
                label=label,
                status=status,
                ref=ref,
                edit_branch=edit_branch,
                latest_tag=latest_tag,
                aliases=aliases,
                noindex=noindex,
            )
        )

    return targets


def inject_switcher_html(
    book_dir: Path,
    *,
    base_url: str,
    version_id: str,
    noindex: bool,
) -> None:
    """Idempotently inject stylesheet, optional noindex meta tag, and switcher script."""
    escaped_base = html.escape(base_url, quote=True)
    escaped_ver = html.escape(version_id, quote=True)

    head_parts = [
        MARKER_COMMENT,
        f'<link rel="stylesheet" href="{escaped_base}assets/version-switcher.css">',
    ]
    if noindex:
        head_parts.append('<meta name="robots" content="noindex">')
    head_snippet = "\n    ".join(head_parts) + "\n</head>"

    body_snippet = (
        f"{MARKER_COMMENT}\n"
        f'<script defer src="{escaped_base}assets/version-switcher.js" '
        f'data-grafr-version="{escaped_ver}" data-grafr-base="{escaped_base}"></script>\n'
        "</body>"
    )

    for html_path in sorted(book_dir.rglob("*.html")):
        content = html_path.read_text(encoding="utf-8")
        if MARKER_COMMENT in content:
            continue
        updated = re.sub(r"</head>", lambda _m: head_snippet, content, count=1, flags=re.I)
        updated = re.sub(r"</body>", lambda _m: body_snippet, updated, count=1, flags=re.I)
        if updated != content:
            html_path.write_text(updated, encoding="utf-8")


def run_mdbook_build(
    *,
    mdbook_bin: str,
    book_root: Path,
    dest_dir: Path,
    site_url: str,
    edit_branch: str,
) -> None:
    book_toml = book_root / "book.toml"
    if not book_toml.is_file():
        raise FileNotFoundError(f"Expected mdBook config at {book_toml}")

    dest_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["MDBOOK_OUTPUT__HTML__SITE_URL"] = site_url
    env["MDBOOK_OUTPUT__HTML__EDIT_URL_TEMPLATE"] = (
        f"https://github.com/{REPO_SLUG}/edit/{edit_branch}/docs/book/{{path}}"
    )
    subprocess.run(
        [mdbook_bin, "build", str(book_root), "-d", str(dest_dir)],
        check=True,
        env=env,
    )


def build_from_worktree(
    *,
    repo_root: Path,
    mdbook_bin: str,
    ref: str,
    dest_dir: Path,
    base_url: str,
    site_dir: str,
    version_id: str,
    edit_branch: str,
    noindex: bool,
) -> None:
    if not git_commit_exists(repo_root, ref):
        raise ValueError(f"Git ref does not resolve to a commit: {ref}")

    with tempfile.TemporaryDirectory(prefix="grafr-docs-wt-") as tmp_dir:
        wt_path = Path(tmp_dir) / "wt"
        subprocess.run(
            ["git", "worktree", "add", "--detach", str(wt_path), ref],
            cwd=repo_root,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            run_mdbook_build(
                mdbook_bin=mdbook_bin,
                book_root=wt_path / "docs" / "book",
                dest_dir=dest_dir,
                site_url=f"{base_url}{site_dir}/",
                edit_branch=edit_branch,
            )
            inject_switcher_html(
                dest_dir,
                base_url=base_url,
                version_id=version_id,
                noindex=noindex,
            )
        finally:
            subprocess.run(
                ["git", "worktree", "remove", "--force", str(wt_path)],
                cwd=repo_root,
                check=False,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            subprocess.run(
                ["git", "worktree", "prune"],
                cwd=repo_root,
                check=False,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )


def copy_assets(output_dir: Path) -> None:
    assets_out = output_dir / "assets"
    assets_out.mkdir(parents=True, exist_ok=True)
    for name in ("version-switcher.css", "version-switcher.js"):
        src = ASSETS_DIR / name
        if not src.is_file():
            raise FileNotFoundError(f"Missing switcher asset: {src}")
        shutil.copy2(src, assets_out / name)


def render_root_redirect(
    *,
    canonical_origin: str,
    target_url: str,
    target_label: str,
) -> str:
    canonical = canonical_origin.rstrip("/") + target_url
    escaped_target = html.escape(target_url, quote=True)
    escaped_canonical = html.escape(canonical, quote=True)
    escaped_label = html.escape(target_label)
    target_js = json.dumps(target_url)
    return f"""<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <title>Grafr Documentation</title>
    <link rel="canonical" href="{escaped_canonical}">
    <meta http-equiv="refresh" content="0; url={escaped_target}">
    <script>
      (function () {{
        var target = {target_js} + (window.location.search || "") + (window.location.hash || "");
        window.location.replace(target);
      }})();
    </script>
  </head>
  <body>
    <p>Redirecting to <a href="{escaped_target}">{escaped_label}</a>&hellip;</p>
  </body>
</html>
"""


def render_404_page(
    *,
    base_url: str,
    default_prefix: str,
    known_prefixes: list[str],
    version_entries: list[dict[str, object]],
) -> str:
    links_html = "\n".join(
        f'      <li><a href="{html.escape(str(entry["url"]), quote=True)}">{html.escape(str(entry["label"]))}</a></li>'
        for entry in version_entries
    )
    base_js = json.dumps(base_url)
    default_js = json.dumps(default_prefix)
    prefixes_js = json.dumps(known_prefixes)
    return f"""<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>Page not found — Grafr Documentation</title>
    <script>
      (function () {{
        var base = {base_js};
        var defaultPrefix = {default_js};
        var prefixes = {prefixes_js};
        var path = window.location.pathname || "/";
        if (!path.startsWith(base) || path === base) {{
          return;
        }}
        var hasPrefix = prefixes.some(function (p) {{
          return path === p.slice(0, -1) || path.startsWith(p);
        }});
        if (!hasPrefix) {{
          var rel = path.slice(base.length).replace(/^\\/+/, "");
          if (rel && !rel.startsWith("assets/") && rel !== "versions.json" && rel !== "404.html") {{
            var target = defaultPrefix + rel + (window.location.search || "") + (window.location.hash || "");
            window.location.replace(target);
          }}
        }}
      }})();
    </script>
    <style>
      body {{
        font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
        max-width: 42rem;
        margin: 4rem auto;
        padding: 0 1.25rem;
        line-height: 1.6;
        color: #1f2933;
      }}
      a {{ color: #2b79a2; }}
      ul {{ padding-left: 1.25rem; }}
    </style>
  </head>
  <body>
    <h1>Page not found</h1>
    <p>That documentation page does not exist at this URL. Choose a version below:</p>
    <ul>
{links_html}
    </ul>
  </body>
</html>
"""


def build_versions_manifest_payload(
    *,
    base_url: str,
    canonical_origin: str,
    targets: list[VersionTarget],
) -> dict[str, object]:
    latest = next((t for t in targets if t.status == "latest"), None)
    entries: list[dict[str, object]] = []
    for t in targets:
        entries.append(
            {
                "id": t.id,
                "label": t.label,
                "url": f"{base_url}{t.dir_name}/",
                "status": t.status,
                "latest_tag": t.latest_tag,
                "edit_branch": t.edit_branch,
                "aliases": list(t.aliases),
            }
        )
    return {
        "base_url": base_url,
        "canonical_origin": canonical_origin,
        "latest_id": latest.id if latest else None,
        "latest_url": f"{base_url}latest/" if latest else f"{base_url}dev/",
        "versions": entries,
    }


def build_full_site(
    *,
    repo_root: Path,
    manifest: dict[str, object],
    output_dir: Path,
    mdbook_bin: str,
    dev_from_working_tree: bool,
) -> None:
    base_url = str(manifest["base_url"])
    canonical_origin = str(manifest["canonical_origin"])

    targets = discover_versions(repo_root, manifest)
    if not targets:
        raise ValueError("No documentation versions discovered from Git tags or dev config")

    if output_dir.exists():
        shutil.rmtree(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)

    for target in targets:
        dest = output_dir / target.dir_name
        if target.status == "dev" and dev_from_working_tree:
            run_mdbook_build(
                mdbook_bin=mdbook_bin,
                book_root=repo_root / "docs" / "book",
                dest_dir=dest,
                site_url=f"{base_url}{target.dir_name}/",
                edit_branch=target.edit_branch,
            )
            inject_switcher_html(
                dest,
                base_url=base_url,
                version_id=target.id,
                noindex=target.noindex,
            )
        else:
            build_from_worktree(
                repo_root=repo_root,
                mdbook_bin=mdbook_bin,
                ref=target.ref,
                dest_dir=dest,
                base_url=base_url,
                site_dir=target.dir_name,
                version_id=target.id,
                edit_branch=target.edit_branch,
                noindex=target.noindex,
            )

    latest_target = next((t for t in targets if t.status == "latest"), None)
    if latest_target is not None:
        latest_dest = output_dir / "latest"
        build_from_worktree(
            repo_root=repo_root,
            mdbook_bin=mdbook_bin,
            ref=latest_target.ref,
            dest_dir=latest_dest,
            base_url=base_url,
            site_dir="latest",
            version_id=latest_target.id,
            edit_branch=latest_target.edit_branch,
            noindex=False,
        )
        default_prefix = f"{base_url}latest/"
        default_label = f"Grafr Documentation ({latest_target.label})"
    else:
        default_target = targets[0]
        default_prefix = f"{base_url}{default_target.dir_name}/"
        default_label = f"Grafr Documentation ({default_target.label})"

    copy_assets(output_dir)

    payload = build_versions_manifest_payload(
        base_url=base_url,
        canonical_origin=canonical_origin,
        targets=targets,
    )
    (output_dir / "versions.json").write_text(
        json.dumps(payload, indent=2) + "\n", encoding="utf-8"
    )
    (output_dir / ".nojekyll").write_text("", encoding="utf-8")
    (output_dir / "index.html").write_text(
        render_root_redirect(
            canonical_origin=canonical_origin,
            target_url=default_prefix,
            target_label=default_label,
        ),
        encoding="utf-8",
    )

    known_prefixes = [f"{base_url}{t.dir_name}/" for t in targets]
    if latest_target is not None:
        known_prefixes.append(f"{base_url}latest/")
    (output_dir / "404.html").write_text(
        render_404_page(
            base_url=base_url,
            default_prefix=default_prefix,
            known_prefixes=known_prefixes,
            version_entries=payload["versions"],  # type: ignore[arg-type]
        ),
        encoding="utf-8",
    )


def build_pr_preview(
    *,
    repo_root: Path,
    manifest: dict[str, object],
    output_dir: Path,
    mdbook_bin: str,
) -> None:
    if output_dir.exists():
        shutil.rmtree(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)

    base_url = "/"
    preview_dir = output_dir / "preview"
    run_mdbook_build(
        mdbook_bin=mdbook_bin,
        book_root=repo_root / "docs" / "book",
        dest_dir=preview_dir,
        site_url="/preview/",
        edit_branch="main",
    )
    inject_switcher_html(
        preview_dir,
        base_url=base_url,
        version_id="preview",
        noindex=True,
    )
    copy_assets(output_dir)

    payload = {
        "base_url": base_url,
        "canonical_origin": str(manifest["canonical_origin"]),
        "latest_id": None,
        "latest_url": "/preview/",
        "versions": [
            {
                "id": "preview",
                "label": "PR preview",
                "url": "/preview/",
                "status": "dev",
                "latest_tag": None,
                "edit_branch": "main",
                "aliases": [],
            }
        ],
    }
    (output_dir / "versions.json").write_text(
        json.dumps(payload, indent=2) + "\n", encoding="utf-8"
    )
    (output_dir / ".nojekyll").write_text("", encoding="utf-8")
    (output_dir / "index.html").write_text(
        render_root_redirect(
            canonical_origin=str(manifest["canonical_origin"]),
            target_url="/preview/",
            target_label="Grafr Documentation (PR preview)",
        ),
        encoding="utf-8",
    )

    for required in (preview_dir / "index.html", preview_dir / "404.html"):
        if not required.is_file():
            raise FileNotFoundError(f"Expected PR preview output at {required}")


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="Output directory for assembled static site.",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path("."),
        help="Repository root directory (default: current directory).",
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=None,
        help="Path to versions.json manifest (default: <repo-root>/docs/versions.json).",
    )
    parser.add_argument(
        "--mdbook",
        default="mdbook",
        help="Path or name of mdBook binary (default: mdbook).",
    )
    parser.add_argument(
        "--pr-preview",
        action="store_true",
        help="Validate docs/versions.json and build only the working tree into <output>/preview/.",
    )
    parser.add_argument(
        "--dev-from-working-tree",
        action="store_true",
        help="Build the 'dev' version directly from the working tree instead of a git worktree.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    repo_root = args.repo_root.resolve()
    manifest_path = (args.manifest or (repo_root / "docs" / "versions.json")).resolve()
    output_dir = args.output.resolve()

    try:
        manifest = validate_manifest(json.loads(manifest_path.read_text(encoding="utf-8")))
        if args.pr_preview:
            build_pr_preview(
                repo_root=repo_root,
                manifest=manifest,
                output_dir=output_dir,
                mdbook_bin=args.mdbook,
            )
        else:
            build_full_site(
                repo_root=repo_root,
                manifest=manifest,
                output_dir=output_dir,
                mdbook_bin=args.mdbook,
                dev_from_working_tree=args.dev_from_working_tree,
            )
        return 0
    except (ValueError, OSError, json.JSONDecodeError, subprocess.CalledProcessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

"""Unit and integration tests for release classification, version bumping, and versioned docs."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
RELEASE_SCRIPTS = REPO_ROOT / "scripts" / "release"
DOCS_SCRIPTS = REPO_ROOT / "scripts" / "docs"

for _p in (str(RELEASE_SCRIPTS), str(DOCS_SCRIPTS)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import bump_version  # noqa: E402
import build_versioned_docs  # noqa: E402
import classify_release  # noqa: E402


def _git(cwd: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip()


def _init_sha256_repo(path: Path) -> None:
    _git(path, "init", "--object-format=sha256", "-b", "main")
    _git(path, "config", "user.name", "Test User")
    _git(path, "config", "user.email", "test@example.com")
    _git(path, "config", "commit.gpgsign", "false")


class TestClassifyRelease(unittest.TestCase):
    def test_strict_semver_parsing_and_rejection(self) -> None:
        v = classify_release.parse_semver("v1.2.3-rc.1", require_v_prefix=True)
        self.assertEqual((v.major, v.minor, v.patch), (1, 2, 3))
        self.assertEqual(v.prerelease, ("rc", "1"))
        self.assertTrue(v.is_prerelease)
        self.assertEqual(v.release_branch, "release/1.2")

        for bad in ("1.0.0", "v1.0", "v01.0.0", "v1.0.0-", "v1.0.0-rc..1", "v1.0.0-01"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    classify_release.parse_semver(bad, require_v_prefix=True)

    def test_semver_precedence_ordering(self) -> None:
        ordered = [
            "v0.2.0",
            "v0.10.0",
            "v1.0.0-alpha.1",
            "v1.0.0-beta.2",
            "v1.0.0-beta.10",
            "v1.0.0-rc.1",
            "v1.0.0-rc.2",
            "v1.0.0",
            "v1.2.1",
            "v2.0.0",
        ]
        parsed = [classify_release.parse_semver(t, require_v_prefix=True) for t in ordered]
        for idx in range(len(parsed) - 1):
            self.assertEqual(
                classify_release.compare_semver(parsed[idx], parsed[idx + 1]),
                -1,
                f"Expected {ordered[idx]} < {ordered[idx + 1]}",
            )
            self.assertEqual(
                classify_release.compare_semver(parsed[idx + 1], parsed[idx]),
                1,
            )
            self.assertEqual(
                classify_release.compare_semver(parsed[idx], parsed[idx]),
                0,
            )

    def test_latest_stable_publishes_all_channels(self) -> None:
        info = classify_release.classify_release("v2.0.0", ["v1.2.0", "v2.0.0"])
        self.assertFalse(info["is_prerelease"])
        self.assertTrue(info["is_highest_stable"])
        self.assertEqual(info["previous_tag"], "v1.2.0")
        self.assertEqual(info["make_latest"], "true")
        self.assertEqual(info["build_linux_packages"], "true")
        self.assertEqual(info["publish_homebrew"], "true")
        self.assertEqual(info["publish_scoop"], "true")
        self.assertEqual(info["publish_arch"], "true")
        self.assertEqual(info["publish_apt"], "true")
        self.assertEqual(info["publish_rpm"], "true")
        self.assertEqual(info["publish_crates_io"], "true")

    def test_backport_stable_skips_unversioned_channels(self) -> None:
        info = classify_release.classify_release(
            "v1.2.1", ["v1.2.0", "v1.2.1", "v2.0.0", "v2.1.0-rc.1"]
        )
        self.assertFalse(info["is_prerelease"])
        self.assertFalse(info["is_highest_stable"])
        self.assertEqual(info["previous_tag"], "v1.2.0")
        self.assertEqual(info["make_latest"], "false")
        self.assertEqual(info["build_linux_packages"], "true")
        self.assertEqual(info["publish_homebrew"], "false")
        self.assertEqual(info["publish_scoop"], "false")
        self.assertEqual(info["publish_arch"], "false")
        self.assertEqual(info["publish_apt"], "true")
        self.assertEqual(info["publish_rpm"], "true")
        self.assertEqual(info["publish_crates_io"], "true")

    def test_prerelease_skips_all_external_channels_and_linux_packages(self) -> None:
        rc1 = classify_release.classify_release("v2.1.0-rc.1", ["v2.0.0", "v2.1.0-rc.1"])
        self.assertTrue(rc1["is_prerelease"])
        self.assertFalse(rc1["is_highest_stable"])
        self.assertEqual(rc1["previous_tag"], "v2.0.0")
        self.assertEqual(rc1["make_latest"], "false")
        self.assertEqual(rc1["build_linux_packages"], "false")
        for key in (
            "publish_homebrew",
            "publish_scoop",
            "publish_arch",
            "publish_apt",
            "publish_rpm",
            "publish_crates_io",
        ):
            self.assertEqual(rc1[key], "false", key)

        rc2 = classify_release.classify_release(
            "v2.1.0-rc.2", ["v2.0.0", "v2.1.0-rc.1", "v2.1.0-rc.2"]
        )
        self.assertEqual(rc2["previous_tag"], "v2.1.0-rc.1")

    def test_verify_manifests_pass_and_fail(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "web").mkdir()
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = []\n\n'
                '[workspace.package]\nversion = "1.2.3"\n\n'
                '[workspace.dependencies]\n'
                'grafr-core = { version = "=1.2.3", path = "crates/grafr-core" }\n'
                'grafr-test-support = { path = "crates/grafr-test-support" }\n',
                encoding="utf-8",
            )
            (root / "web" / "package.json").write_text(
                json.dumps({"name": "grafr-studio", "version": "1.2.3"}) + "\n",
                encoding="utf-8",
            )
            classify_release.verify_manifests(root, "1.2.3")

            with self.assertRaisesRegex(ValueError, "Cargo.toml"):
                classify_release.verify_manifests(root, "1.2.4")

            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = []\n\n'
                '[workspace.package]\nversion = "1.2.3"\n\n'
                '[workspace.dependencies]\n'
                'grafr-core = { version = "=1.2.2", path = "crates/grafr-core" }\n',
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "grafr-core"):
                classify_release.verify_manifests(root, "1.2.3")

            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = []\n\n'
                '[workspace.package]\nversion = "1.2.3"\n',
                encoding="utf-8",
            )
            (root / "web" / "package.json").write_text(
                json.dumps({"name": "grafr-studio", "version": "1.2.0"}) + "\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "web/package.json"):
                classify_release.verify_manifests(root, "1.2.3")

    def test_verify_branch_ancestry_sha256_repo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _init_sha256_repo(root)
            (root / "file.txt").write_text("base\n", encoding="utf-8")
            _git(root, "add", "file.txt")
            _git(root, "commit", "-m", "initial")

            _git(root, "checkout", "-b", "release/1.2")
            (root / "file.txt").write_text("rel\n", encoding="utf-8")
            _git(root, "add", "file.txt")
            _git(root, "commit", "-m", "release commit")
            rel_sha = _git(root, "rev-parse", "HEAD")

            classify_release.verify_branch_ancestry(root, "release/1.2", rel_sha, "")

            _git(root, "checkout", "main")
            (root / "file.txt").write_text("main-only\n", encoding="utf-8")
            _git(root, "add", "file.txt")
            _git(root, "commit", "-m", "main commit")
            main_sha = _git(root, "rev-parse", "HEAD")

            with self.assertRaisesRegex(ValueError, "not an ancestor"):
                classify_release.verify_branch_ancestry(root, "release/1.2", main_sha, "")


class TestBumpVersion(unittest.TestCase):
    def test_check_and_bump_versions_on_temp_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "web").mkdir()
            shutil.copy2(REPO_ROOT / "Cargo.toml", root / "Cargo.toml")
            shutil.copy2(REPO_ROOT / "web" / "package.json", root / "web" / "package.json")
            shutil.copy2(REPO_ROOT / "web" / "package-lock.json", root / "web" / "package-lock.json")

            expected_initial = classify_release.read_workspace_version(REPO_ROOT)
            initial = bump_version.check_versions(root)
            self.assertEqual(initial, expected_initial)
            classify_release.parse_semver(initial, require_v_prefix=False)

            bump_version.bump_version(root, "0.2.0-dev", dry_run=False, skip_cargo_lock=True)
            self.assertEqual(bump_version.check_versions(root), "0.2.0-dev")

            bump_version.bump_version(root, "0.2.0", dry_run=False, skip_cargo_lock=True)
            self.assertEqual(bump_version.check_versions(root), "0.2.0")

            cargo_text = (root / "Cargo.toml").read_text(encoding="utf-8")
            broken = cargo_text.replace('grafr-core = { version = "=0.2.0"', 'grafr-core = { version = "=0.1.9"', 1)
            (root / "Cargo.toml").write_text(broken, encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "grafr-core"):
                bump_version.check_versions(root)


class TestBuildVersionedDocs(unittest.TestCase):
    def test_multi_version_build_in_sha256_repo(self) -> None:
        if shutil.which("mdbook") is None:
            self.skipTest("mdbook is not installed on PATH")

        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            repo = base / "repo"
            out = base / "site"
            repo.mkdir()
            _init_sha256_repo(repo)

            def write_book(version_label: str) -> None:
                (repo / "docs" / "book" / "src" / "design").mkdir(parents=True, exist_ok=True)
                (repo / "GLOSSARY.md").write_text(
                    f"# Glossary\n\nDefinition for {version_label}.\n",
                    encoding="utf-8",
                )
                (repo / "docs" / "book" / "book.toml").write_text(
                    '[book]\n'
                    'title = "Grafr Test Docs"\n'
                    'src = "src"\n'
                    '[output.html]\n'
                    'site-url = "/grafr/"\n'
                    'edit-url-template = "https://github.com/giripriyadarshan/grafr/edit/main/docs/book/src/{path}"\n',
                    encoding="utf-8",
                )
                (repo / "docs" / "book" / "src" / "SUMMARY.md").write_text(
                    "# Summary\n\n[Intro](introduction.md)\n- [Glossary](design/glossary.md)\n",
                    encoding="utf-8",
                )
                (repo / "docs" / "book" / "src" / "introduction.md").write_text(
                    f"# Intro {version_label}\n",
                    encoding="utf-8",
                )
                (repo / "docs" / "book" / "src" / "design" / "glossary.md").write_text(
                    "# Glossary\n\n{{#include ../../../../GLOSSARY.md:2:}}\n",
                    encoding="utf-8",
                )
                (repo / "docs" / "versions.json").write_text(
                    json.dumps(
                        {
                            "base_url": "/",
                            "canonical_origin": "https://grafr.giripriyadarshan.com",
                            "dev": {
                                "enabled": True,
                                "id": "dev",
                                "label": "dev (main)",
                                "ref": "main",
                                "edit_branch": "main",
                            },
                            "eol_lines": ["0.1"],
                            "exclude_lines": [],
                            "pinned_refs": {},
                        },
                        indent=2,
                    )
                    + "\n",
                    encoding="utf-8",
                )

            write_book("v0.1.0")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-m", "v0.1.0")
            _git(repo, "tag", "v0.1.0")

            _git(repo, "checkout", "-b", "release/0.1")
            write_book("v0.1.2")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-m", "v0.1.2")
            _git(repo, "tag", "v0.1.2")

            _git(repo, "checkout", "main")
            write_book("v0.2.0")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-m", "v0.2.0")
            _git(repo, "tag", "v0.2.0")

            write_book("main-dev")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-m", "main dev")

            manifest = build_versioned_docs.validate_manifest(
                json.loads((repo / "docs" / "versions.json").read_text(encoding="utf-8"))
            )
            build_versioned_docs.build_full_site(
                repo_root=repo,
                manifest=manifest,
                output_dir=out,
                mdbook_bin="mdbook",
                dev_from_working_tree=False,
            )

            for rel in (
                "versions.json",
                "index.html",
                "404.html",
                ".nojekyll",
                "assets/version-switcher.js",
                "assets/version-switcher.css",
                "latest/index.html",
                "v0.1/index.html",
                "v0.2/index.html",
                "dev/index.html",
            ):
                self.assertTrue((out / rel).is_file(), f"Missing generated file: {rel}")

            versions_payload = json.loads((out / "versions.json").read_text(encoding="utf-8"))
            by_id = {entry["id"]: entry for entry in versions_payload["versions"]}
            self.assertEqual(versions_payload["latest_id"], "v0.2")
            self.assertEqual(by_id["v0.1"]["status"], "eol")
            self.assertEqual(by_id["v0.1"]["edit_branch"], "release/0.1")
            self.assertEqual(by_id["v0.2"]["status"], "latest")
            self.assertEqual(by_id["v0.2"]["aliases"], ["/latest/"])
            self.assertEqual(by_id["dev"]["status"], "dev")

            v01_html = (out / "v0.1" / "index.html").read_text(encoding="utf-8")
            self.assertIn('data-grafr-version="v0.1"', v01_html)
            self.assertIn('<meta name="robots" content="noindex">', v01_html)
            self.assertIn("edit/release/0.1/docs/book/src/introduction.md", v01_html)
            v01_404 = (out / "v0.1" / "404.html").read_text(encoding="utf-8")
            self.assertIn('<base href="/v0.1/">', v01_404)
            self.assertIn(
                "Definition for v0.1.2.",
                (out / "v0.1" / "design" / "glossary.html").read_text(encoding="utf-8"),
            )

            v02_html = (out / "v0.2" / "index.html").read_text(encoding="utf-8")
            self.assertIn('data-grafr-version="v0.2"', v02_html)
            self.assertNotIn('name="robots" content="noindex"', v02_html)

            latest_html = (out / "latest" / "index.html").read_text(encoding="utf-8")
            self.assertIn('data-grafr-version="v0.2"', latest_html)
            self.assertNotIn('name="robots" content="noindex"', latest_html)

            dev_html = (out / "dev" / "index.html").read_text(encoding="utf-8")
            self.assertIn('data-grafr-version="dev"', dev_html)
            self.assertIn('<meta name="robots" content="noindex">', dev_html)

    def test_version_switcher_js_syntax_and_no_select_value_read(self) -> None:
        js_path = DOCS_SCRIPTS / "assets" / "version-switcher.js"
        source = js_path.read_text(encoding="utf-8")
        self.assertNotIn("select.value", source)
        self.assertIn("select.selectedIndex", source)
        if shutil.which("node") is not None:
            subprocess.run(["node", "--check", str(js_path)], check=True)


if __name__ == "__main__":
    unittest.main()

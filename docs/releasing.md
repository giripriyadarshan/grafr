# Release & Backport Runbook

This runbook defines how `grafr` cuts release branches, backports fixes upstream-first, publishes
tag-driven releases safely across package managers, and serves versioned `mdBook` documentation at
<https://grafr.giripriyadarshan.com/>.

## 1. Branching Model & Support Policy

- **`main` (integration trunk):** All features and bugfixes land on `main` first.
- **`release/<major>.<minor>` (stabilization & backport branches):** Minor-level branches such as
  `release/0.1`, `release/0.2`, and `release/1.0`. Every release tag
  `v<major>.<minor>.<patch>[-<prerelease>]` must be an ancestor of `origin/release/<major>.<minor>`
  (enforced fail-fast by `scripts/release/classify_release.py` in `.github/workflows/release.yml`).
- **Support & EOL policy:**
  - Only the latest minor release line receives new features and general bugfixes.
  - Every released minor line receives **security / CVE fixes for up to 2 years** from its initial
    release date. Once a newer minor line ships, prior minor lines enter **Security / CVE fixes
    only** mode (feature EOL) for the remainder of their 2-year window.
  - After the 2-year security window ends, a release line reaches full EOL and remains available in
    the documentation switcher with an explicit EOL banner.
  - Historical `v0.1.0` and `v0.1.1` fold into `/v0.1/` (building the latest commit/tag on `0.1`).

CI (`.github/workflows/ci.yml`), Kani formal verification (`.github/workflows/formal-verify.yml`),
security audits (`.github/workflows/security-audit.yml`), and docs (`.github/workflows/docs.yml`)
all run on both `main` and `release/*`.

---

## 2. Cutting a New Release Line

When stabilizing the next minor version (for example `0.2.0`) from `main`:

1. Ensure `main` is green across CI, Kani, and Security Audit.
2. Branch `release/0.2` from `main` and push it (signed commits if required by rulesets):

   ```sh
   git fetch origin main
   git checkout -B release/0.2 origin/main
   git push -u origin release/0.2
   ```

3. On a feature branch off `main`, bump `main` to the next development version using the lockstep
   version helper and open a PR to `main`:

   ```sh
   python3 scripts/release/bump_version.py 0.3.0-dev
   python3 scripts/release/bump_version.py --check
   ```

   This updates `[workspace.package].version`, all internal `=x.y.z` workspace pins in
   `Cargo.toml`, `Cargo.lock`, `web/package.json`, and `web/package-lock.json` atomically.

---

## 3. Backporting Fixes from `main`

Always merge the fix into `main` first.

### Automated backport (label-driven)

Add the label `backport/<major>.<minor>` (for example `backport/0.1`) to a merged same-repo PR
whose base branch is `main` (either before or after merging). `.github/workflows/backport.yml` uses
`pull_request` (`types: [closed, labeled]`), `actions/checkout@v7`, and native `git cherry-pick -x`
(SHA-256 Git compatible) to open a PR targeting `release/<major>.<minor>` without requiring
GitHub's `pull_request_target` public-repository policy. Fork PRs should be backported manually with
`git cherry-pick -x -S` below.

- **Signed-commit interaction (`required_signatures`):** Commits created with `GITHUB_TOKEN` are
  unsigned. If `release/*` enforces `required_signatures`, merge automated backport PRs using
  **Squash and merge** (GitHub signs the squash commit) rather than rebase/merge.
- **CI triggers on bot PRs:** PRs opened with `GITHUB_TOKEN` do not trigger `pull_request` workflows
  automatically. Either close and reopen the PR (or push a signed empty commit), or configure the
  optional `BACKPORT_TOKEN` repository secret (fine-grained PAT or GitHub App token).
- **Multi-commit rebase merges / conflicts:** If a backport hits conflicts or cannot be mapped
  unambiguously, the workflow posts a comment on the original PR with exact manual commands.

### Manual backport (signed local cherry-pick)

```sh
git fetch origin main release/0.1
git switch -c backport/pr-123-to-0.1 origin/release/0.1
git cherry-pick -x -S <commit-sha>
python3 scripts/release/bump_version.py --check
git push -u origin backport/pr-123-to-0.1
gh pr create --base release/0.1 --head backport/pr-123-to-0.1 \
  --title "[0.1] <summary> (backport #123)"
```

---

## 4. Cutting Releases & Pre-Releases

All releases are tag-driven and triggered by pushing `v*.*.*` (including pre-release suffixes such
as `v0.2.0-rc.1`).

1. On a PR targeting `release/<major>.<minor>`, bump the manifests to the exact target version:

   ```sh
   python3 scripts/release/bump_version.py 0.2.0-rc.1   # pre-release
   # or:
   python3 scripts/release/bump_version.py 0.2.0        # final stable
   # or (backport patch):
   python3 scripts/release/bump_version.py 0.1.3
   python3 scripts/release/bump_version.py --check
   ```

2. After the version-bump PR merges into `release/<major>.<minor>`, dry-run the classifier locally:

   ```sh
   git fetch --tags origin release/0.1
   python3 scripts/release/classify_release.py \
     --tag v0.1.3 \
     --verify-manifests \
     --verify-branch-ancestry \
     --commit origin/release/0.1 \
     --remote origin
   ```

3. Create and push a signed annotated tag on the tip of `release/<major>.<minor>`:

   ```sh
   git tag -s v0.1.3 origin/release/0.1 -m "Release v0.1.3"
   git push origin v0.1.3
   ```

4. Monitor `.github/workflows/release.yml`. When it succeeds on a stable release,
   `.github/workflows/docs.yml` automatically rebuilds and deploys the versioned docs site via
   `workflow_run`.

### `cargo-dist` Customization Strategy

`dist-workspace.toml` sets `allow-dirty = ["ci"]` because `cargo-dist`'s default generated workflow
does not support SHA-256 `actions/checkout@v7`, the pre-Cargo `web/` build, downgrade/pre-release
gates, or our 6 external package-manager repos. Keep `.github/workflows/release.yml` thin:

- Classification & fail-fast guards live in `scripts/release/classify_release.py`.
- External channel publish jobs live in `.github/workflows/release-publish.yml`.
- Contract tests in `crates/grafr-cli/tests/golden_corpus.rs` fail CI if any guard is dropped.

---

## 5. Channel Publication & Downgrade-Safety Matrix

| Channel | Latest Stable (`!pre && highest`) | Backport Stable (`!pre && !highest`) | Pre-Release (`-alpha`/`-beta`/`-rc`) |
| :--- | :--- | :--- | :--- |
| **GitHub Release & SLSA attestations** | Publish (`make_latest: true`, `prerelease: false`) | Publish (`make_latest: false`, `prerelease: false`, `previous_tag` on same minor line) | Publish (`make_latest: false`, `prerelease: true`) |
| **Shell / PowerShell installers** | Attached + becomes `releases/latest` | Attached (pinned tag URL only) | Attached (pinned tag URL only) |
| **Linux packages (`nfpm`: `.deb`, `.rpm`, `.pkg.tar.zst`)** | Built & attached | Built & attached | **Skipped** |
| **`crates.io` + `cargo-binstall`** | Publish | Publish | **Skipped** |
| **APT (`giripriyadarshan/apt-repo`, `--multiversion`)** | Publish | Publish | **Skipped** |
| **RPM (`giripriyadarshan/rpm-repo`, `createrepo_c`)** | Publish | Publish | **Skipped** |
| **Homebrew (`giripriyadarshan/homebrew-tap`)** | Publish | **Skipped** | **Skipped** |
| **Scoop (`giripriyadarshan/scoop-bucket`)** | Publish | **Skipped** | **Skipped** |
| **Arch (`giripriyadarshan/arch-repo` + `PKGBUILD`)** | Publish (adds only newly built package filename, never glob) | **Skipped** | **Skipped** |

---

## 6. Versioned `mdBook` Documentation

Docs are assembled statelessly by `scripts/docs/build_versioned_docs.py` and deployed to GitHub
Pages (`actions/deploy-pages`, no `gh-pages` branch):

- `https://grafr.giripriyadarshan.com/` redirects to `/latest/`.
- `/latest/` is a full build of the newest non-EOL stable minor line (`site-url = "/latest/"`).
- `/v<major>.<minor>/` hosts each stable minor line (built from `release/<major>.<minor>` if the
  branch exists, else its highest stable tag `v<major>.<minor>.*`).
- `/dev/` builds `main` (marked `noindex` with an unreleased banner).
- `/404.html` redirects legacy unprefixed paths (e.g. `/getting-started/installation.html`) to
  `/latest/...`.
- `/versions.json` drives the header dropdown and status banners dynamically across every version.

Each version builds inside a detached `git worktree` so `{{#include}}` directives referencing
`GLOSSARY.md` and `docs/adr/*.md` resolve accurately against that version's tree.

### Marking a release line EOL

Only add a minor line to `"eol_lines"` in `docs/versions.json` once its **2-year security support
window** ends. While an older line is in **Security / CVE fixes only** mode (feature EOL), leave it
out of `"eol_lines"` so the docs switcher continues to present it as a maintained older line.

When the 2-year security window expires:

1. Add the minor line (e.g. `"0.1"`) to `"eol_lines"` in `docs/versions.json` on `main`.
2. Update the **Supported Versions** table in `SECURITY.md`.
3. Merge to `main` — `docs.yml` rebuilds the site with an EOL banner and `noindex` meta tag on
   `/v0.1/` while keeping all documentation pages accessible.

---

## 7. One-Time Manual GitHub Repository Setup

Configure the following settings in the GitHub web UI (`giripriyadarshan/grafr`):

1. **Update `Protect Main Branch` ruleset** (*Settings → Rules → Rulesets → Protect Main Branch*, ID `29949882`):
   - Add required status checks:
     - `Test (Rust + Studio)`
     - `` Kani (`grafr-kernel`) ``
     - `Security Audit (Rust + Studio)`
2. **Create `Protect Release Branches` ruleset** (*Settings → Rules → Rulesets → New branch ruleset*):
   - Target: `refs/heads/release/*`
   - Rules: restrict deletions, block force pushes, require a pull request before merging, require
     the same status checks as `main`.
   - Signed commits: enable `Require signed commits` and merge automated backport PRs with **Squash
     and merge** (or perform manual `git cherry-pick -x -S` backports).
3. **Create `Protect Release Tags` ruleset** (*Settings → Rules → Rulesets → New tag ruleset*):
   - Target: `refs/tags/v*`
   - Rules: restrict deletions and block force pushes / updates so published tags are immutable.
4. **Finalize GitHub Pages** (*Settings → Pages*):
   - Confirm custom domain is `grafr.giripriyadarshan.com`.
   - HTTPS is enforced at the edge via Cloudflare DNS/proxy, so GitHub Pages' built-in
     **Enforce HTTPS** toggle remains off (GitHub cannot provision a Let's Encrypt certificate
     behind the Cloudflare proxy).
5. **Update `github-pages` environment branch policy** (*Settings → Environments → github-pages*):
   - Keep `main` and add `release/*` under **Deployment branches and tags** so docs-only pushes to
     `release/*` can deploy directly. (Post-`Release` rebuilds triggered via `workflow_run` run on
     `main` and work with `main` alone.)
6. **Enable Actions PR creation for backports** (*Settings → Actions → General → Workflow permissions*):
   - Check **Allow GitHub Actions to create and approve pull requests**.
   - *(Optional)* Add a `BACKPORT_TOKEN` repository secret (fine-grained PAT or GitHub App token
     with `Contents: Read & Write` and `Pull requests: Read & Write`) if automated backport PRs
     should trigger CI checks immediately without a close/reopen.

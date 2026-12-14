# Continuous Integration

`grafr verify --ci` runs the full [three-stage verification](../concepts/verification.md) headlessly
and exits non-zero on failure.

```sh
grafr verify --ci
```

`--ci` makes the command non-interactive and shuts down any daemon it had to start, so the job
leaves nothing running.

## GitHub Actions

```yaml
name: Architecture
on: [pull_request]

jobs:
  grafr:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0                      # needed to diff against the base branch

      - name: Install Grafr
        run: |
          curl --proto '=https' --tlsv1.2 -LsSf \
            https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.sh | sh
          echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"

      - name: Register merge driver and rebuild the cache
        run: grafr init

      - name: Trust the repository's verification commands
        run: grafr trust --yes               # see the note below

      - name: Verify
        run: grafr verify --ci --baseline origin/${{ github.base_ref }} --json | tee grafr-report.json

      - uses: actions/upload-artifact@v4
        if: always()
        with: { name: grafr-report, path: grafr-report.json }
```

> [!WARNING]
> `grafr trust --yes` makes CI execute whatever is in the PR's `[verification]` commands. For
> pull requests from forks, do **not** trust them automatically. Either skip `grafr trust` (the
> Behavioral Gate will then fail as untrusted, so run your tests in a separate normal CI step), or
> restrict the job to branches in your own repository.

### Choosing the baseline

The baseline is the Git revision that Governance Artifacts are compared against.

| Baseline | Catches |
| :--- | :--- |
| `HEAD` (default) | Uncommitted edits. In a clean CI checkout this check is trivially green. |
| `origin/<base-branch>` | Any PR that modifies `config.toml`, `ontology.ttl`, `shapes/`, or plan requirements, so changes to the rules need an explicit approval step. |

With `--baseline origin/main`, a PR that legitimately changes the rules will fail Stage 1. Make
that failure the review gate: require a maintainer approval (for example through `CODEOWNERS` on
`.grafr/`), then verify the approved change either against `HEAD` (`--baseline HEAD` on the
reviewed commit) or against a pinned Governance baseline digest (`--baseline blake3:<hash>`,
computed with `grafr verify --print-baseline-hash`). Note that `--allow-governance-edits` is
only for local authoring and cannot be combined with `--ci`.

## GitLab CI

```yaml
grafr:
  image: ubuntu:24.04
  variables: { GIT_DEPTH: "0" }
  before_script:
    - apt-get update && apt-get install -y curl git
    - curl --proto '=https' --tlsv1.2 -LsSf https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.sh | sh
    - export PATH="$HOME/.cargo/bin:$PATH"
    - grafr init
  script:
    - grafr verify --ci --baseline "origin/$CI_MERGE_REQUEST_TARGET_BRANCH_NAME"
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
```

## Exit codes and reports

| Result | Exit code |
| :--- | :--- |
| All stages pass | `0` |
| Any stage fails (Governance tampering, unsatisfied plan, SHACL violation, failing command, untrusted behavioral commands) | non-zero |

Use `--json` for a structured report with per-stage results, SHACL violations
(`focus_node`, `constraint_component`, `message`), unsatisfied plan operations, and each
behavioral command's phase, exit code, stdout, stderr, and duration.

## Tips

- **Cache nothing.** `.grafr/db/` is rebuilt from source in seconds, which is faster than
  restoring a cache for most repositories.
- **Stay deterministic.** CI should not call an LLM. `verify` never does, and neither does
  `init`/`index`.
- **Include heuristic edges deliberately.** Add `--include-heuristic` only if you accept
  occasional false positives from name-matched edges.
- **Pin the version.** Replace `latest` in the installer URL with a release tag for
  reproducible builds.
- **Keep the trust store outside the checkout.** If you set `GRAFR_TRUST_STORE_PATH`, point it
  outside the workspace; Grafr rejects a path inside the worktree.

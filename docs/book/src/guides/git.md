# Team Workflows & Git Merging

Everything Grafr needs to share lives in Git-tracked files, so adopting it for a team is mostly
"commit `.grafr/`".

## What to commit

| Commit | Do not commit |
| :--- | :--- |
| `.grafr/config.toml`, `ontology.ttl`, `vocabulary.ttl`, `desired.trig` | `.grafr/db/` |
| `.grafr/semantic/*.trig`, `.grafr/shapes/*.ttl` | `.grafr/daemon.json`, `daemon.sock`, `daemon.lock` |
| `.gitattributes` | |

`grafr init` writes `.grafr/.gitignore` for the right-hand column.

## Onboarding a teammate

```sh
git clone … && cd repo
grafr init                 # registers the merge driver in this clone's .git/config
grafr serve                # or: grafr verify
```

They immediately see the full domain model, because vocabulary and bindings come from Git. Nothing
calls an LLM. If `[verification]` commands exist they must run `grafr trust --yes` once, after
reading `config.toml`.

## Worktrees

Each Git worktree gets its own daemon, cache, and port, so parallel agents in different worktrees
do not interfere. Run `grafr init` once in each new worktree (it is cheap and idempotent). The
canonical files are per-worktree because they are part of the checkout.

## Branch switches

When you `git switch`, `git pull`, or `git merge`, the daemon notices the canonical files changed
and reloads. You do not need to restart anything.

## The semantic merge driver

Turtle and TriG are line-oriented but not order-sensitive, which makes textual merges noisy.
Grafr registers `grafr-rdf` as a Git merge driver for `.grafr/**/*.ttl` and `.grafr/**/*.trig`,
and it merges the *triples* instead of the lines:

```text
merged = (ours − base) ∪ (theirs − base) ∪ (ours ∩ theirs)
```

In practice:

- Two branches that each add different concepts or bindings merge with **no conflict**.
- Both branches adding the same triple is not a conflict.
- A deletion on one side wins over an unchanged triple on the other.
- Output is re-serialized canonically with no blank nodes, so the result is stable.

Semantic bindings are sharded per top-level directory (`semantic/billing.trig`,
`semantic/auth.trig`), so unrelated teams rarely touch the same file at all.

### Real conflicts

A conflict is reported only when both branches make **contradictory changes to a single-valued
property** of the same subject, for example two different `skos:prefLabel`s for one concept in
the same language, or two different `gr:interfaceFingerprint`s for one binding. The driver
writes a deterministic report to the file and exits non-zero, so `git merge` stops with a
normal conflict:

```text
graph=<urn:grafr:graph:vocabulary> subject=<urn:grafr:concept:refunds> predicate=<…skos/core#prefLabel> (@en): base=… | ours=… | theirs=…
```

Resolve by editing the file to the value you want, then `git add` and commit as usual. Most
fingerprint conflicts disappear by re-running `grafr enrich --drifted-only` or
`grafr curate promote --all` after the merge.

### Running the driver manually

Git calls it for you, but the invocation is:

```sh
grafr merge-driver <BASE> <OURS> <THEIRS> [PATH_HINT]    # Git passes %O %A %B %P
```

`OURS` is overwritten in place with the result.

### If merges are not using the driver

Check both halves of the wiring:

```sh
git config --local --get merge.grafr-rdf.driver     # set by `grafr init` in each clone
grep grafr-rdf .gitattributes                        # committed, shared by everyone
```

If the first prints nothing, re-run `grafr init`.

## Reviewing `.grafr/` changes

Because files are canonical and sorted, `git diff .grafr/` is a readable record of architectural
change: new concepts, newly promoted bindings, changed invariants. Treat changes to Governance
Artifacts (`config.toml`, `ontology.ttl`, `shapes/`, plan requirements) as you would changes to
CI configuration, and require review (for example, with `CODEOWNERS` on `.grafr/`).

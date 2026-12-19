# Verification Gates

`grafr verify` (CLI), `verify_changes` (MCP), and `POST /api/v1/verify/run` (REST) all run the
same three-stage check. Verification passes only if **all three stages pass**.

```text
 Stage 1                     Stage 2                              Stage 3
 Governance Artifact   ──▶   Semantic Gate                  ──▶   Behavioral Gate
 integrity                   • incremental re-index               • typecheck commands
                             • Change Plan satisfied              • lint commands
                             • SHACL invariants hold              • test commands
                               (resolved edges only by default)     (trusted repos only)
```

If Stage 1 fails, Stages 2 and 3 are skipped and the run fails immediately.

## Stage 1 — Governance Artifact integrity

Governance Artifacts are the files that define what the code *should* look like:

- `.grafr/config.toml`
- `.grafr/ontology.ttl`
- `.grafr/shapes/**`
- `.grafr/desired.trig` — except `gr:realizedBy` bindings added with `bind_change_operation`
  or `grafr plan bind`

Any uncommitted working-tree change to these files compared with the **baseline** (`HEAD` by
default; override `--baseline` with another Git revision or a pinned `blake3:<64-hex>` digest
computed with `grafr verify --print-baseline-hash`) fails verification. This stops a coding
agent from "passing" by weakening the rules it is supposed to satisfy.

When a human really does want to change a Governance Artifact before committing, pass
`--allow-governance-edits` (incompatible with `--ci`) or approve it in the Visual Graph Studio.

## Stage 2 — Semantic Gate

1. Re-indexes changed files into `graph:actual` and re-runs Tier-2 materialization.
2. Evaluates every Change Operation in the active [Change Plan](change-plans.md). Each
   `RequireEntity`, `RequireRelation`, and `ForbidRelation` must be satisfied.
3. Validates the graphs against every SHACL shapes file in `.grafr/shapes/` using `shacl-rust`.
   Any `sh:Violation` fails the gate.

Only **resolved** structural relations are considered by default. Use `--include-heuristic`
to include heuristic edges as well (see
[Resolution confidence](data-model.md#resolution-confidence)).

## Stage 3 — Behavioral Gate

Runs the commands listed in the `[verification]` section of `.grafr/config.toml`, in order:
all `typecheck` commands, then `lint`, then `test`. Each runs through `sh -c` (`cmd /C` on
Windows) from the worktree root. Every command must exit `0`.

```toml
[verification]
typecheck = ["cargo check --workspace"]
lint      = ["cargo clippy --workspace -- -D warnings"]
test      = ["cargo test --workspace"]
```

If no commands are configured, the stage passes trivially.

### Trust

A freshly cloned repository could contain arbitrary commands in `config.toml`, so Grafr will
**not run Behavioral Gate commands until you trust the repository**:

```sh
grafr trust --yes        # after reading .grafr/config.toml
```

Trust is tied to the repository's path **and** a digest of its `[verification]` section. If
those commands change later, trust is revoked automatically (`config_changed`) and you must run
`grafr trust --yes` again. While a repo is untrusted, the Behavioral Gate **fails** with an
explanation; it is never silently skipped.

Trust records are kept **outside** the repository, in `$XDG_DATA_HOME/grafr/trust.json` when
`XDG_DATA_HOME` is set, or otherwise in your platform data directory
(`~/Library/Application Support/grafr/trust.json` on macOS, `%LOCALAPPDATA%\grafr\trust.json`
or `%APPDATA%\grafr\trust.json` on Windows, and `~/.local/share/grafr/trust.json` on Linux).
Override this with `GRAFR_TRUST_STORE_PATH`; Grafr rejects a path inside the worktree, so a
repository can never trust itself.

## Reading the report

```text
Verification FAILED for /work/shop (baseline=HEAD)
  [PASS] Governance Artifact integrity
  [FAIL] Semantic Gate (1 unsatisfied plan op(s), 0 SHACL violation(s)):
    - plan_op=urn:grafr:plan:forbid-relation:9c1e… (ForbidRelation): …
  [PASS] Behavioral Gate (3 command(s) passed)
```

Add `--json` for a machine-readable report, which is what MCP clients receive. The CLI exits
non-zero whenever verification fails.

See also: [Continuous Integration](../guides/ci.md).

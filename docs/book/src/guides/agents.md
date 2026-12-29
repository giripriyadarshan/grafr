# Connecting Coding Agents (MCP)

Grafr gives coding agents three things: the **specification** (Change Plan, invariants, domain
vocabulary), **context** (the architectural neighborhood of the code they are about to touch),
and an **oracle** (`verify_changes`). It never edits code itself.

## Choose a transport

| Transport | Command / URL | Use when |
| :--- | :--- | :--- |
| `stdio` | `grafr mcp` | The client launches a local process. This is the common case; it starts the daemon on demand. |
| Streamable HTTP | `http://127.0.0.1:<port>/mcp` | The client supports HTTP MCP servers. Needs `Authorization: Bearer <token>` from `.grafr/daemon.json`. |

`grafr mcp` serves the repository containing the **current working directory**. Pass
`--path /abs/path/to/repo` when the client launches it from somewhere else.

## Client configuration

### Claude Code

```sh
claude mcp add grafr -- grafr mcp
```

### Codex CLI — `~/.codex/config.toml`

```toml
[mcp_servers.grafr]
command = "grafr"
args = ["mcp"]
```

### Gemini CLI — `.gemini/settings.json`

```json
{ "mcpServers": { "grafr": { "command": "grafr", "args": ["mcp"] } } }
```

### Cursor — `.cursor/mcp.json`

```json
{ "mcpServers": { "grafr": { "command": "grafr", "args": ["mcp"] } } }
```

### Any other MCP client

Register a `stdio` server whose command is `grafr` with the argument `mcp`.

> [!TIP]
> Client configuration formats change between releases. If one of the snippets above is rejected,
> check the client's own MCP documentation; the only Grafr-specific part is `grafr mcp`.

## Telling the agent what to do

A short instruction in your `AGENTS.md` / `CLAUDE.md` is enough:

```markdown
## Architecture (Grafr)

- Before editing, read the `grafr://shapes` resource and call `search_architecture`,
  `analyze_impact`, or token-budgeted `get_semantic_context` (`detail_level: "summary"` for
  broad exploration, `"full"` for target modules) for the files you will touch.
- If proposing a structural change, stage it via `propose_change_plan` (including a `ScopeFence`,
  `RequireTest`, and `IntentSpec`s) and iterate with `simulate_change_plan` until 0 SHACL
  violations are predicted. Wait for human approval (`grafr plan approve` or Studio UI).
- If a Change Plan is active (`get_reconciliation_plan`), implement it within the active
  `ScopeFence`. Call `bind_change_operation` for every new entity a `RequireEntity` asked for.
- Run `verify_changes` (`mode: "fast"` or `"affected"` while iterating, `"full"` before finishing)
  and fix every diagnostic.
- Never edit `.grafr/config.toml`, `.grafr/ontology.ttl`, `.grafr/shapes/`, or the
  requirements in `.grafr/desired.trig`. If one of them blocks you, stop and ask.
- Before proposing a new domain term, call `list_domain_concepts` and reuse an existing one.
```

## MCP v2 workflow: draft, simulate, fence, verify

Grafr's 13-tool MCP v2 control plane supports two key safeguards for autonomous coding agents:

1. **Token-budgeted context (`get_semantic_context`):** Pass `detail_level: "summary"` and
   `max_entities` (default `60`, max `250`) to receive an importance-ranked neighborhood
   (prioritizing seed entities, public endpoints/types, and active plan targets) with explicit
   `truncated` and `omitted_entity_count` metadata.
2. **Plan Draft staging & simulation (`propose_change_plan` → `simulate_change_plan`):** Agents
   stage proposals into `.grafr/plan-draft.trig` (exposed via `grafr://plan-draft`) with W3C
   PROV-O attribution and iterate against `simulate_change_plan` until SHACL simulation predicts
   zero new violations. Only a human can promote the draft to `.grafr/desired.trig`.
3. **Scope Fences (`gr:ScopeFence`):** Once approved, any working-tree edit outside
   `allowedPathPrefix` or inside `frozenPathPrefix` fails Stage 1 Governance immediately during
   `verify_changes` (`fast`, `affected`, or `full`).

## What agents can and cannot change

| Agents may | Agents may not |
| :--- | :--- |
| Search, trace flows, analyze impact, and diff vs `HEAD` | Edit Governance Artifacts (verification fails at Stage 1) |
| Stage and simulate Plan Drafts in `.grafr/plan-draft.trig` | Self-approve drafts or rewrite `.grafr/desired.trig` |
| Edit source code within active `ScopeFence` boundaries | Touch frozen or out-of-scope paths |
| Record `gr:realizedBy` through `bind_change_operation` | Rewrite or delete Change Plan requirements |
| Propose **Inferred** Domain Concepts and bindings through `propose_semantic_annotations` | Overwrite **Curated** concepts or bindings |
| Run read-only SPARQL through `query_sparql` | Run SPARQL Update through MCP |

Proposals made by agents carry W3C PROV-O provenance (`agent_id`), so a reviewer can see which
agent suggested what before promoting it with [`grafr curate`](enrichment.md#curating).

## Behavioral Gate and agents

`verify_changes` runs your `typecheck`, `lint`, and `test` commands only if the repository is
[trusted](../concepts/verification.md#trust). Trust is a human decision: run `grafr trust --yes`
yourself after reading `.grafr/config.toml`. An agent cannot grant it.

## Troubleshooting

| Symptom | Likely cause |
| :--- | :--- |
| The client cannot start the server | `grafr` is not on the `PATH` the client uses. Use an absolute path in `command`. |
| `401` on the HTTP endpoint | Missing or stale bearer token. The token changes every time the daemon restarts; re-read `.grafr/daemon.json`. |
| Verification fails at Governance | The agent edited a protected file, or the plan is not committed yet. See the [quickstart](../getting-started/quickstart.md#4-verify). |
| Behavioral Gate fails with `untrusted` | Run `grafr trust --yes` (or `grafr trust status` to inspect). |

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

- Before editing, read the `grafr://shapes` resource and call `get_semantic_context` for the
  files you will touch.
- If a Change Plan is active (`get_reconciliation_plan`), implement it. Call
  `bind_change_operation` for every new entity a `RequireEntity` asked for.
- Run `verify_changes` before reporting the work as done, and fix every diagnostic.
- Never edit `.grafr/config.toml`, `.grafr/ontology.ttl`, `.grafr/shapes/`, or the
  requirements in `.grafr/desired.trig`. If one of them blocks you, stop and ask.
- Before proposing a new domain term, call `list_domain_concepts` and reuse an existing one.
```

## What agents can and cannot change

| Agents may | Agents may not |
| :--- | :--- |
| Edit source code | Edit Governance Artifacts (verification fails at Stage 1) |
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

# REST & WebSocket API

The daemon serves a JSON control-plane API on `http://127.0.0.1:<port>/api/v1`. The Visual
Graph Studio is built entirely on this API, and you can script against it too.

Find the port and token for the current worktree in `.grafr/daemon.json`, or run
`grafr daemon status`.

## Authentication & security

Every `/api/v1` and `/mcp` request must:

1. be sent to a loopback address — the daemon binds only to `127.0.0.1`;
2. pass strict `Host` and `Origin` checks (protection against DNS rebinding);
3. carry the per-worktree session token, **either**
   - as `Authorization: Bearer <token>`, **or**
   - as the `grafr_session` cookie (`HttpOnly; SameSite=Strict; Path=/`).

```sh
PORT=$(jq -r .port .grafr/daemon.json)
TOKEN=$(jq -r .token .grafr/daemon.json)
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:$PORT/api/v1/plan" | jq
```

### Session endpoints

| Method & path | Purpose |
| :--- | :--- |
| `POST /api/v1/auth/session` | Exchange a token (`{"token": "…"}` or bearer header) for the `grafr_session` cookie. The studio calls this with the `#token=…` fragment from its launch URL. |
| `GET /api/v1/auth/session` | Report `{ authenticated, worktree, port, pid }`. |
| `DELETE /api/v1/auth/session` | Clear the session cookie. |

Errors are returned as `{"error": "<message>"}` with an appropriate HTTP status.

## Graph

### `GET /api/v1/graph/hierarchy`

Returns one level of the C4 hierarchy as nodes and edges ready for layout. Each view is
capped at fewer than 150 visible items (`nodes + edges <= 149`); anything beyond that is reported
in `hidden_node_count` / `hidden_edge_count` with `truncated: true`.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `level` | `domain` (1), `module` (2), `symbol` (3) — numeric and C4 aliases (`container`, `component`) also accepted | `domain` |
| `parent` | IRI of the node being drilled into | — |
| `lens` | `domain`, `role`, `contract` | `domain` |
| `include_heuristic` | `true` / `false` | `false` |
| `include_utilities` | show cross-cutting utilities (logging, telemetry) | `false` |
| `include_tests` | show unbound test, fixture, mock, benchmark, and example files | `false` |
| `include_neighbors` | include neighboring nodes connected across the current scope | `true` |
| `auto_unwrap_single_root` | unwrap a lone top-level Domain Concept cluster automatically | `false` |
| `focus` | IRI to center on | — |

Nodes carry `id`, `kind`, `label`, `display_name`, `summary`, `summary_source` (`curated` |
`inferred` | `docstring` | `synthesized`), `has_child_concepts`, `broader_concepts`, `start_line`,
`end_line`, `repo_path`, `language`, `signature`, `interface_fingerprint`, `curation_state`,
`architectural_roles`, `domain_concepts`, `contract_keys`, and status `badges`. Top-level
responses also report `filtered_test_count` and optional `unwrapped_root_id` /
`unwrapped_root_label`. Edges carry `source`, `target`, `kind`, `confidence`, and an aggregate
`weight`.

### `GET /api/v1/graph/search`

Multi-token global search across Domain Concepts, Modules, and symbols with C4 navigation hints.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `q` | Search query text (required non-empty) | — |
| `scope` | `all`, `concept`, `module`, `symbol`, `contract` | `all` |
| `limit` | Maximum results (`1`–`100`) | `25` |
| `include_tests` | Include test and fixture files | `false` |

Returns `{ query, scope, total_matches, results[] }`, where each result includes
`navigation_level`, `parent_concept_iri`, `parent_module_iri`, `display_name`, `summary`,
`summary_source`, `badges`, `match_reason`, and `linked_test_count`.

### `GET /api/v1/graph/diff`

Compares current working-tree `graph:actual` and `graph:semantic` against the `HEAD` baseline
without mutating `.grafr/db/`.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `baseline` | Locked to `"HEAD"` | `"HEAD"` |
| `include_heuristic` | `true` / `false` | `false` |

Returns added/removed/interface-changed entities, added/removed edges, `out_of_scope_paths` from
any active `gr:ScopeFence`, `undocumented_public_entities`, `newly_drifted_bindings`, and
`affected_capabilities`.

### `GET /api/v1/graph/paths`

Bounded shortest-path finder across structural and directional contract links (`gr:calls`,
`gr:callsEndpoint`, `gr:readsFrom`, `gr:writesTo`, `gr:publishesTo`, `gr:subscribesTo`,
`gr:communicatesVia`, `gr:implements`, `gr:extends`).

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `from` | Source Domain Concept, Module, Code Entity, or External Package IRI | required |
| `to` | Target Domain Concept, Module, Code Entity, or External Package IRI | required |
| `max_depth` | Maximum hop depth (`1`–`10`) | `6` |
| `include_heuristic` | Include heuristic edges | `false` |

Returns `{ from_iri, to_iri, max_depth, found, paths[], highlight_iris[] }`.

### `GET /api/v1/graph/overview`

Returns the executive system briefing: `executive_summary` (repo name, commit SHA, language
breakdown, curation coverage, entity/endpoint/datastore counts), `capabilities[]`,
`data_access_matrix[]`, `vendor_footprint[]`, and `guardrails[]`.

### `GET /api/v1/graph/flow`

Bounded directional flow trace including cross-language **Contract Links**.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `iri` (alias `target`, `uri`) | Focal Code Entity, Module, or Domain Concept IRI | required |
| `direction` | `both`, `upstream`, `downstream` | `both` |
| `depth` | Traversal depth (`1`–`4`) | `3` |
| `include_heuristic` | Include heuristic edges | `false` |

Returns `{ focal_iri, focal_label, direction, depth, include_heuristic, total_visible_items, truncated, hidden_node_count, hidden_edge_count, nodes[], edges[], upstream_steps[], downstream_steps[] }`.

### `GET /api/v1/graph/impact`

Reverse-BFS blast-radius analysis and applicable SHACL guardrails.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `iri` (alias `target`, `uri`) | Target Code Entity, Module, or Domain Concept IRI | required |
| `depth` | Reverse traversal depth (`1`–`4`) | `3` |
| `include_heuristic` | Include heuristic edges | `false` |

Returns `{ target_iri, target_label, target_kind, risk_level, risk_summary, direct_caller_count, transitive_caller_count, affected_capabilities[], affected_endpoints[], affected_modules[], direct_callers[], applicable_invariants[] }`.

### `GET /api/v1/entity/source`

Strictly path-confined source code peek validated with `grafr-kernel::path_guard`.

| Query parameter | Values | Default |
| :--- | :--- | :--- |
| `iri` (alias `target`, `uri`) | Local Code Entity or Module IRI | required |
| `context_lines` | Surrounding context lines (`0`–`10`) | `3` |

Returns `{ iri, repo_path, language, start_line, end_line, highlight_start_line, highlight_end_line, snippet, truncated }` (capped at 150 lines).

### `GET /api/v1/graph/neighborhood`

| Query parameter | Meaning | Default |
| :--- | :--- | :--- |
| `iri` (alias `uri`, `target`) | Code Entity / Module / Domain Concept IRI, or a repo path | required |
| `hops` (alias `depth`) | Traversal radius (clamped to `0`–`3`) | `1` |
| `include_heuristic` | Include heuristic edges | `false` |

Returns entities, external symbols, relations, contract links, inbound callers, domain concepts,
active Change Operations, SHACL violations touching the slice, and `badges_by_iri`.

## Change Plan

### `GET /api/v1/plan`

Evaluates and returns the active Change Plan with satisfied and unsatisfied operations.
Accepts `?include_heuristic=true` and `?sync=true` (forces canonical graph reload and re-index
before reading from the snapshot cache).

### `GET /api/v1/plan/brief`

Generates a stakeholder Markdown specification and copy-paste-ready MCP coding-agent handoff prompt
from the active Change Plan. Accepts `?include_heuristic=true` and `?sync=true`.

Returns `{ active, total_operations, satisfied_count, unsatisfied_count, scope_summary, affected_capabilities[], affected_modules[], agent_prompt, markdown_spec }`.

### `POST /api/v1/plan/mutate`

Applies one mutation to `.grafr/desired.trig`. The body is tagged by `action`:

| `action` | Fields |
| :--- | :--- |
| `add_require_entity` | `entity_kind`, `repo_path`, `qualified_name`, `target_entity`, `bound_concept`, `required_roles[]`, `intent_prompt`, `operation_iri` (all optional) |
| `add_require_relation` | `source`, `target` (required); `relation_kind`, `intent_prompt`, `operation_iri` |
| `add_forbid_relation` | `source`, `target` (required); `relation_kind`, `intent_prompt`, `operation_iri` |
| `add_intent_spec` | `intent_prompt` (required); `target_entity`, `bound_concept`, `operation_iri` |
| `bind_operation` | `operation_iri`, `realized_entity_iri` |
| `remove_operation` | `operation_iri` |
| `complete_plan` | `force`, `include_heuristic` |

```sh
curl -s -X POST -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  "http://127.0.0.1:$PORT/api/v1/plan/mutate" \
  -d '{"action":"add_forbid_relation","source":"src/billing","target":"cargo:sqlx",
       "intent_prompt":"Billing must go through the repository layer"}'
```

The response is `{ "outcome": …, "plan": <re-evaluated plan> }`.

### Plan drafts & simulation

| Method & path | Body / Query | Purpose |
| :--- | :--- | :--- |
| `GET /api/v1/plan/draft` | `?include_heuristic=false&sync=false` | Inspect `.grafr/plan-draft.trig` (`has_draft`, `agent_id`, `draft_quad_count`, `plan`, `simulation`, `friendly_violations`) |
| `POST /api/v1/plan/draft/approve` | `{ "replace_active": false }` | Human approval promoting `.grafr/plan-draft.trig` into `.grafr/desired.trig` |
| `POST /api/v1/plan/draft/discard` | — | Discard `.grafr/plan-draft.trig` |
| `POST /api/v1/plan/simulate` | `{ "source": "draft" \| "active", "include_heuristic": false }` | Run non-mutating SHACL simulation against the draft or active Change Plan |

## Semantics

### `POST /api/v1/semantic/enrich`

```json
{ "dry_run": true, "module_prefix": "src/billing", "drifted_only": false,
  "refresh_curated": false, "unmapped_only": false, "include_tests": false,
  "batch_size": 60, "async_job": false,
  "provider": "anthropic", "model": "…", "endpoint": null }
```

With `dry_run: true`, returns a token and cost estimate without calling the provider (permitted
for built-in CLI-agent providers `claude-cli`, `codex-cli`, `agy`, and `opencode-cli` with
`cli_only: true` and `estimated_cost_usd: 0.0`, spawning zero subprocesses). All fields are
optional; unset values fall back to `[enrichment]` in `config.toml`. Protected curated entities
excluded before batching are reported in `skipped_curated_entities`; `refresh_curated: true`
requires `drifted_only: true`.

Setting `async_job: true` (when `dry_run` is `false`) launches enrichment in the background and
returns `202 Accepted` with the initial `EnrichJobStatus`, streaming updates via
`enrichment_progress` / `enrichment_failed` / `semantic_updated` WebSocket events. Returns
`409 Conflict` if an enrichment job is already running for the worktree.

Live execution (`dry_run: false`) of any CLI-agent provider is forbidden over HTTP and returns
`403 Forbidden`. Requests specifying `custom-cli` are rejected with `403 Forbidden` for both
`dry_run: true` and `dry_run: false`, and this endpoint accepts no custom command field.

### `GET /api/v1/semantic/enrich/status`

Returns the current or most recent background enrichment job status (`EnrichJobStatus`):
`{ running, job_id, provider, model, phase, current_batch, total_batches, entities_count, bindings_written_so_far, error, report }`.

### `POST /api/v1/semantic/curate`

Tagged by `action`:

| `action` | Fields |
| :--- | :--- |
| `promote` | `iri` or `targets[]`, or `all: true` |
| `reject` | `iri` or `targets[]`, or `all_inferred: true`; `force` to reject curated records |
| `merge` | `source_concept_iri`, `target_concept_iri` |

## Invariants, export & verification

| Method & path | Purpose |
| :--- | :--- |
| `GET /api/v1/shapes` | List installed SHACL shapes files and their invariants. |
| `POST /api/v1/shapes/template` | Install a built-in template: `{ "template": "…", "from": "…", "to": "…", "to_external": "…", "file": "…" }`. See [Architectural Invariants](../guides/invariants.md). |
| `POST /api/v1/verify/run` | Run all [verification gates](../concepts/verification.md): `{ "baseline": "HEAD", "allow_governance_edits": false, "include_heuristic": false, "mode": "full" \| "affected" \| "fast", "require_bindings": false }`. |
| `GET /api/v1/export/snapshot` | Return the `StaticPortalSnapshot` JSON (`?redact_source=true\|false`). |
| `GET /api/v1/export/mermaid` | Return a deterministic Mermaid C4 diagram (`?level=1&lens=domain&parent=…`). |
| `GET /api/v1/export/svg` | Return a self-contained SVG C4 diagram (`?level=1&lens=domain&parent=…`). |
| `GET /api/v1/export/dossier` | Return a Markdown Architecture Dossier (`?redact_source=true\|false`). |

## SPARQL

### `POST /api/v1/sparql`

```json
{ "query": "SELECT ?s WHERE { GRAPH <urn:grafr:graph:actual> { ?s a <https://grafr.dev/ontology/core#Endpoint> } }" }
```

Queries (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`) run against all five graphs. SPARQL
**Update** requires `"confirm_update": true` and may only touch `vocabulary`, `semantic`, or
`desired`; `actual` and `ontology` are always read-only. Updates write through to the canonical
files.

## WebSocket events — `GET /api/v1/events`

Upgrade to a WebSocket (same authentication) to receive a stream of JSON messages:

```json
{ "event": "plan_updated", "sequence": 42, "payload": { "all_satisfied": false, "unsatisfied_count": 1 } }
```

`sequence` increases monotonically per daemon, so clients can detect gaps.

| `event` | Emitted when |
| :--- | :--- |
| `index_updated` | Files were re-indexed into `graph:actual` |
| `graph_updated` | Canonical graph files were reloaded (e.g. after `git switch`) |
| `bindings_relocated` | Moved symbols had their Semantic Bindings rewritten |
| `drift_detected` | Bindings became drifted or were restored |
| `plan_updated` | The Change Plan changed |
| `plan_draft_updated` | An MCP agent staged a Change Plan draft or a human approved/discarded it |
| `semantic_updated` | Enrichment, curation, or agent proposals changed semantics |
| `enrichment_progress` | A background `async_job` enrichment batch progressed |
| `enrichment_failed` | A background `async_job` enrichment run failed |
| `shapes_updated` | A SHACL template was installed |
| `verification_completed` | A verification run finished |
| `resync_required` | Emitted with `sequence: 0` and `{ "skipped": <n> }` when a slow client lags behind the broadcast buffer and must refetch state |

## MCP over HTTP — `/mcp`

The same daemon serves MCP Streamable HTTP at `/mcp`, with the same authentication. See
[MCP Tools & Resources](mcp.md).

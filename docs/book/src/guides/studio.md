# Visual Graph Studio

The studio is a React + TypeScript app compiled into the `grafr` binary and served by the
worktree daemon. It is a single hierarchical canvas, built on React Flow with `elkjs` layout,
that never shows more than about 150 nodes at once, so it stays readable on large repositories
([ADR-0007](../design/adr/0007.md)).

## Opening it

```sh
grafr serve
```

This starts (or attaches to) the daemon and opens a URL such as
`http://127.0.0.1:7878/#token=…` in your browser. The token travels in the URL *fragment*, so it
is never sent to a server or logged; the studio exchanges it for an
`HttpOnly; SameSite=Strict` session cookie and then clears it from the address bar.

| Option | Effect |
| :--- | :--- |
| `--no-open` | Print the URL but do not launch a browser |
| `--port <PORT>` | Preferred port; falls back to the next free one |
| `--foreground` | Run the server in this terminal until interrupted, instead of in the background daemon |
| `--json` | Print `{ url, base_url, ws_url, mcp_url, port, pid, worktree }` for scripts |

If you open the studio without a token, it asks you to paste the **Daemon Token** from
`.grafr/daemon.json`.

## Drilling down

The canvas has three levels. Click a node to descend; use the breadcrumbs at the top to go back.

| Level | Shows |
| :--- | :--- |
| **1 — Domain** | Domain Concept clusters |
| **2 — Modules** | Modules and external packages inside the selected cluster |
| **3 — Symbols** | Types, endpoints, data stores, and 1–2 hops of callables around the focus |

Selecting an entity opens the **neighborhood inspector**: signature, roles, relations,
inbound callers, contract links, bound concepts, active Change Operations, and SHACL violations.

## Lenses and filters

| Control | Effect |
| :--- | :--- |
| **Domain Lens** | Group by Domain Concept |
| **Role / Layer** | Group by Architectural Role |
| **Contract Link** | Highlight cross-language seams (HTTP routes, RPC names, SQL tables) |
| Heuristic edges toggle | Show or hide `heuristic` relations (hidden by default) |
| Utilities toggle | Show or hide cross-cutting utilities such as logging and telemetry |

## Status badges

Nodes carry badges that summarize their state at a glance:

| Badge | Meaning |
| :--- | :--- |
| **Curated** | A human ratified its Domain Concept binding |
| **Inferred** | A model or agent proposed its binding; awaiting review |
| **Pending Change** | A Change Operation targets it |
| **Drifted** | Its public interface changed since the binding was recorded |
| **Gate Failed** | The last verification run reported a failure involving it |

## Drawers

Four drawers across the top bar drive the same operations as the CLI:

| Drawer | What you can do | CLI equivalent |
| :--- | :--- | :--- |
| **Change Plan** | Add `RequireEntity` placeholders, draw `RequireRelation` edges, mark `ForbidRelation`, attach `IntentSpec`s, remove operations, complete the plan. The button shows the unsatisfied count. | `grafr plan …` |
| **Semantic & Curation** | Estimate and run enrichment; promote, reject, or merge concepts and bindings | `grafr enrich`, `grafr curate …` |
| **SHACL & Verify** | Enable built-in invariant templates; run verification | `grafr shapes …`, `grafr verify` |
| **SPARQL Workbench** | Run queries; matching entities are highlighted on the canvas | `grafr query` |

Every change writes through to the canonical files under `.grafr/` immediately; review it with
`git diff` like any other change.

## Live updates

The studio subscribes to the [WebSocket event stream](../reference/rest-api.md#websocket-events--get-apiv1events).
When an agent edits code, binds an operation, or runs verification, badges and plan status
update without a refresh.

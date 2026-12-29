# Visual Graph Studio

The studio is a React + TypeScript app compiled into the `grafr` binary and served by the
worktree daemon. It is a single hierarchical canvas, built on React Flow with `elkjs` layout,
that never shows more than about 150 nodes at once, so it stays readable on large repositories
([ADR-0007](../design/adr/0007.md)), and supports two audiences on one live graph
([ADR-0009](../design/adr/0009.md)).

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

## Explorer Mode & Architect Mode

Use the top-bar mode switcher (persisted in `localStorage`) or append `?mode=architect` /
`?mode=explorer` to the URL:

| Mode | Audience | What it emphasizes |
| :--- | :--- | :--- |
| **Explorer Mode** *(default)* | Product, stakeholders, onboarding engineers | Plain-English card labels (`Business Capability`, `Component`, `API Endpoint`, `Function`, `Data Model`, `Database`, `External Service`), narrative summaries, Global Search, Flow Trace, Blast-Radius Impact, Source Peek, and the Change Request Composer with handoff briefs |
| **Architect Mode** (`?mode=architect`) | Maintainers & architects | Domain / Role / Contract lenses, raw IRIs and signatures, SPARQL workbench, SHACL template authoring, semantic curation, and typed Change Plan authoring |

### Narrative summaries

Every card and inspector displays a plain-English summary resolved without mutating canonical
RDF graphs using a strict provenance priority:

`curated` (**Verified**) → `inferred` (**AI Summary**) → `docstring` (**From Docs**) → `synthesized` (**Auto Summary**)

## Drilling down

The canvas has three levels. Click a node to descend; use the breadcrumbs at the top to go back.

| Level | Shows |
| :--- | :--- |
| **1 — Domain** | Domain Concept clusters (traverses nested `skos:broader` hierarchies recursively) |
| **2 — Modules** | Modules and external packages inside the selected cluster |
| **3 — Symbols** | Types, endpoints, data stores, and 1–2 hops of callables around the focus |

In **Explorer Mode**, selecting a node opens the **Explorer Inspector** with plain-English
relationships, **Flow Trace**, **Blast-Radius Impact** (`Low Risk` / `Medium Risk` / `High Risk`
with affected capabilities, endpoints, modules, and active guardrails), and **Source Peek**
(path-confined snippet preview). In **Architect Mode**, selecting an entity opens the
**Neighborhood Inspector** with signature, roles, relations, inbound callers, contract links,
bound concepts, active Change Operations, and SHACL violations.

## Search & Flow View

- **Global Search** searches Domain Concepts, Modules, and symbols across the repository and
  jumps straight to the matching C4 level and parent cluster.
- **Flow View** traces `upstream`, `downstream`, or `both` directions (`depth` 1–4) from a focal
  entity — including cross-language **Contract Links** — and switches back cleanly to the C4
  hierarchy canvas.

## Lenses and filters

| Control | Mode | Effect |
| :--- | :--- | :--- |
| **Domain Lens** | Architect *(default in Explorer)* | Group by Domain Concept |
| **Role / Layer** | Architect | Group by Architectural Role |
| **Contract Link** | Architect | Highlight cross-language seams (HTTP routes, RPC names, SQL tables) |
| **Show Neighbors** | Explorer | Show or hide neighboring nodes connected across the current scope |
| **Show Tests & Fixtures** | Both | Show or hide unbound test, fixture, mock, benchmark, and example files (hidden by default) |
| Heuristic edges toggle | Both | Show or hide `heuristic` relations (hidden by default) |
| Utilities toggle | Both | Show or hide cross-cutting utilities such as logging and telemetry |

## Status badges

Nodes carry badges that summarize their state at a glance:

| Architect Label | Explorer Label | Meaning |
| :--- | :--- | :--- |
| **Curated** | **Verified** | A human ratified its Domain Concept binding |
| **Inferred** | **AI Draft** | A model or agent proposed its binding; awaiting review |
| **Pending Change** | **Change Planned** | A Change Operation targets it |
| **Drifted** | **Needs Review** | Its public interface changed since the binding was recorded |
| **Gate Failed** | **Rule Violation** | The last verification run reported a failure involving it |

## Drawers

The **Change Request Composer** (Explorer Mode), **Plan Draft Review Card**, **Review Changes vs. HEAD**, **System Overview**, **Manager Recipes**, and four **Architect Mode** drawers drive the
same operations as the CLI:

| Drawer / Card | Mode | What you can do | CLI / API equivalent |
| :--- | :--- | :--- | :--- |
| **System Overview** | Explorer | View repository KPIs, language breakdown, curation coverage, capabilities, and standing guardrails | `GET /api/v1/graph/overview` |
| **Manager Recipes** | Explorer | Run **Path Finder** (shortest multi-hop paths across services/tables), inspect **Vendor Footprint**, and audit the **Data Access Matrix** | `GET /api/v1/graph/paths`, `GET /api/v1/graph/overview` |
| **Review Changes vs. HEAD** | Both | Inspect visual diff (`+Added`, `~Interface Changed`, `-Removed`, `!Out of Scope`), Plan-vs-Reality Scorecard, Scope Fence verdict, and trigger `fast`/`affected`/`full` verification | `GET /api/v1/graph/diff`, `grafr verify` |
| **Plan Draft Review Card** | Both | Review AI-staged drafts in `.grafr/plan-draft.trig`, re-run SHACL simulation, approve into `.grafr/desired.trig`, discard, or copy the `"Draft a Plan with AI Agent"` prompt | `grafr plan draft show\|discard`, `grafr plan approve` |
| **Change Request Composer** | Explorer | Draft plain-English change requests and copy a stakeholder Markdown spec or coding-agent handoff prompt (`GET /api/v1/plan/brief`) | `grafr plan brief` |
| **Change Plan** | Architect | Add `RequireEntity` placeholders, draw `RequireRelation` edges, mark `ForbidRelation`, attach `IntentSpec`s, remove operations, complete the plan. The button shows the unsatisfied count. | `grafr plan …` |
| **Semantic & Curation** | Architect | Estimate and run enrichment (including background async jobs with live batch progress); promote, reject, or merge concepts and bindings | `grafr enrich`, `grafr curate …` |
| **SHACL & Verify** | Architect | Enable built-in invariant templates; run verification | `grafr shapes …`, `grafr verify` |
| **SPARQL Workbench** | Architect | Run queries; matching entities are highlighted on the canvas | `grafr query` |

Every change writes through to the canonical files under `.grafr/` immediately; review it with
`git diff` like any other change.

## Zero-Server Static Portal Mode

Export a read-only **Manager Portal** for offline sharing or CI artifact hosting using `grafr export html`:

```sh
grafr export html --out portal.html --single-file --redact-source --offline
```

When opened directly from `file://` or any static web host, the Studio automatically switches to
**Static Portal Mode** (`web/src/staticApi.ts`) backed by the embedded `StaticPortalSnapshot`:

- **Explorer Mode only:** System Overview, Manager Recipes (Path Finder, Vendor Footprint, Data
  Access Matrix), C4 drill-down, Global Search, Flow Trace, Blast-Radius Impact, and Guardrails
  all run deterministically in the browser with zero daemon or network calls.
- **Privacy by construction (`--redact-source`):** Source Peek, Architect editing drawers, raw
  code snippets, host paths, and daemon tokens are omitted and verified clean by
  `grafr-kernel::redaction`.

## Live updates

The studio subscribes to the [WebSocket event stream](../reference/rest-api.md#websocket-events--get-apiv1events).
When an agent edits code, binds an operation, runs verification, or a background enrichment job
advances through batches, badges, progress indicators, and plan status update without a refresh.

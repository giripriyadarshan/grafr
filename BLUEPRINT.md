# Grafr — Complete Engineering Blueprint

**Project Name:** `grafr`  
**Tagline:** Local-First W3C Semantic Codebase Graph, Architectural Control Plane & Verification Oracle  
**Target Architecture:** Single Native Rust Binary + Embedded Vite/React Web UI + Statically Bundled Two-Pass Tree-Sitter Resolvers + MCP Control Plane  
**Core Paradigm:** Epistemic graph separation (`ontology`, `vocabulary`, `actual`, `semantic`, `desired`) backed by W3C RDF 1.1 / SKOS / SPARQL / SHACL, write-through Git-native TriG/Turtle portability, explicit Change Plans, and a Dual-Verification Gate for external coding agents and CI.  
**Companion Domain Docs:** [GLOSSARY.md](./GLOSSARY.md) and [docs/adr/](./docs/adr/)

---

## Part 1: System & Technical Specification (Standard)

### 1.1 High-Level Architecture & Process Topology

`grafr` ships as a **single native Rust binary** that eliminates external database installations, Docker dependencies, Git branch split-brain, and cross-process RocksDB lock contention.

1. **Auto-Spawned Per-Worktree Daemon (`grafr serve` / background auto-daemon):**
   * **Exclusive Cache Ownership:** Only the daemon process ever opens the on-disk **Oxigraph (RocksDB)** cache in `.grafr/db/`. CLI commands and long-lived `stdio` MCP proxies **never** acquire RocksDB directly, preventing exclusive OS `LOCK` starvation across multiple agent windows ([ADR-0005](./docs/adr/0005-write-through-git-files-and-daemon-owned-cache.md)).
   * **Write-Through Canonical Git Storage:** Git-tracked `.grafr/*.ttl` and `.grafr/semantic/*.trig` files are the canonical source of truth. Every mutation to `ontology`, `vocabulary`, `semantic`, or `desired` writes through atomically to disk. `.grafr/db/` acts strictly as a disposable, rebuildable cache.
   * **Live Watcher & Branch-Switch Sync:** Runs a debounced filesystem watcher (`notify`) that incrementally re-indexes modified source files into `graph:actual`, computes **Interface Fingerprints** to detect **Semantic Drift**, and reloads `.grafr/db/` automatically whenever `git switch`, `git pull`, or `git merge` updates `.grafr/*.ttl` or `*.trig`.
   * **Worktree Isolation & Lifecycle:** Binds per Git worktree—preferring `127.0.0.1:7878` and automatically falling back to the next free localhost port when multiple parallel worktrees are active. Records `{ pid, port, socket, token }` with `0600` permissions in `.grafr/daemon.json`. Auto-spawned background daemons shut down cleanly after 15 minutes of inactivity when no Web UI session, active watcher, or IPC client remains.
   * **Three Concurrent Interfaces on One `tokio` Runtime:**
     * **Localhost HTTP + WebSocket Server (`127.0.0.1:<port>`):** Serves the embedded React SPA (`axum-frontend` + `rust-embed`) alongside authenticated REST/WS APIs for hierarchical architectural drill-down, Change Plan authoring, SPARQL queries, and live verification telemetry.
     * **Streamable HTTP MCP Endpoint (`/mcp`):** Stateless MCP `2026-07-28` server built with `rmcp` for external coding agents (Claude Code, Codex, Gemini CLI, Cursor, T3 Code).
     * **Local IPC Socket (`.grafr/daemon.sock` / Windows Named Pipe):** Low-latency local transport for CLI invocations and `stdio` MCP proxying.
2. **Thin Auto-Spawning CLI Proxy (`grafr query`, `grafr mcp`, `grafr verify`, `grafr enrich`, `grafr merge-driver`):**
   * On startup, probes `.grafr/daemon.sock`. If no live daemon responds, transparently spawns the per-worktree background daemon, waits for socket readiness, authenticates using `.grafr/daemon.json`, and proxies traffic (including long-lived `stdio` MCP sessions).

---

### 1.2 Verified Technology Stack

| Layer | Technology / Crate | Pinned Version | Rationale |
| :--- | :--- | :--- | :--- |
| **Core Runtime** | Rust (MSRV 1.90+) | `tokio` 1.x | Required by `tree-sitter` 0.27+ (1.90) and `rmcp` 3.x (1.88); single native binary performance. |
| **RDF & SPARQL Cache** | `oxigraph` (RocksDB default) | `0.5.13` | Embedded persistent RDF 1.1 quadstore; SPARQL 1.1 Query/Update + Turtle/TriG/N-Quads (`oxttl`). Avoid preliminary `rdf-12` triple terms and RDF/XML ([ADR-0002](./docs/adr/0002-w3c-rdf11-closed-ontology-explicit-materialization.md)). |
| **SHACL Validation** | `rudof_lib` | `0.3.42` | Native Rust SHACL validation against `Oxigraph` graphs (pin all `rudof` workspace crates to matching versions). |
| **Polyglot Code Extraction** | `tree-sitter` + custom 2-pass Rust resolver | `0.27.2` | Native `.scm` query extraction (`StreamingIterator`) + two-pass cross-file symbol/import resolution with `Resolved` vs. `Heuristic` edge confidence. Drops `tree-sitter-graph` (`tree-sitter 0.24` pin & single-file limit; [ADR-0004](./docs/adr/0004-two-pass-tree-sitter-with-edge-confidence.md)). |
| **MCP Control Plane** | `rmcp` + `rmcp-macros` | `3.12.1` | Official Rust MCP SDK supporting MCP `2026-07-28` stateless Streamable HTTP + `stdio` + `#[tool]` macros. |
| **HTTP & Embedded UI** | `axum` + `axum-frontend` + `rust-embed` | `0.8` / `0.2.2` / `8` | Single-binary SPA embedding in release builds; automatic Vite dev-server reverse proxy + HMR in dev builds. |
| **Visual Frontend** | React + TypeScript + Vite + **React Flow (`@xyflow/react`)** + **`elkjs`** | Latest stable | **Unified C4 Hierarchical Drill-Down Canvas:** Deterministic layered layouts across Domain Concepts $\rightarrow$ Modules $\rightarrow$ Types/Callables (`<150` visible nodes per level; drops Sigma.js WebGL hairballs per [ADR-0007](./docs/adr/0007-single-hierarchical-canvas-over-webgl-overview.md)). |
| **LLM Enrichment (BYOK)** | Custom `LlmProvider` trait (`reqwest`) | OpenAI, Anthropic, Gemini, Ollama | Scoped strictly to **Tier-3 semantic enrichment & SKOS concept induction** (structured output + schema validation; external MCP agents own all code edits per [ADR-0001](./docs/adr/0001-external-agents-own-code-edits.md)). |
| **Packaging & Releases** | `dist` (`cargo-dist`) | `0.34.0` | Automated CI builds for Linux (x64/ARM64), macOS (ARM64/x64), Windows (x64) + Homebrew, shell, and PowerShell installers with GitHub Artifact Attestations. |

#### Statically Bundled Deep Tier-1 Pack (v0.1) & Manifest/Seam Parsers
Compiled directly into the binary with `.scm` query files and two-pass module resolvers ([ADR-0004](./docs/adr/0004-two-pass-tree-sitter-with-edge-confidence.md)):
* **Deep Tier-1 Code Languages (v0.1):** Rust, TypeScript / TSX (including JavaScript), Python
* **Manifest & Cross-Boundary Seam Parsers (v0.1):** `Cargo.toml`, `package.json`, `pyproject.toml`, and `SQL` DDL/queries (powering **External Symbol** stubs and cross-language **Contract Links**)
* **Post-v0.1 Expansion Pack:** Go, Java, C, C++, C#

---

### 1.3 W3C Semantic Data Model, Ontology & Named Graph Architecture

To prevent deterministic code structure, probabilistic/curated domain mappings, standing architectural rules, and ephemeral change proposals from colliding, quads are partitioned across **five W3C Named Graphs** in Oxigraph:

| Named Graph IRI | Role | Mutability & Governance | Canonical Disk Backing |
| :--- | :--- | :--- | :--- |
| `urn:grafr:graph:ontology` | **Closed** structural & architectural metamodel (`gr:*` + explicit human extensions). Never mutated by LLMs. | Human-governed (**Governance Artifact**) | `.grafr/ontology.ttl` (Git-tracked) |
| `urn:grafr:graph:vocabulary` | **Open** SKOS `DomainConcept` scheme (`skos:prefLabel`, `skos:altLabel`, `skos:broader`, `skos:definition`, `gr:curationState`). | Hybrid (`Inferred` $\rightarrow$ `Curated`) | `.grafr/vocabulary.ttl` (Git-tracked) |
| `urn:grafr:graph:actual` | Tier-1 `CodeEntity` & `ExternalSymbol` triples (`Resolved` vs. `Heuristic`) + Tier-2 materialized `ArchitecturalRole`s & `ContractLink`s + local body AST hashes. | Ephemeral / Auto-rebuilt on file save | Local `.grafr/db/` cache only |
| `urn:grafr:graph:semantic` | First-class RDF 1.1 `gr:SemanticBinding` nodes linking `CodeEntity` $\rightarrow$ `skos:Concept` with `gr:interfaceFingerprint`, `gr:curationState`, and `prov:*` metadata. | Write-through; `Curated` protected from LLM overwrite | `.grafr/semantic/<module>.trig` (Git-tracked, sharded) |
| `urn:grafr:graph:desired` | Ephemeral **Change Plan** of typed **Change Operations** (`RequireEntity`, `RequireRelation`, `ForbidRelation`, `IntentSpec`) cleared once verified. | Human-authored (**Governance Artifact** during agent runs) | `.grafr/desired.trig` (Git-tracked while active) |

#### Core Namespace & Closed Base Ontology (`gr:`)
```turtle
@prefix gr:   <https://grafr.dev/ontology/core#> .
@prefix owl:  <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix xsd:  <http://www.w3.org/2001/XMLSchema#> .

# Tier 1: Code Entities & External Symbols
gr:CodeEntity         a owl:Class .
gr:Module             a owl:Class ; rdfs:subClassOf gr:CodeEntity .
gr:TypeDefinition     a owl:Class ; rdfs:subClassOf gr:CodeEntity .
gr:Callable           a owl:Class ; rdfs:subClassOf gr:CodeEntity .
gr:Endpoint           a owl:Class ; rdfs:subClassOf gr:Callable .
gr:DataStore          a owl:Class ; rdfs:subClassOf gr:CodeEntity .
gr:ExternalSymbol     a owl:Class .

# Tier 2: Materialized Architectural Roles (Closed Metamodel)
gr:ArchitecturalRole  a owl:Class .
gr:HttpHandler        a gr:ArchitecturalRole .
gr:Repository         a gr:ArchitecturalRole .
gr:EventPublisher     a gr:ArchitecturalRole .
gr:EventConsumer      a gr:ArchitecturalRole .
gr:hasRole            a owl:ObjectProperty ; rdfs:domain gr:CodeEntity ; rdfs:range gr:ArchitecturalRole .

# Structural & Cross-Boundary Relations
gr:defines            a owl:ObjectProperty ; rdfs:domain gr:Module ; rdfs:range gr:CodeEntity .
gr:StructuralRelation a owl:Class . # Reified edge node when carrying ResolutionConfidence ("resolved" | "heuristic")
gr:calls              a owl:ObjectProperty ; rdfs:domain gr:Callable .
gr:dependsOn          a owl:ObjectProperty .
gr:communicatesVia    a owl:ObjectProperty . # Cross-language Contract Link (HTTP route, RPC, SQL table)
gr:resolutionConfidence a owl:DatatypeProperty ; rdfs:range xsd:string . # "resolved" | "heuristic"

# Tier 3: First-Class RDF 1.1 Semantic Bindings (Zero Blank Nodes)
gr:SemanticBinding    a owl:Class .
gr:subjectEntity      a owl:ObjectProperty ; rdfs:domain gr:SemanticBinding ; rdfs:range gr:CodeEntity .
gr:boundConcept       a owl:ObjectProperty ; rdfs:domain gr:SemanticBinding ; rdfs:range skos:Concept .
gr:implementsConcept  a owl:ObjectProperty ; rdfs:domain gr:CodeEntity ; rdfs:range skos:Concept .
gr:interfaceFingerprint a owl:DatatypeProperty ; rdfs:range xsd:string .
gr:curationState      a owl:DatatypeProperty ; rdfs:range xsd:string . # "inferred" | "curated"
gr:driftState         a owl:DatatypeProperty ; rdfs:range xsd:string . # "verified" | "drifted"

# Ephemeral Change Plan Operations (graph:desired)
gr:ChangeOperation    a owl:Class .
gr:RequireEntity      a owl:Class ; rdfs:subClassOf gr:ChangeOperation .
gr:RequireRelation    a owl:Class ; rdfs:subClassOf gr:ChangeOperation .
gr:ForbidRelation     a owl:Class ; rdfs:subClassOf gr:ChangeOperation .
gr:IntentSpec         a owl:Class ; rdfs:subClassOf gr:ChangeOperation .
gr:intentPrompt       a owl:DatatypeProperty ; rdfs:range xsd:string .
gr:realizedBy         a owl:ObjectProperty ; rdfs:domain gr:RequireEntity ; rdfs:range gr:CodeEntity .
```

#### Deterministic IRI Schemes, Interface Fingerprints & File-Move Relocation
* **In-Repo Code Entity IRIs:** `urn:grafr:entity:<repo_relative_path>#<qualified_symbol>` (e.g., `urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge`, with parameter-type disambiguators where overloadable).
* **External Symbol IRIs:** `urn:grafr:ext:<ecosystem>:<package>#<symbol>` (e.g., `urn:grafr:ext:cargo:sqlx#PgPool`, `urn:grafr:ext:npm:@prisma/client#PrismaClient`), minted directly from manifests and import statements without indexing `node_modules/`, `target/`, or `.venv/`.
* **Deterministic Binding & Operation IRIs (Zero Blank Nodes):** Every `gr:SemanticBinding`, `skos:Concept`, and `gr:ChangeOperation` receives a deterministic slug or content-hash IRI (`urn:grafr:binding:<hash>`); blank nodes (`_:b0`) are strictly forbidden in all exported files.
* **Interface Fingerprints & Auto-Relocation ([ADR-0006](./docs/adr/0006-interface-fingerprints-and-curation-protection.md)):**
  * Git-tracked `gr:SemanticBinding` records store `gr:interfaceFingerprint` (BLAKE3 digest of the normalized public signature + outbound `Resolved` structural dependencies). Internal function-body edits that leave the public contract intact do **not** trigger `drifted` status or dirty Git `.trig` files.
  * Full normalized body AST hashes remain strictly inside local `.grafr/db/`. When a symbol moves across files (`src/billing/checkout.rs` $\rightarrow$ `src/billing/service.rs`), the indexer matches its body/signature hash and automatically updates affected `gr:SemanticBinding` subject IRIs rather than orphaning them.

#### Portable Git-Native Repository Layout (`.grafr/`)
```text
.grafr/
├── config.toml                  # Language settings, LLM enrichment profile (no secrets), test commands [Governance Artifact]
├── ontology.ttl                 # Closed structural & architectural OWL/RDFS metamodel [Governance Artifact]
├── vocabulary.ttl               # SKOS DomainConcept scheme with Inferred/Curated states (Git-tracked)
├── desired.trig                 # Active ephemeral Change Plan operations & IntentSpecs [Governance Artifact]
├── semantic/                    # Sharded RDF 1.1 SemanticBindings per top-level directory (Git-tracked)
│   ├── billing.trig
│   └── auth.trig
├── shapes/
│   └── architecture.shacl.ttl   # Standing SHACL Architectural Invariants [Governance Artifact]
├── queries/                     # Optional custom .scm / Tier-2 SPARQL role overrides (Git-tracked)
├── db/                          # Disposable RocksDB Oxigraph cache (.gitignore'd)
├── daemon.json                  # 0600 per-worktree { pid, port, socket, token } (.gitignore'd)
└── daemon.sock                  # Per-worktree local IPC socket (.gitignore'd)
```

---

### 1.4 APIs & Interfaces

#### A. Embedded Web UI REST & WebSocket API (`127.0.0.1:<port>/api/v1`)
All HTTP and WebSocket endpoints require the daemon session token (`HttpOnly; SameSite=Strict` cookie exchanged from the `#token=...` launch URL fragment, or `Authorization: Bearer <token>`) plus strict `Host` / `Origin` checks.

* `GET /graph/hierarchy?level=domain|module|symbol&parent=<iri>&lens=<lens>` — Returns `<150`-node hierarchical C4 slice + edges pre-structured for React Flow + `elkjs` deterministic layout.
* `GET /graph/neighborhood?uri=<iri>&depth=2&include_heuristic=false` — Returns 1–2 hop structural, contract-link, and semantic neighborhood, active Change Operations, SHACL violations, and drift/curation badges.
* `POST /plan/mutate` — Applies human visual mutations (`RequireEntity`, `RequireRelation`, `ForbidRelation`, `IntentSpec`, or clear completed plan) via atomic write-through to `.grafr/desired.trig`.
* `POST /semantic/enrich` — Estimates token/cost upfront (dry-run mode) or executes lazy BYOK/Ollama SKOS concept induction and `Inferred` binding generation on a selected module or drifted slice.
* `POST /semantic/curate` — Promotes `Inferred` concepts/bindings to `Curated`, rejects noisy suggestions, or merges duplicate SKOS concepts across `.grafr/vocabulary.ttl` and `.grafr/semantic/*.trig`.
* `POST /verify/run` — Executes the Dual-Verification Gate (Governance Artifact integrity check + Change Plan satisfaction + `rudof` SHACL validation + configured Behavioral Gate commands).
* `POST /sparql` — Expert escape hatch executing SPARQL Query (or explicitly confirmed Update against `vocabulary`/`semantic`/`desired`; `actual` is read-only).
* `WS /events` — Streams incremental re-indexing, file-move relocations, Semantic Drift flags, Change Plan progress, and verification diagnostics in real time.

#### B. MCP Server Tools & Resources (`rmcp` `3.12.1` — `stdio` proxy & `/mcp`)
Designed so external coding agents (Claude Code, Codex, Gemini CLI, Cursor) treat `grafr` as their architectural specification and verification oracle without needing to write raw SPARQL or SHACL ([ADR-0001](./docs/adr/0001-external-agents-own-code-edits.md), [ADR-0002](./docs/adr/0002-w3c-rdf11-closed-ontology-explicit-materialization.md)):

| MCP Primitive | Name | Description |
| :--- | :--- | :--- |
| **Tool** | `get_reconciliation_plan` | Evaluates active **Change Operations** in `graph:desired` against `graph:actual`, returning unsatisfied `RequireEntity`, `RequireRelation`, `ForbidRelation`, and `IntentSpec` items alongside affected callers, `DomainConcept` definitions, and applicable **Architectural Invariants**. |
| **Tool** | `bind_change_operation` | Binds a proposed placeholder entity IRI (`gr:RequireEntity`) to the concrete `CodeEntity` IRI the agent created in code (`gr:realizedBy`) without mutating protected plan requirements. |
| **Tool** | `get_semantic_context` | Given a `DomainConcept` IRI, `CodeEntity` IRI, or file path, returns its k-hop architectural neighborhood (`Resolved` edges, cross-language `ContractLink`s, inbound callers, and `Curated` domain bindings). |
| **Tool** | `verify_changes` | Verifies **Governance Artifact** integrity, triggers incremental `tree-sitter` re-indexing + Tier-2 role materialization, checks Change Plan convergence, runs `rudof` SHACL validation (enforcing strictly on `Resolved` edges by default), and executes Behavioral Gate commands—returning structured diagnostics. |
| **Tool** | `propose_semantic_annotations` | Registers new `Inferred` SKOS `DomainConcept`s or `SemanticBinding`s for newly written code (tagged with agent provenance; never overwrites `Curated` entries). |
| **Tool** | `list_domain_concepts` | Searches and lists existing SKOS `DomainConcept`s (`prefLabel`, `altLabel`, `broader`, definitions) so agents reuse established domain language before proposing terms. |
| **Tool** | `query_sparql` | Expert read-only SPARQL query escape hatch across `actual`, `semantic`, `desired`, `ontology`, and `vocabulary`. |
| **Resource** | `grafr://ontology` | Exposes `.grafr/ontology.ttl` and `.grafr/vocabulary.ttl`. |
| **Resource** | `grafr://shapes` | Exposes active SHACL **Architectural Invariants** so agents know standing boundaries *before* editing code. |
| **Resource** | `grafr://plan` | Exposes the active **Change Plan** (`.grafr/desired.trig`) in structured human/agent-readable summary form. |

---

### 1.5 Security, Governance Integrity & Scalability Mitigations

* **BYOK Secret Hygiene:** API keys are never stored in `.grafr/config.toml` or exported files. Keys resolve strictly from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) or OS-native keyring (`keyring` crate). Local Ollama requires no keys and supports 100% air-gapped enrichment.
* **Authenticated Localhost & DNS-Rebinding Hardening:** Daemon HTTP and `/mcp` endpoints bind strictly to `127.0.0.1`, enforce strict `Host` / `Origin` checks, **and** require the `0600` per-session token from `.grafr/daemon.json` (bootstrapped via `#token=...` URL fragment into an `HttpOnly; SameSite=Strict` cookie for the Web UI) so local SSRF or unprivileged processes cannot trigger paid LLM enrichment or test commands.
* **Governance Artifact Integrity Against Agent Self-Tampering:** `.grafr/shapes/`, `.grafr/config.toml`, `.grafr/ontology.ttl`, and `.grafr/desired.trig` (excluding explicit `gr:realizedBy` bindings recorded via `bind_change_operation`) are protected **Governance Artifacts**. During `verify_changes` and `grafr verify --ci`, any unauthorized uncommitted working-tree diff to Governance Artifacts relative to `HEAD` (or a human-signed baseline hash) immediately fails verification unless `--allow-governance-edits` or explicit Web UI approval is granted.
* **Safe Behavioral Gate Execution:** Behavioral verification runs only explicit commands declared in `.grafr/config.toml`, requiring one-time interactive human trust confirmation (`grafr trust`) on newly cloned repositories.
* **Zero-Conflict Git Serialization & Semantic Merge Driver ([ADR-0005](./docs/adr/0005-write-through-git-files-and-daemon-owned-cache.md)):**
  * Blank nodes are banned across all exported files; prefixes and triple ordering are canonically sorted.
  * Semantic bindings shard per top-level directory (`.grafr/semantic/<module>.trig`) to isolate concurrent team work.
  * `grafr init` configures `.gitattributes` to invoke `grafr merge-driver`, a built-in 3-way RDF triple-set merge driver that resolves concurrent branch additions/deletions semantically without manual Turtle/TriG conflict editing.
* **Scalability on Large Repos (100k+ LOC):**
  * Parallel `rayon` parsing + two-pass symbol resolution feeds batched Oxigraph `Store::bulk_loader()` on cold cache build, then incremental per-file replacement + targeted Tier-2 SPARQL `INSERT` materialization on file save.
  * Hierarchical C4 drill-down in React Flow + `elkjs` keeps visible node counts under 150 at every zoom level.

---

## Part 2: Feature Specifications (Feature-wise)

### F1: Zero-Ops Setup, Two-Pass Extraction & External Symbol Stubs
* **Description:** Running `grafr init` configures `.grafr/`, wires `grafr merge-driver` into `.gitattributes`, auto-spawns the worktree daemon, and runs two-pass `tree-sitter 0.27.2` extraction across Rust, TypeScript/TSX, Python, manifests, and SQL.
* **Acceptance Criteria:**
  * Indexes a 50,000-LOC repo in under 5 seconds on a modern laptop CPU with zero external language toolchains.
  * Pass 1 extracts `Module`, `TypeDefinition`, `Callable`, `Endpoint`, `DataStore`, imports, and manifest declarations; Pass 2 resolves cross-file imports/symbols and tags every dependency edge with `ResolutionConfidence` (`resolved` vs. `heuristic`).
  * Mints deterministic `ExternalSymbol` stubs (`urn:grafr:ext:<ecosystem>:<package>#<symbol>`) without traversing `node_modules/`, `target/`, or `.venv/`.
* **Edge Cases:**
  * *Syntax errors in WIP files:* `tree-sitter` error recovery preserves valid sibling declarations while tagging the file module with `gr:hasParseError true`.
  * *File moves/renames:* Cached body/signature hashes in `.grafr/db/` detect moved entities and rewrite affected `SemanticBinding` IRIs automatically.

### F2: 3-Tier Hybrid Semantic Layering & Curation Lifecycle
* **Description:** Separates deterministic structure from governed domain semantics:
  * **Tier 1 (Zero Tokens):** Two-pass `tree-sitter` structural entities, external symbol stubs, and confidence-tagged structural relations.
  * **Tier 2 (Zero Tokens):** Deterministic SPARQL `INSERT` / Rust materialization passes classifying `ArchitecturalRole`s (via `ExternalSymbol` framework usage and structural patterns) and linking cross-language **Contract Links** (`gr:communicatesVia` matching HTTP route templates, RPC names, and SQL table identifiers).
  * **Tier 3 (Lazy BYOK / Ollama LLM):** User selects a module or drifted slice to map code entities onto **SKOS `DomainConcept`s** in `vocabulary.ttl` via `SemanticBinding` records—never mutating `ontology.ttl` ([ADR-0002](./docs/adr/0002-w3c-rdf11-closed-ontology-explicit-materialization.md)).
* **Acceptance Criteria:**
  * Displays an upfront **token & cost estimate** before invoking any external BYOK provider.
  * Injects existing `vocabulary.ttl` labels so the model reuses established concepts before proposing new ones.
  * All LLM/agent-created concepts and bindings enter as `Inferred`; human-promoted `Curated` records are never overwritten by subsequent `grafr enrich` runs ([ADR-0006](./docs/adr/0006-interface-fingerprints-and-curation-protection.md)).
  * `SemanticDrift` triggers only when an entity's **Interface Fingerprint** changes, ignoring purely internal body edits.

### F3: Unified Hierarchical Visual Graph Studio
* **Description:** Running `grafr serve` opens `http://127.0.0.1:<port>/#token=...`, presenting a C4-style hierarchical drill-down studio built on React Flow + `elkjs` ([ADR-0007](./docs/adr/0007-single-hierarchical-canvas-over-webgl-overview.md)).
* **Acceptance Criteria:**
  * **Three Deterministic Drill-Down Levels:** Domain Concept Clusters $\rightarrow$ Modules & External Packages $\rightarrow$ Types, Endpoints, DataStores & 1–2 hop Callables (`<150` nodes per view).
  * **Semantic Lenses & Confidence Toggles:** Switch between Domain Lens, Layer/Role Lens, and Cross-Language Contract Lens; toggle `Heuristic` edges and cross-cutting utilities (logging/telemetry) on or off.
  * **Visual Change Plan Authoring:** Add `RequireEntity` placeholders, draw `RequireRelation` edges, mark existing edges as `ForbidRelation` (red dashed removal), and attach `IntentSpec` prompts—writing through immediately to `.grafr/desired.trig`.
  * **Live Status Badges:** Green (`Curated` / verified), Cyan (`Inferred`), Blue (`ChangeOperation` pending), Amber (`SemanticDrift` interface mismatch), Red (`SHACL` or `Behavioral Gate` failure).

### F4: Agent Reconciliation Protocol & Dual-Verification Gate
* **Description:** Turns an active **Change Plan** + **Architectural Invariants** into verified code via external MCP coding agents ([ADR-0001](./docs/adr/0001-external-agents-own-code-edits.md), [ADR-0003](./docs/adr/0003-ephemeral-change-plans-over-state-snapshots.md)).
  * Workflow: Human authors or approves a Change Plan in the Web UI (or `.grafr/desired.trig`), then instructs Claude Code / Codex / Gemini CLI / Cursor: *"Reconcile the active Grafr change plan."* The agent calls `get_reconciliation_plan` + `get_semantic_context` $\rightarrow$ edits code $\rightarrow$ calls `bind_change_operation` for newly created entities $\rightarrow$ calls `verify_changes` until green.
* **Acceptance Criteria:**
  * **Governance Check passes** only when protected **Governance Artifacts** (`shapes/`, `config.toml`, `ontology.ttl`, `desired.trig` requirements) have zero unauthorized working-tree edits.
  * **Semantic Gate passes** only when every `RequireEntity`, `RequireRelation`, and `ForbidRelation` in `graph:desired` is satisfied in `graph:actual` AND `rudof_lib` reports zero `sh:Violation` errors across `Resolved` edges.
  * **Behavioral Gate passes** only when configured test, lint, and typecheck commands in `.grafr/config.toml` exit `0`.
  * Upon human acceptance (or `grafr plan complete`), satisfied operations in `.grafr/desired.trig` are cleared cleanly so `desired.trig` stays empty at rest.

### F5: Write-Through Git Portability & Semantic Merge Driver
* **Description:** Keeps `.grafr/` seamlessly synchronized across branches, worktrees, and teammates without manual export steps.
* **Acceptance Criteria:**
  * Every graph mutation writes canonically sorted, zero-blank-node Turtle/TriG directly to `.grafr/`.
  * Teammates cloning the repo run `grafr serve` or `grafr verify` and immediately get the full domain architecture with zero LLM calls.
  * Parallel branch enrichments in `.grafr/vocabulary.ttl` and `.grafr/semantic/*.trig` auto-merge cleanly via `grafr merge-driver`.

### F6: Architectural Rule Templates, SPARQL Workbench & CI Enforcement
* **Description:** Ships opinionated SHACL rule templates for common architectural invariants alongside an expert SPARQL workbench and CI CLI gate.
* **Acceptance Criteria:**
  * Built-in one-click SHACL rule templates: *"Forbid circular module dependencies"*, *"Layer A must not depend on Layer B or External Package X"*, *"All public Endpoints must have a Curated DomainConcept binding"*.
  * Embedded read/highlight SPARQL Workbench highlights query matches directly in the active React Flow hierarchy level.
  * `grafr verify --ci` runs headlessly in GitHub Actions / GitLab CI, failing non-zero on Governance tampering or SHACL `sh:Violation` errors.

---

## Part 3: Implementation Roadmap (Timeline-based)

Designed as iterative vertical slices where every phase produces a working, verifiable deliverable.

### Phase 1: Two-Pass Extraction Engine & Write-Through RDF Core (Weeks 1–3)
* **Goal:** Fast two-pass `tree-sitter 0.27.2` extraction into Oxigraph `0.5.13` + canonical zero-blank-node Turtle/TriG storage and Git merge driver.
* **Milestones:**
  * Initialize Cargo workspace (`grafr-core`, `grafr-extract`, `grafr-cli`, `grafr-mcp`, `grafr-server`).
  * Implement Oxigraph `0.5.13` RDF 1.1 wrapper with the 5 Named Graphs, write-through `.ttl`/sharded `.trig` serializer (zero blank nodes), and `grafr merge-driver`.
  * Build `tree-sitter 0.27.2` `.scm` extractors + two-pass Rust symbol/import resolver (`Resolved` vs. `Heuristic`) for **Rust, TypeScript/TSX, Python**, manifests (`Cargo.toml`, `package.json`, `pyproject.toml`), and `SQL`, including `ExternalSymbol` stubs and **Interface Fingerprints**.
  * **Exit Criteria:** `grafr init && grafr query "SELECT ..."` indexes a 50k-LOC Rust/TS/Python repo in `<5s`, distinguishes `Resolved` vs. `Heuristic` edges, relocates bindings across file moves, and passes semantic 3-way Git merge tests.

### Phase 2: Auto-Daemon IPC, Tier-2 Materialization, SHACL & Tier-3 Enrichment (Weeks 4–6)
* **Goal:** Eliminate RocksDB lock races, materialize architectural roles & cross-language seams, enforce SHACL invariants, and add governed BYOK SKOS enrichment.
* **Milestones:**
  * Build per-worktree auto-spawning daemon (`daemon.sock` + `0600` `daemon.json` token + dynamic port fallback + idle shutdown + `notify` Git branch-switch reload).
  * Implement deterministic Tier-2 SPARQL `INSERT` materialization for `ArchitecturalRole`s and cross-language `ContractLink`s (`gr:communicatesVia` for HTTP routes & SQL tables).
  * Integrate `rudof_lib 0.3.42` SHACL validation + starter `architecture.shacl.ttl` templates + Governance Artifact tamper detection.
  * Implement `LlmProvider` (OpenAI, Anthropic, Gemini, Ollama) strictly for SKOS `DomainConcept` & `SemanticBinding` induction with upfront cost estimation and `Inferred` / `Curated` protection.
  * **Exit Criteria:** Multiple concurrent CLI invocations share the auto-daemon seamlessly; `grafr enrich` produces validated SKOS bindings unaffected by internal function-body edits; `grafr verify --ci` enforces SHACL rules and blocks Governance tampering.

### Phase 3: MCP Control Plane & Typed Change Plan Verification (Weeks 7–8)
* **Goal:** Enable external coding agents (Claude Code, Codex, Gemini CLI, Cursor) to consume semantic context and reconcile typed Change Plans autonomously.
* **Milestones:**
  * Implement `rmcp 3.12.1` server over both daemon-proxied `stdio` (`grafr mcp`) and authenticated `/mcp` Streamable HTTP.
  * Build the typed **Change Plan** evaluator (`RequireEntity`, `RequireRelation`, `ForbidRelation`, `IntentSpec`, `bind_change_operation`).
  * Implement `verify_changes` combining Governance integrity + incremental re-index + Change Plan check + `rudof_lib` SHACL + trusted Behavioral Gate execution (`grafr trust`).
  * Validate end-to-end with MCP Inspector and real external coding agents implementing multi-file additions and dependency removals.
  * **Exit Criteria:** Authoring a `RequireEntity` + `ForbidRelation` plan in `.grafr/desired.trig` lets an external MCP agent implement the feature, break the forbidden dependency, bind the realized symbol, and pass `verify_changes` without touching protected Governance files.

### Phase 4: Embedded Hierarchical Visual Graph Studio (Weeks 9–11)
* **Goal:** Ship the single-canvas C4 hierarchical visual studio compiled directly into the native binary.
* **Milestones:**
  * Scaffold React + TypeScript + Vite SPA embedded via `axum-frontend 0.2.2` + `rust-embed 8` with `#token=...` cookie bootstrap and `Host`/`Origin` middleware.
  * Build the unified **React Flow + `elkjs` Hierarchical Canvas** (Domain Concepts $\rightarrow$ Modules $\rightarrow$ Symbols) with semantic lenses, `Resolved`/`Heuristic` edge toggles, and live verification/drift/curation badges.
  * Build interactive **Change Plan** authoring controls (`RequireEntity`, `RequireRelation`, `ForbidRelation`, `IntentSpec`), Curation review drawer (`Inferred` $\rightarrow$ `Curated` / Concept merge), SHACL template builder, and SPARQL highlight workbench.
  * **Exit Criteria:** Smooth visual drill-down on a 100k-LOC polyglot repo (`<150` visible nodes at every level), live WebSocket updates as an external coding agent reconciles a visually authored Change Plan to green.

### Phase 5: Hardening, Golden Corpus & Cross-Platform Packaging (Weeks 12–13)
* **Goal:** Polish cross-platform distribution, security hardening, and regression benchmarks for `v0.1.0`.
* **Milestones:**
  * Build polyglot golden test suites covering cross-file resolution accuracy, cross-language HTTP/SQL `ContractLink` matching, file-move binding relocation, and `grafr merge-driver` conflict resolution.
  * Integrate OS keyring support (`keyring` crate) and audit localhost auth/CSRF/trust prompts.
  * Configure `dist 0.34.0` GitHub Actions release pipeline for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows (`x86_64`) with Homebrew, shell, and PowerShell installers + GitHub Artifact Attestations.
  * **Exit Criteria:** Tagged `v0.1.0` binary installs cleanly via `brew install` / `curl | sh` and passes end-to-end verification across multi-worktree agent workflows.

# Data Model & Named Graphs

Grafr stores everything as W3C RDF 1.1 quads. Facts of different kinds have different owners
and lifetimes, so they live in **five separate Named Graphs**:

| Named Graph | Contains | Who writes it | Stored in |
| :--- | :--- | :--- | :--- |
| `urn:grafr:graph:ontology` | The **closed** metamodel: kinds of entities, roles, and relations (`gr:*`) | Humans only — a **Governance Artifact** | `.grafr/ontology.ttl` |
| `urn:grafr:graph:vocabulary` | The **open** SKOS scheme of **Domain Concepts** | LLM/agents propose (`inferred`), humans ratify (`curated`) | `.grafr/vocabulary.ttl` |
| `urn:grafr:graph:actual` | Code Entities, External Symbols, structural relations, Architectural Roles, Contract Links | The indexer, automatically, on every save | `.grafr/db/` cache only |
| `urn:grafr:graph:semantic` | **Semantic Bindings** linking Code Entities to Domain Concepts | Enrichment, agents, curation | `.grafr/semantic/<module>.trig` |
| `urn:grafr:graph:desired` | The active **Change Plan** | Humans — a **Governance Artifact** during agent runs | `.grafr/desired.trig` |

`graph:actual` is never committed: it can always be rebuilt from source. The other four are
committed, so a teammate who clones the repository gets the full domain model without any LLM
calls.

## Three tiers of knowledge

| Tier | Produced by | Cost | Graph |
| :--- | :--- | :--- | :--- |
| **Tier 1 — Structure** | Two-pass `tree-sitter` extraction: modules, types, callables, endpoints, data stores, imports, manifest dependencies | No tokens | `actual` |
| **Tier 2 — Roles & seams** | Deterministic materialization: Architectural Roles (HTTP handler, repository, event publisher/consumer) and cross-language Contract Links (HTTP routes, RPC names, SQL tables) | No tokens | `actual` |
| **Tier 3 — Domain semantics** | Optional, on-demand LLM enrichment (BYOK or local Ollama) mapping entities to Domain Concepts | Tokens (estimated up front) | `vocabulary`, `semantic` |

## Supported languages

| Kind | Supported |
| :--- | :--- |
| Code (deep, two-pass) | Rust, TypeScript / TSX / JavaScript, Python |
| Manifests | `Cargo.toml`, `package.json`, `pyproject.toml` |
| Cross-boundary | SQL DDL and queries |
| Planned | Go, Java, C, C++, C# |

## Resolution confidence

Pass 1 extracts declarations and imports from each file. Pass 2 resolves imports and symbol
references across files. Every structural relation is then tagged:

- **`resolved`** — the target was resolved deterministically to one Code Entity or External Symbol.
- **`heuristic`** — the target was inferred by name matching or another best-effort strategy.

SHACL invariants and Change Plan checks consider **only resolved edges by default**, so a
guessed edge never causes a false violation. Pass `--include-heuristic` (CLI) or
`include_heuristic: true` (MCP/REST) to include heuristic edges.

## IRI schemes

Grafr never uses blank nodes. Every node has a stable IRI, so diffs and merges stay meaningful.

| Node | IRI pattern | Example |
| :--- | :--- | :--- |
| Module | `urn:grafr:entity:<repo-relative-path>` | `urn:grafr:entity:src/billing/checkout.rs` |
| In-repo Code Entity | `urn:grafr:entity:<repo-relative-path>#<qualified-symbol>` | `urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge` |
| External Symbol | `urn:grafr:ext:<ecosystem>:<package>#<symbol>` | `urn:grafr:ext:cargo:sqlx#PgPool`, `urn:grafr:ext:npm:@prisma/client#PrismaClient` |
| Domain Concept | `urn:grafr:concept:<slug>` | `urn:grafr:concept:refunds` |
| Semantic Binding | `urn:grafr:binding:<hash>` | `urn:grafr:binding:3f9a…` |
| Reified structural relation | `urn:grafr:relation:<hash>` | — |
| Change Operation | `urn:grafr:plan:<kind>:<hash>` | `urn:grafr:plan:forbid-relation:9c1e…` |

External Symbols are created from manifests and import statements; Grafr never indexes
`node_modules/`, `target/`, or `.venv/`.

## Interface Fingerprints and drift

Each Semantic Binding records the **Interface Fingerprint** of its Code Entity when the binding
was made: a BLAKE3 digest of the normalized public signature plus its outbound **resolved**
dependencies ([ADR-0006](../design/adr/0006.md)).

- Editing a function **body** without changing its public contract does **not** change the
  fingerprint and does not touch any Git-tracked file.
- Changing the **signature or outbound dependencies** marks the binding `drifted`
  (`gr:driftState`). This is **Semantic Drift**; the binding should be reviewed or regenerated.

Full body hashes are kept only in the local `.grafr/db/` cache. When a symbol moves to another
file, the indexer matches it by hash and rewrites the subject IRI of every affected binding
instead of orphaning them.

## Curation states

Domain Concepts and Semantic Bindings have a `gr:curationState`:

- **`inferred`** — proposed by an LLM or agent; may be revised or replaced by later runs.
- **`curated`** — ratified by a human; enrichment and agents never overwrite it.

See [Semantic Enrichment & Curation](../guides/enrichment.md) and the full
[Ontology reference](../reference/ontology.md).

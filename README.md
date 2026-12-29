<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/giripriyadarshan/grafr/main/docs/assets/grafr-banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/giripriyadarshan/grafr/main/docs/assets/grafr-banner-light.svg">
  <img alt="Grafr — Local-first semantic codebase graph, architectural control plane, and verification oracle" src="https://raw.githubusercontent.com/giripriyadarshan/grafr/main/docs/assets/grafr-banner-dark.svg" width="880">
</picture>

<p><strong>Verifiable architectural ground truth and tamper-proof verification oracle for coding agents — with an embedded C4 visual studio for humans.</strong></p>

<p>
  <a href="https://github.com/giripriyadarshan/grafr/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/giripriyadarshan/grafr/ci.yml?branch=main&label=CI&logo=githubactions&logoColor=white"></a>
  <a href="https://github.com/giripriyadarshan/grafr/actions/workflows/formal-verify.yml"><img alt="Kani Proofs" src="https://img.shields.io/github/actions/workflow/status/giripriyadarshan/grafr/formal-verify.yml?branch=main&label=Kani%20Proofs&logo=rust&logoColor=white"></a>
  <a href="https://github.com/giripriyadarshan/grafr/actions/workflows/security-audit.yml"><img alt="Security Audit" src="https://img.shields.io/github/actions/workflow/status/giripriyadarshan/grafr/security-audit.yml?branch=main&label=Security%20Audit&logo=dependabot&logoColor=white"></a>
  <a href="https://crates.io/crates/grafr-cli"><img alt="crates.io" src="https://img.shields.io/crates/v/grafr-cli?logo=rust&logoColor=white"></a>
  <a href="https://github.com/giripriyadarshan/grafr/releases/latest"><img alt="GitHub Release" src="https://img.shields.io/github/v/release/giripriyadarshan/grafr?logo=github"></a>
  <a href="https://grafr.giripriyadarshan.com/"><img alt="Documentation" src="https://img.shields.io/badge/docs-mdBook-0ea5e9?logo=mdbook&logoColor=white"></a>
  <a href="https://github.com/giripriyadarshan/grafr/blob/main/LICENSE"><img alt="License: MITNC-1.0" src="https://img.shields.io/badge/license-MITNC--1.0-64748b"></a>
</p>

<p>
  <a href="https://grafr.giripriyadarshan.com/">Documentation</a> &nbsp;·&nbsp;
  <a href="#quickstart">Quickstart</a> &nbsp;·&nbsp;
  <a href="#visual-graph-studio">Visual Studio</a> &nbsp;·&nbsp;
  <a href="#connect-your-coding-agent">MCP for Agents</a> &nbsp;·&nbsp;
  <a href="#how-it-works">How It Works</a> &nbsp;·&nbsp;
  <a href="https://github.com/giripriyadarshan/grafr/blob/main/SECURITY.md">Security</a>
</p>

</div>

---

## Why Grafr?

Coding agents navigate repositories by grep and heuristics — drifting across layer boundaries, inventing parallel abstractions, or even weakening tests and configs to pass. Meanwhile, hand-drawn architecture diagrams rot the day after they are written.

> **Grafr never edits your source code.** External coding agents own code edits; Grafr owns the architectural specification, semantic context, and tamper-proof verification oracle.

- **Deterministic polyglot graph (12+ languages & schema seams)** — Statically bundled two-pass `tree-sitter` extraction (`Rust`, `TypeScript`/`TSX`/`JavaScript`, `Python`, `Go`, `Java`, `Kotlin`, `C#`, `PHP`, `Ruby`, `C`/`C++`, `SQL`) plus `OpenAPI` and `Protobuf` Rosetta Stone schema seams. Tags every edge as **Resolved** or **Heuristic**, materializes `gr:implements`/`gr:extends` and directional contract predicates (`gr:readsFrom`, `gr:writesTo`, `gr:callsEndpoint`, `gr:publishesTo`, `gr:subscribesTo`), and tracks `gr:verifies` test traceability with zero LLM tokens.
- **13-tool MCP Control Plane v2, Plan Drafting & Scope Fences** — Agents search architecture, analyze blast radius, and stage **Plan Drafts** (`.grafr/plan-draft.trig`) with pre-flight SHACL simulation (`simulate_change_plan`) before explicit human approval (`grafr plan approve`). Stage 1 Governance enforces Kani-verified **Scope Fences**, standing **SHACL Architectural Invariants**, `--pr-report` Markdown summaries, and deterministic JSON **Verification Receipts** (`grafr verify --receipt`).
- **Git-native shared domain memory** — Five W3C RDF 1.1 Named Graphs persist as canonical, blank-node-free Turtle/TriG files, merged semantically across branches with `grafr merge-driver`. BLAKE3 **Interface Fingerprints** protect human-curated concepts from overwrite and flag drift automatically.
- **Embedded Visual Graph Studio & Shareable Manager Portal** — Compiled straight into the single Rust binary (`grafr serve`). Opens in plain-English **Explorer Mode** (System Overview, Path Finder, Vendor Footprint, Data Access Matrix, Flow Trace, Blast-Radius Impact, Plan Draft Review Card, Visual Review Diff vs. `HEAD`), switches to **Architect Mode** (SPARQL workbench, SHACL shapes, Change Plan authoring, live WebSocket updates), and exports zero-server offline bundles (`grafr export html --single-file --redact-source --offline`, Mermaid, SVG, Architecture Dossiers).

## Visual Graph Studio

Below is **Grafr visualizing its own dogfooded repository** (`grafr serve`) — exploring curated business capabilities, `Verified` status badges, and the plain-English inspector directly from `.grafr/`:

![Grafr Visual Graph Studio — Explorer Mode visualizing Grafr itself](docs/assets/studio-explorer.png)

<details>
<summary>View Architect Mode (Role / Layer lens, resolved edges & engineering drawers)</summary>
<br>

![Grafr Visual Graph Studio — Architect Mode Role / Layer view visualizing Grafr itself](docs/assets/studio-architect.png)

</details>

See the [Visual Graph Studio guide](https://grafr.giripriyadarshan.com/latest/guides/studio.html) for lenses, flow tracing, change-request briefs, and live WebSocket updates.

## Installation

Grafr ships as a **single native Rust binary** — no database server, no Docker, and no external language toolchains.

```sh
# macOS / Linux (Homebrew)
brew install giripriyadarshan/tap/grafr

# Cargo (prebuilt binary via cargo-binstall)
cargo binstall grafr-cli

# Cargo (build from source via crates.io)
cargo install grafr-cli

# macOS / Linux (Shell installer)
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.sh | sh

# Windows (PowerShell installer)
powershell -ExecutionPolicy ByPass -c "irm https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.ps1 | iex"

# Windows (Scoop)
scoop bucket add giripriyadarshan https://github.com/giripriyadarshan/scoop-bucket
scoop install grafr
```

Signed Linux packages (`.deb` APT, `.rpm` DNF/Zypper, Arch Pacman), SLSA provenance checks (`gh attestation verify`), and pinned-version installs are documented in the [Installation guide](https://grafr.giripriyadarshan.com/latest/getting-started/installation.html).

## Quickstart

```sh
# 1. Scaffold .grafr/, wire the semantic Git merge driver, and index your repo
grafr init

# 2. Enforce a standing architectural boundary (or author an ephemeral Change Plan)
grafr shapes add-template forbid-dependency --from src/billing --to-external cargo:sqlx
git add .grafr .gitattributes && git commit -m "Initialize Grafr & billing boundary"

# 3. Run the three-stage verification gate (Governance -> Semantic -> Behavioral)
grafr verify --ci

# 4. Explore the codebase visually in your browser
grafr serve
```

For a full walkthrough covering SPARQL queries, Change Plans, and catching a real violation, see the [Quickstart guide](https://grafr.giripriyadarshan.com/latest/getting-started/quickstart.html).

## Connect Your Coding Agent

Grafr exposes an MCP server over `stdio` (`grafr mcp`, which auto-starts the per-worktree daemon) and authenticated Streamable HTTP (`http://127.0.0.1:<port>/mcp`).

**Codex CLI** (`~/.codex/config.toml`):

```toml
[mcp_servers.grafr]
command = "grafr"
args = ["mcp"]
```

**Gemini CLI** (`.gemini/settings.json`) / **Cursor** (`.cursor/mcp.json`):

```json
{ "mcpServers": { "grafr": { "command": "grafr", "args": ["mcp"] } } }
```

Any other MCP client works by registering a `stdio` server with command `grafr` and argument `mcp`.

```mermaid
flowchart LR
    Draft["Agent stages Plan Draft<br/>propose_change_plan + simulate"] --> Approve["Human approves<br/>grafr plan approve"]
    Approve --> Read["Agent calls<br/>get_reconciliation_plan<br/>& get_semantic_context"]
    Read --> Edit["Agent edits within ScopeFence<br/>& bind_change_operation"]
    Edit --> Gate{"verify_changes<br/>3-Stage Gate"}
    Gate -- "Diagnostics" --> Edit
    Gate -- "Pass & Receipt" --> Done["Human reviews diff &<br/>grafr plan complete"]
```

See [Connecting Coding Agents](https://grafr.giripriyadarshan.com/latest/guides/agents.html) and the [MCP Tools & Resources reference](https://grafr.giripriyadarshan.com/latest/reference/mcp.html) for all 13 tools, 4 resources, and `AGENTS.md` prompt instructions.

## How It Works

Each Git worktree gets its own auto-spawned loopback daemon that owns the disposable Oxigraph/RocksDB cache and atomically writes canonical RDF files back to `.grafr/`:

```mermaid
flowchart LR
    CLI["CLI & stdio MCP<br/>(grafr query / verify / mcp)"] -->|".grafr/daemon.sock"| Daemon
    HTTP["HTTP MCP Clients<br/>(Bearer token)"] -->|"/mcp"| Daemon
    Browser["Browser<br/>Visual Graph Studio"] -->|"/ & /api/v1 (REST + WS)"| Daemon

    subgraph Daemon["Per-Worktree Grafr Daemon (127.0.0.1)"]
        Core["Live File Watcher · Tree-Sitter Indexer<br/>SHACL Engine · Verification Gates"]
        Cache[("Oxigraph / RocksDB<br/>.grafr/db/ (cache)")]
        Core <--> Cache
    end

    Daemon -->|"atomic write-through"| Files[".grafr/*.ttl & .grafr/semantic/*.trig<br/>(Git-tracked · semantic 3-way merge)"]
```

| Named Graph | Purpose | Owner | Stored In |
| :--- | :--- | :--- | :--- |
| `ontology` | Closed metamodel of entity kinds, roles, and relations | Humans *(Governance)* | `.grafr/ontology.ttl` |
| `vocabulary` | Open SKOS **Domain Concepts** | Proposed (`inferred`) / Human (`curated`) | `.grafr/vocabulary.ttl` |
| `actual` | Code Entities, relations, roles, and Contract Links | Indexer (automatic) | `.grafr/db/` *(gitignored)* |
| `semantic` | **Semantic Bindings** with Interface Fingerprints | Enrichment, agents, curation | `.grafr/semantic/*.trig` |
| `desired` | Ephemeral active **Change Plan** | Humans *(Governance)* | `.grafr/desired.trig` |

### Security, Formal Verification & Dogfooding

- **Formally verified policy kernel:** Pure HTTP/auth guards, SPARQL write isolation, path containment, governance integrity, curation protection, and 3-way RDF merge algebra live in the `#![forbid(unsafe_code)]`, zero-FFI [`crates/grafr-kernel`](crates/grafr-kernel/src/lib.rs) crate — verified by **40 Kani bounded model checking proofs** (blocking in CI) and **Stateright** explicit-state protocol models ([ADR-0008](docs/adr/0008-verified-zero-ffi-policy-kernel.md)).
- **Defense in depth:** Loopback-only daemon with anti-DNS-rebinding checks and `0600` session tokens; external Behavioral Gate trust ledger (`grafr trust --yes`); OS-native keyring (`grafr secret`); and optional enrichment via local `ollama`, BYOK HTTP providers, or CLI-isolated local agents. See [SECURITY.md](SECURITY.md).
- **Grafr dogfoods itself:** Inspect [`.grafr/`](.grafr/) in this repository — **24 curated SKOS Domain Concepts** across 7 top-level capabilities, **2,939 curated Semantic Bindings** across Rust/TypeScript/Python, and **54 SHACL `NodeShape` invariants** (including [`kernel-purity.shacl.ttl`](.grafr/shapes/kernel-purity.shacl.ttl)), gated on every PR via `grafr verify --ci` in [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

## Documentation

| Topic | Link |
| :--- | :--- |
| Full User Guide (mdBook) | [grafr.giripriyadarshan.com](https://grafr.giripriyadarshan.com/) |
| Architecture & Data Model | [Architecture](https://grafr.giripriyadarshan.com/latest/concepts/architecture.html) · [Data Model](https://grafr.giripriyadarshan.com/latest/concepts/data-model.html) · [Verification Gates](https://grafr.giripriyadarshan.com/latest/concepts/verification.html) |
| Reference | [CLI](https://grafr.giripriyadarshan.com/latest/reference/cli.html) · [MCP Tools & Resources](https://grafr.giripriyadarshan.com/latest/reference/mcp.html) · [REST & WebSocket API](https://grafr.giripriyadarshan.com/latest/reference/rest-api.html) |
| Guides | [Invariants (SHACL)](https://grafr.giripriyadarshan.com/latest/guides/invariants.html) · [Enrichment & Curation](https://grafr.giripriyadarshan.com/latest/guides/enrichment.html) · [Git Merging](https://grafr.giripriyadarshan.com/latest/guides/git.html) · [CI](https://grafr.giripriyadarshan.com/latest/guides/ci.html) |
| Design & Project | [GLOSSARY.md](GLOSSARY.md) · [ADRs](docs/adr/) · [BLUEPRINT.md](BLUEPRINT.md) · [Releasing](docs/releasing.md) |

## License

Licensed under the **MIT + NO CLAUDE License (`MITNC-1.0`)**. See [LICENSE](LICENSE) for full terms and restrictions.

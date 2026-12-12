# Grafr

Local-first W3C semantic codebase graph, architectural control plane, and verification oracle for polyglot repositories and external coding agents.

Grafr ships as a single native Rust binary combining:
- Statically bundled two-pass `tree-sitter` extraction (`Rust`, `TypeScript`/`TSX`/`JavaScript`, `Python`, package manifests, and `SQL`) with explicit **Resolved** vs. **Heuristic** edge confidence.
- Five epistemic W3C RDF 1.1 Named Graphs (`ontology`, `vocabulary`, `actual`, `semantic`, `desired`) backed by write-through, zero-blank-identifier Turtle/TriG files and a semantic 3-way Git merge driver (`grafr merge-driver`).
- An auto-spawned per-worktree background daemon isolating local Oxigraph/RocksDB caches, live file/branch synchronization, authenticated loopback HTTP/WebSocket APIs, and `stdio` + `/mcp` Streamable HTTP MCP endpoints.
- A three-stage verification gate (**Governance Artifact** integrity, SHACL + **Change Plan** **Semantic Gate**, and trusted **Behavioral Gate**) alongside an embedded C4 hierarchical visual studio.

## Installation (`v0.1.0`)

```sh
# macOS / Linux (Homebrew)
brew install grafr-dev/tap/grafr

# macOS / Linux (Shell installer)
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/grafr-dev/grafr/releases/latest/download/grafr-installer.sh | sh

# Windows (PowerShell installer)
powershell -ExecutionPolicy ByPass -c "irm https://github.com/grafr-dev/grafr/releases/latest/download/grafr-installer.ps1 | iex"
```

## Quickstart

```sh
grafr init
grafr serve
grafr verify --ci
grafr mcp
```

## Documentation

- User guide & reference (mdBook): <https://grafr-dev.github.io/grafr/> — source in [docs/book/](./docs/book/); build locally with `mdbook serve docs/book --open`
- Domain vocabulary: [GLOSSARY.md](./GLOSSARY.md)
- Engineering blueprint: [BLUEPRINT.md](./BLUEPRINT.md)
- Architectural Decision Records: [docs/adr/](./docs/adr/)

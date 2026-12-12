# Introduction

**Grafr** is a local-first W3C semantic codebase graph, architectural control plane, and
verification oracle for polyglot repositories and external coding agents.

It ships as a **single native Rust binary** — no database server, no Docker, no language
toolchains — and keeps everything it knows about your codebase in plain, Git-tracked
Turtle/TriG files next to your code.

## What Grafr does

- **Understands your code structurally.** Statically bundled two-pass `tree-sitter`
  extraction for Rust, TypeScript/TSX/JavaScript, Python, package manifests, and SQL. Every
  dependency edge is tagged **Resolved** or **Heuristic**, so rules never fire on guesses.
- **Keeps knowledge in separate graphs.** Five W3C RDF 1.1 Named Graphs — `ontology`,
  `vocabulary`, `actual`, `semantic`, `desired` — keep deterministic structure, curated domain
  language, and pending change proposals apart.
- **Tells coding agents what to build.** You write a **Change Plan** ("this entity must exist",
  "this dependency must go") and an external agent (Claude Code, Codex, Gemini CLI, Cursor, …)
  carries it out through Grafr's MCP tools.
- **Checks the result.** A three-stage verification gate checks that nobody tampered with
  **Governance Artifacts**, that the Change Plan and SHACL **Architectural Invariants** hold,
  and that your typecheck, lint, and test commands pass.
- **Shows it visually.** An embedded C4-style hierarchical studio (React Flow + `elkjs`) for
  drilling down from domain concepts to modules to symbols.

## What Grafr does *not* do

Grafr never edits your source code. Writing code is left to dedicated coding agents; Grafr is
the specification and the oracle they work against
([ADR-0001](design/adr/0001.md)). Built-in LLM calls are used only for optional
[semantic enrichment](guides/enrichment.md).

## How this book is organized

| Section | Read it when you want to… |
| :--- | :--- |
| [Getting Started](getting-started/installation.md) | install Grafr and index your first repository |
| [Concepts](concepts/architecture.md) | understand the daemon, the graphs, and the verification model |
| [Guides](guides/agents.md) | do a specific task: connect an agent, enrich, enforce rules, run in CI |
| [Reference](reference/cli.md) | look up a command, config key, MCP tool, or API endpoint |
| [Design](design/glossary.md) | learn the domain vocabulary and why key decisions were made |

> **Vocabulary matters.** Grafr uses precise terms — *Code Entity*, *Semantic Binding*,
> *Change Operation*, *Semantic Drift*. If a term is unfamiliar, check the
> [Glossary](design/glossary.md).

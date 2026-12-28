# Architecture

Grafr is a single binary that runs in one of two roles: a **per-worktree daemon** that owns all
state, or a **thin CLI proxy** that forwards commands to it. You rarely start the daemon
yourself; the first CLI command that needs it starts it in the background.

```text
                ┌───────────────────────── one Git worktree ─────────────────────────┐
                │                                                                     │
 grafr query ─┐ │   .grafr/daemon.sock  ┌──────────────── grafr daemon ──────────────┐ │
 grafr verify ├─┼──────(local IPC)─────▶│  tokio runtime                              │ │
 grafr mcp ───┘ │                       │  ├─ IPC socket (CLI + stdio MCP proxy)      │ │
                │                       │  ├─ HTTP 127.0.0.1:<port>                   │ │
 Browser ───────┼──(HTTP/WS + token)───▶│  │   ├─ /api/v1/*   REST + WebSocket        │ │
 MCP client ────┼──(Streamable HTTP)───▶│  │   ├─ /mcp        MCP Streamable HTTP     │ │
                │                       │  │   └─ /           Visual Graph Studio     │ │
                │                       │  ├─ notify file watcher → re-index          │ │
                │                       │  └─ Oxigraph (RocksDB) ── .grafr/db/        │ │
                │                       └─────────────────────┬───────────────────────┘ │
                │                                             │ write-through          │
                │                         .grafr/*.ttl, .grafr/semantic/*.trig (Git)  │
                └─────────────────────────────────────────────────────────────────────┘
```

## The per-worktree daemon

**Sole owner of the cache.** Only the daemon ever opens the Oxigraph/RocksDB cache in
`.grafr/db/`. CLI commands and long-lived `stdio` MCP sessions talk to it over IPC and never
take the RocksDB lock themselves. This means several agent windows and terminals can share one
worktree without fighting over the lock ([ADR-0005](../design/adr/0005.md)).

**Write-through Git storage.** The Git-tracked files under `.grafr/` are the source of truth.
Every change to the `ontology`, `vocabulary`, `semantic`, or `desired` graphs is written to
disk atomically. You can delete `.grafr/db/` at any time; it is rebuilt from the files and the
source tree.

**Live sync.** A debounced filesystem watcher re-indexes changed source files into
`graph:actual`, recomputes [Interface Fingerprints](data-model.md#interface-fingerprints-and-drift)
to detect Semantic Drift, and reloads the canonical files when `git switch`, `git pull`, or
`git merge` changes them.

**One daemon per worktree.** Each Git worktree gets its own daemon, cache, and port. The daemon
tries `127.0.0.1:7878` first and moves to the next free port if that one is taken. Connection
details (`pid`, `port`, `socket`, `token`) are written to `.grafr/daemon.json` with `0600`
permissions.

**Idle shutdown.** A daemon started automatically shuts down after 15 minutes with no Web UI
session, watcher activity, or IPC client. See [Configuration](../reference/configuration.md) to
change the timeout.

## The CLI proxy

Commands like `grafr query`, `grafr verify`, `grafr enrich`, and `grafr mcp`:

1. look for `.grafr/daemon.sock`;
2. if no live daemon answers, start one in the background and wait until its socket is ready;
3. authenticate with the token from `.grafr/daemon.json`;
4. forward the request (for `grafr mcp`, this is a long-lived `stdio` stream).

Use `grafr daemon` to inspect or stop the daemon for the current worktree.

## Workspace crates

| Crate | Responsibility |
| :--- | :--- |
| `grafr-cli` | The `grafr` binary and its subcommands |
| `grafr-core` | Config, IRIs, RDF store and canonical serialization, daemon, merge driver, scaffolding |
| `grafr-kernel` | `#![forbid(unsafe_code)]`, zero-FFI verified policy, security, governance, curation, and RDF merge kernel ([ADR-0008](../design/adr/0008.md)) |
| `grafr-extract` | Two-pass `tree-sitter` extraction, manifests, Contract Links, Tier-2 materialization |
| `grafr-semantic` | LLM providers, enrichment, curation, file-move relocation |
| `grafr-verify` | Governance integrity, Change Plan evaluation, SHACL gate, trust store, reports |
| `grafr-mcp` | MCP server (`stdio` proxy and `/mcp` Streamable HTTP) |
| `grafr-server` | `/api/v1` REST + WebSocket and the embedded Visual Graph Studio |
| `grafr-test-support` | Shared test fixtures and fakes for the `LlmProvider` and `SecretStore` seams |

## Technology stack

| Layer | Technology |
| :--- | :--- |
| Runtime | Rust, `tokio` |
| RDF store & SPARQL | `oxigraph` (RocksDB backend), RDF 1.1, SPARQL 1.1, Turtle/TriG |
| SHACL | `shacl-rust` (built on Oxigraph) |
| Code extraction | `tree-sitter` with a custom two-pass resolver ([ADR-0004](../design/adr/0004.md)) |
| MCP | `rmcp` |
| HTTP & embedded UI | `axum`, build-time embedded SPA assets |
| Web studio | React, TypeScript, Vite, React Flow (`@xyflow/react`), `elkjs` |
| Formal verification | `Kani` bounded model checking (`grafr-kernel`), `Stateright` explicit-state protocol models, `Proptest` property suites |
| Packaging | `dist` (cargo-dist) |

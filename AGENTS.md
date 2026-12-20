# Grafr — Agent Instructions

## Agent skills

### Issue tracker

Local markdown files under `.spec/` (`spec.md` and `issues/<NN>-<slug>.md`). See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context (`GLOSSARY.md` + `docs/adr/` at the repo root). See `docs/agents/domain.md`.

## Testing & Architecture Seams

- **Primary Seam — Daemon & CLI Control-Plane Seam:** Test through public CLI commands (`grafr init`, `grafr query`, `grafr enrich`, `grafr curate`, `grafr verify`, `grafr trust`, `grafr secret`, `grafr plan`, `grafr merge-driver`, `grafr serve`, `grafr mcp`), MCP tools/resources, and localhost `/api/v1` REST + WebSocket endpoints against real temporary Git repositories/worktrees on disk.
- **Allowed Fakes Only at External-World Boundaries:** Fake/stub **only** the `LlmProvider` seam (deterministic offline structured Domain Concept / Semantic Binding responses & token counts) and `SecretStore` seam (in-memory keyring replacement in headless tests). Always use real `tree-sitter`, real Oxigraph persistence & Turtle/TriG serialization, real SHACL validation, and real subprocess execution.
- **Secondary Seam — Visual Graph Studio UI Seam:** Test the React Flow + `elkjs` C4 hierarchical studio via DOM/browser behavior against the `/api/v1` + WebSocket contract.

## Code Quality & Linting

- Run `cargo fmt --all` and ensure `cargo fmt --all -- --check` passes cleanly before committing.
- Run `cargo clippy --workspace --all-targets -- -D warnings` and resolve warnings idiomatically (prefer fixing root causes over `#[allow(...)]`) before committing.
- Run `cargo audit` (configured via `.cargo/audit.toml`, enforced on pushes/PRs and daily in `.github/workflows/security-audit.yml`) to catch vulnerabilities, unsoundness, yanked crates, and unmaintained dependencies.
- Run `cargo kani -p grafr-kernel` (enforced on pushes/PRs in `.github/workflows/formal-verify.yml`) to verify the `#![forbid(unsafe_code)]`, zero-FFI policy kernel (`crates/grafr-kernel`); Stateright explicit-state protocol models and Proptest property suites run via `cargo test --workspace`.
- Both formatting and clippy checks are enforced in `.github/workflows/ci.yml` alongside `cargo test --workspace`, `npm --prefix web run build`, and `npm --prefix web test`.

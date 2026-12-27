# Security Policy

## Supported Versions

Every released minor version receives security and CVE fixes for up to **2 years** from its
initial release date. Only the latest minor line receives new features and general bugfixes;
previous minor lines enter **Security / CVE fixes only** mode (feature EOL) for the remainder
of their 2-year window, after which they reach full end-of-life (EOL). Older documentation
versions remain hosted with an EOL banner.

| Version | Supported |
| :--- | :--- |
| `0.2.x` / `release/0.2` | Active (features, bugfixes & security updates) |
| `0.1.x` / `release/0.1` | Security / CVE fixes only (feature EOL; supported up to 2 years from `v0.1.0`, through Dec 2028) |
| `main` | Active (unreleased development) |
| `< 0.1` | No |

## Reporting a Vulnerability

Please report security vulnerabilities through GitHub Private Vulnerability Reporting:

- **Report privately:** <https://github.com/giripriyadarshan/grafr/security/advisories/new>

Do **not** open public GitHub issues for suspected security vulnerabilities.

Please include:

- Affected component or version (`commit` SHA or release tag)
- Minimal reproduction steps or proof of concept
- Potential security impact and any suggested remediation

## Security Model & Controls

- **Loopback-only daemon:** Grafr's per-worktree daemon binds strictly to `127.0.0.1:<port>`, stores its session token in a `0600` `.grafr/daemon.json` file, and enforces exact loopback `Host`/`Origin` anti-DNS-rebinding checks (`grafr-kernel::http_guard`) plus constant-time token comparison (`subtle::ConstantTimeEq`). Browser sessions use a host-only `HttpOnly; SameSite=Strict; Path=/` cookie (`grafr_session`); `Secure` is intentionally omitted because the daemon serves plain loopback HTTP and omitting it preserves compatibility with Safari/WebKit and strict RFC 6265 cookie jars on `http://127.0.0.1`.
- **Formally verified policy kernel:** Pure security, SPARQL guard, path-containment, IRI normalization, governance, curation, and RDF merge decisions live in the `#![forbid(unsafe_code)]`, zero-FFI `crates/grafr-kernel` crate, verified by Kani bounded model checking (`cargo kani -p grafr-kernel`) and Stateright explicit-state protocol models.
- **External trust ledger:** Behavioral Gate shell commands never execute unless explicitly approved via `grafr trust --yes`, recorded outside the repository tree under an exact configuration digest with component-wise path containment checks.
- **Governance Artifact tamper protection:** Verification fails closed if `.grafr/ontology.ttl`, `.grafr/config.toml`, `.grafr/shapes/**`, or protected `.grafr/desired.trig` requirements change relative to the baseline (permitting only valid `gr:realizedBy` bindings on baseline `gr:RequireEntity` operations).
- **SPARQL Update isolation:** All SPARQL 1.1 updates are parsed through `spargebra` AST validation (`validate_sparql_update_static`) and reject mutations targeting `urn:grafr:graph:actual`, `urn:grafr:graph:ontology`, unknown/default/wildcard graphs, or anonymous blank nodes.
- **Credential hygiene:** BYOK LLM provider keys resolve from environment variables or OS-native keyrings (`secret-service`, macOS Keychain, Windows Credential Manager) and are never read from `.grafr/config.toml`.
- **CLI-only agent enrichment boundary:** Local CLI-agent enrichment providers (`claude-cli`, `codex-cli`, `agy`, `opencode-cli`, and CLI-only `--command` / `custom-cli`) are governed by `grafr-kernel::enrichment_guard` (Kani-verified). `POST /api/v1/semantic/enrich` allows `dry_run: true` token estimates only for built-in CLI agents and returns `403 Forbidden` for live CLI-agent runs and any `custom-cli` request. `.grafr/config.toml` permits only fixed built-in provider names and rejects `custom-cli` and command/executable fields. Subprocesses run directly without a shell, require interactive confirmation or `--yes` on the CLI, never receive Grafr OS-keyring API keys, and built-in agents run in an isolated empty temporary directory with tool-disabled/read-only/plan/sandbox flags.
- **Continuous verification:** Every push and pull request runs `cargo audit`, `npm audit`, Kani formal verification with SARIF upload to GitHub Code Scanning, and CodeQL analysis.

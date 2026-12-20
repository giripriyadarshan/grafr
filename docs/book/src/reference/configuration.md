# Configuration

## `.grafr/config.toml`

Created by `grafr init` with these defaults. It is a **Governance Artifact**: agents must not
edit it, and changes to `[verification]` revoke [trust](../concepts/verification.md#trust).

```toml
[project]
languages = ["rust", "typescript", "javascript", "python", "sql"]
exclude   = ["target", "node_modules", ".venv", ".git"]

[daemon]
preferred_port    = 7878
idle_timeout_secs = 900        # 15 minutes

[enrichment]
provider = "ollama"
model    = "qwen2.5-coder:7b"
endpoint = "http://127.0.0.1:11434"

[verification]
typecheck = []
lint      = []
test      = []
```

### `[project]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `languages` | string[] | `rust`, `typescript`, `javascript`, `python`, `sql` | Languages to extract |
| `exclude` | string[] | `target`, `node_modules`, `.venv`, `.git` | Paths never indexed |

### `[daemon]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `preferred_port` | integer | `7878` | First port tried; the daemon falls back to the next free port |
| `idle_timeout_secs` | integer | `900` | Idle shutdown delay for auto-started daemons |
| `idle_timeout_ms` | integer | — | Millisecond override, mainly for tests |

### `[enrichment]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `provider` | string | `ollama` | `ollama`, `openai`, `anthropic`, `gemini`, `claude-cli`, `codex-cli`, `agy` (alias `agy-cli`), or `opencode-cli` (`custom-cli` is forbidden in `config.toml`) |
| `model` | string? | `qwen2.5-coder:7b` (default scaffold) | Provider-specific model name (optional; omitted lets CLI agents use their configured default) |
| `endpoint` | string? | `http://127.0.0.1:11434` | Custom API base URL (HTTP providers only) |

> **No secrets or custom commands in config.** Grafr refuses to load a `config.toml` that contains
> credential-like keys (for example `api_key`), `provider = "custom-cli"`, or executable/command
> fields (`command`, `cli_command`, `bin`, `binary`, `executable`, `exe`, `args`, `shell`,
> `script`). Provide API keys via environment variables or the OS keyring, and pass custom CLI
> commands only via `grafr enrich --command` on the CLI.

### `[verification]`

Shell commands for the [Behavioral Gate](../concepts/verification.md#stage-3--behavioral-gate),
run in order (`typecheck`, then `lint`, then `test`) from the worktree root.

| Key | Type | Default |
| :--- | :--- | :--- |
| `typecheck` | string[] | `[]` |
| `lint` | string[] | `[]` |
| `test` | string[] | `[]` |

## Environment variables

| Variable | Purpose |
| :--- | :--- |
| `OPENAI_API_KEY` | API key for the `openai` provider |
| `ANTHROPIC_API_KEY` | API key for the `anthropic` provider |
| `GEMINI_API_KEY` | API key for the `gemini` provider |
| `GRAFR_LLM_ENDPOINT` | Override the enrichment endpoint (HTTP providers) |
| `GRAFR_CLAUDE_CLI_BIN` | Override executable path for `claude-cli` (default `claude`) |
| `GRAFR_CODEX_CLI_BIN` | Override executable path for `codex-cli` (default `codex`) |
| `GRAFR_AGY_BIN` | Override executable path for `agy` (default `agy`) |
| `GRAFR_OPENCODE_CLI_BIN` | Override executable path for `opencode-cli` (default `opencode`) |
| `GRAFR_CLI_ENRICH_TIMEOUT_SECS` | Timeout for CLI-agent subprocess enrichment in seconds (default `180`) |
| `GRAFR_PREFERRED_PORT` | Override `[daemon].preferred_port` |
| `GRAFR_DAEMON_IDLE_TIMEOUT_SECS` | Override the idle shutdown delay (seconds) |
| `GRAFR_DAEMON_IDLE_TIMEOUT_MS` | Override the idle shutdown delay (milliseconds; takes precedence) |
| `GRAFR_TRUST_STORE_PATH` | Location of the trust ledger (must be outside the repository) |

If an API key environment variable is not set, Grafr looks it up in the OS-native keyring (manage
stored keys with `grafr secret set <provider>`, `grafr secret status`, and `grafr secret delete
<provider>`). Ollama needs no key, so enrichment can run fully offline.

## Files outside the repository

| Path | Contents |
| :--- | :--- |
| `$XDG_DATA_HOME/grafr/trust.json` (when `XDG_DATA_HOME` is set), or platform default: `~/.local/share/grafr/trust.json` (Linux), `~/Library/Application Support/grafr/trust.json` (macOS), `%LOCALAPPDATA%\grafr\trust.json` / `%APPDATA%\grafr\trust.json` (Windows) | Behavioral Gate trust ledger |

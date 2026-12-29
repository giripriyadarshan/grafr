# Semantic Enrichment & Curation

Structure alone does not tell you *what a piece of code is for*. Enrichment maps Code Entities
onto **Domain Concepts** (a SKOS vocabulary such as "Refunds" or "Checkout") through
**Semantic Bindings**, so humans and agents can navigate by business meaning.

Enrichment is optional, on demand, and never changes your code or the ontology.

## How enrichment works

1. You pick a scope: the whole repository, a module, or only drifted entities.
2. Grafr sends the entities' signatures plus your existing vocabulary labels to the LLM, so the
   model **reuses established concepts** before inventing new ones.
3. The response is validated against a strict schema.
4. Results are written as `inferred` concepts (`vocabulary.ttl`) and bindings
   (`semantic/<module>.trig`), each with the entity's current
   [Interface Fingerprint](../concepts/data-model.md#interface-fingerprints-and-drift).

Entities with an existing **curated** binding are never overwritten
([ADR-0006](../design/adr/0006.md)).

## Choose a provider

| Provider | `provider` | Credentials / Auth | Surface |
| :--- | :--- | :--- | :--- |
| Ollama (local, default) | `ollama` | none; enrichment can run fully offline | CLI & Web UI |
| OpenAI | `openai` | `OPENAI_API_KEY` | CLI & Web UI |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` | CLI & Web UI |
| Gemini | `gemini` | `GEMINI_API_KEY` | CLI & Web UI |
| Claude Code CLI | `claude-cli` | local `claude` login | **CLI only** (dry-run allowed in Web UI) |
| Codex CLI | `codex-cli` | local `codex` login | **CLI only** (dry-run allowed in Web UI) |
| Antigravity CLI | `agy` (alias `agy-cli`) | local `agy` login | **CLI only** (dry-run allowed in Web UI) |
| OpenCode CLI | `opencode-cli` | local `opencode` login | **CLI only** (dry-run allowed in Web UI) |
| Custom CLI | `custom-cli` via `--command` | command's own auth | **CLI only** (never in `config.toml` or Web UI) |

Set defaults under `[enrichment]` in [`config.toml`](../reference/configuration.md#enrichment)
(fixed built-in provider names only; `custom-cli` and command/binary keys are rejected), or
override per run with `--provider`, `--model`, and `--endpoint` (or `--command` on the CLI).
API keys come from the environment or the OS keyring; they are **never** written to the
repository, and Grafr refuses to load a config that contains one.

To store or inspect API keys in the OS keyring:

```sh
grafr secret set anthropic        # reads the key from an interactive prompt or stdin
grafr secret status               # check which providers have credentials (env / keyring)
grafr secret delete anthropic     # remove the stored key from the OS keyring
```

Built-in CLI agents (`claude-cli`, `codex-cli`, `agy`, `opencode-cli`) use their own CLI
authentication and are never sent Grafr OS-keyring API keys. For security reasons, live CLI-agent
execution is restricted strictly to the `grafr enrich` terminal command; `POST /api/v1/semantic/enrich`
permits `dry_run: true` token estimates for built-in CLI agents and returns `403 Forbidden` for
live runs and any `custom-cli` request. Built-in CLI agents run in an isolated empty temporary
directory with non-interactive, tool-disabled/read-only/plan/sandbox flags and never through a
shell.

## Estimate first

Always dry-run before spending tokens:

```sh
grafr enrich --dry-run
```

```text
Dry-run enrichment estimate (ollama / qwen2.5-coder:7b): 8 entities, 0 existing concepts, 1144 input + 504 output = 1648 tokens, estimated cost $0.000000 USD
```

```sh
grafr enrich --dry-run --provider anthropic --module src/billing
```

```text
Dry-run enrichment estimate (anthropic / claude-sonnet-4-5): 2 entities, 0 existing concepts, 560 input + 174 output = 734 tokens, estimated cost $0.004290 USD
```

Nothing is sent to the provider during a dry run.

## Run it

```sh
grafr enrich --module src/billing        # one module (alias: --scope)
grafr enrich --drifted-only              # only entities whose public interface changed
grafr enrich --unmapped-only             # only entities without an existing Semantic Binding
grafr enrich --include-tests             # include test, fixture, mock, benchmark, and example files
grafr enrich --two-pass --batch-size 40  # lock a global capability tree before classifying batches
grafr enrich --provider anthropic --yes  # skip interactive cost confirmation prompt
grafr enrich --provider agy --yes        # run via local Antigravity CLI (CLI-only)
grafr enrich --command "python3 ./scripts/enrich.py" --yes  # custom direct-argv CLI (no shell)
grafr enrich --json                      # machine-readable report
```

By default, test suites, fixtures, mocks, benchmarks, and example files are excluded from
enrichment (pass `--include-tests` to include them). Large repositories are processed in batches
of up to **60 Code Entities** (`--batch-size <N>` to override), and `--unmapped-only` lets you
resume or finish remaining unbound entities incrementally. Passing `--two-pass` forces two-pass
mode, where Pass 1 induces a locked global capability tree before Pass 2 classifies each batch
against it.

When using a paid external BYOK provider or any local CLI agent, Grafr prints the target and
token/cost estimate and asks for confirmation before executing. In non-interactive shells, it
refuses unless `--yes` (`-y`) is passed.

### Custom CLI contract (`--command`)

`--command` is parsed into an argv array directly without invoking a shell (`/bin/sh -c` or
`cmd /C`). It runs with the worktree root as `cwd`, receives the full prompt on `stdin`, and
receives these environment variables:

- `GRAFR_ENRICHMENT_REQUEST_FILE` — path to temporary JSON `EnrichmentRequest` file
- `GRAFR_ENRICHMENT_SCHEMA_FILE` — path to temporary JSON Schema file
- `GRAFR_ENRICHMENT_SYSTEM_PROMPT` — system instructions text
- `GRAFR_ENRICHMENT_MODEL` — optional model override (set when `--model` is supplied)

The command must write valid JSON matching `{ proposed_concepts, proposed_bindings, usage? }` to
`stdout` (optional markdown code fences are stripped).

## Curating

Everything enrichment (or an agent) produces is `inferred`. A human decides what becomes the
project's vocabulary:

```sh
# Accept specific concepts or bindings (slugs, binding IRIs, or entity IRIs)
grafr curate promote refunds checkout

# Accept everything inferred, and re-verify drifted bindings
grafr curate promote --all

# Delete noisy suggestions; curated records are protected
grafr curate reject payment-misc
grafr curate reject --all-inferred
grafr curate reject --force some-curated-concept      # explicitly delete curated data

# Fold a duplicate concept into the canonical one, keeping its labels as SKOS synonyms
grafr curate merge refund refunds
```

The same actions are available in the studio's curation drawer and through
`POST /api/v1/semantic/curate`.

## Drift

When an entity's public interface changes, its binding is marked `drifted`. Internal body edits
do not cause drift. By default, `--drifted-only` refreshes drifted `inferred` bindings and skips
protected `curated` bindings before invoking the LLM (reporting `skipped_curated_entities`):

```sh
grafr enrich --drifted-only                    # refresh drifted inferred bindings only
grafr enrich --drifted-only --refresh-curated  # opt in to replacing drifted curated bindings with fresh inferred proposals
grafr curate promote --all                     # re-verify curated bindings as-is (or promote refreshed proposals)
```

If the entity merely moved to another file, there is nothing to do: Grafr relocates the binding
automatically.

## Committing

`vocabulary.ttl` and `semantic/*.trig` are committed. Teammates get the whole domain model on
`git pull`, with no LLM calls and no keys. Concurrent enrichment on different branches merges
cleanly with the [semantic merge driver](git.md).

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

| Provider | `provider` | Credentials |
| :--- | :--- | :--- |
| Ollama (local, default) | `ollama` | none; enrichment can run fully offline |
| OpenAI | `openai` | `OPENAI_API_KEY` |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` |
| Gemini | `gemini` | `GEMINI_API_KEY` |

Set defaults under `[enrichment]` in [`config.toml`](../reference/configuration.md#enrichment),
or override per run with `--provider`, `--model`, and `--endpoint`. Keys come from the
environment or the OS keyring; they are **never** written to the repository, and Grafr refuses
to load a config that contains one.

To store or inspect API keys in the OS keyring:

```sh
grafr secret set anthropic        # reads the key from an interactive prompt or stdin
grafr secret status               # check which providers have credentials (env / keyring)
grafr secret delete anthropic     # remove the stored key from the OS keyring
```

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
grafr enrich --provider anthropic --yes  # skip interactive cost confirmation prompt
grafr enrich --json                      # machine-readable report
```

When using a paid external BYOK provider, Grafr prints the token/cost estimate and asks for
confirmation before making API calls. In non-interactive shells, it refuses unless `--yes`
(`-y`) is passed.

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
do not cause drift. To refresh:

```sh
grafr enrich --drifted-only      # propose updated bindings
grafr curate promote --all       # or re-verify as-is if the binding is still right
```

If the entity merely moved to another file, there is nothing to do: Grafr relocates the binding
automatically.

## Committing

`vocabulary.ttl` and `semantic/*.trig` are committed. Teammates get the whole domain model on
`git pull`, with no LLM calls and no keys. Concurrent enrichment on different branches merges
cleanly with the [semantic merge driver](git.md).

# CLI Reference

The `grafr` binary is both the command-line client and the daemon. Unless noted, commands operate
on the repository (or Git worktree) containing the current directory, and start the per-worktree
daemon if it is not already running.

```text
grafr <COMMAND>
```

**Global options:** `-h, --help`, `-V, --version`.

Most commands also accept these two options, which are omitted from the tables below:

| Option | Meaning |
| :--- | :--- |
| `--path <PATH>` | Repository/worktree directory to operate on (default: current directory) |
| `--json` | Emit machine-readable JSON |

| Command | Purpose |
| :--- | :--- |
| [`init`](#grafr-init) | Scaffold `.grafr/`, register the merge driver, start the daemon, index |
| [`index`](#grafr-index) | Run extraction and Tier-2 materialization into `graph:actual` |
| [`query`](#grafr-query) | Read-only SPARQL across the five graphs |
| [`sparql update`](#grafr-sparql-update) | Confirmed write-through SPARQL Update |
| [`daemon`](#grafr-daemon) | Inspect or stop the worktree daemon |
| [`merge-driver`](#grafr-merge-driver) | Git 3-way semantic merge driver |
| [`verify`](#grafr-verify) | Run the three verification gates |
| [`trust`](#grafr-trust) | Manage Behavioral Gate trust |
| [`secret`](#grafr-secret) | Manage BYOK LLM credentials in the OS keyring |
| [`shapes`](#grafr-shapes) | List or install SHACL invariants |
| [`enrich`](#grafr-enrich) | Estimate or run LLM enrichment |
| [`curate`](#grafr-curate) | Promote, reject, or merge concepts and bindings |
| [`plan`](#grafr-plan) | Author, simulate, approve, and complete Change Plans |
| [`serve`](#grafr-serve) | Launch the Visual Graph Studio and API server |
| [`export`](#grafr-export) | Export offline Manager Portals, C4 diagrams, and Architecture Dossiers |
| [`mcp`](#grafr-mcp) | MCP `stdio` proxy for coding agents |

---

## `grafr init`

Initialize Grafr in a Git repository: creates `.grafr/` (idempotently), writes
`.gitattributes` rules, registers the `grafr-rdf` merge driver in the local `.git/config`, starts
the worktree daemon, and indexes the code. Existing files are never overwritten. Fails outside a
Git repository.

```sh
grafr init [--path <PATH>] [--json]
```

## `grafr index`

Run two-pass extraction and Tier-2 materialization into `graph:actual`. The daemon already does
this on file changes; use this to force a refresh.

```sh
grafr index [--path <PATH>] [--json]
```

## `grafr query`

Execute a read-only SPARQL 1.1 query (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`) across all five
Named Graphs.

```sh
grafr query [--format <table|json|turtle>] [--json] [--path <PATH>] <QUERY>
```

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--format <FORMAT>` | `table` | `table`, `json`, or `turtle` |
| `--json` | | Shorthand for `--format json` |

## `grafr sparql update`

Execute a SPARQL 1.1 Update. Only `vocabulary`, `semantic`, and `desired` accept writes; an update
touching `actual` or `ontology` is rejected. Successful updates write through to `.grafr/` files.

```sh
grafr sparql update --confirm [--path <PATH>] <UPDATE>
```

| Option | Meaning |
| :--- | :--- |
| `--confirm` | Required confirmation before mutating canonical files |

## `grafr daemon`

```sh
grafr daemon status [--json] [--path <PATH>]
grafr daemon stop   [--path <PATH>]
```

`status` prints `running (pid=…, port=…, socket=…)` or `stopped`. `stop` shuts the daemon down
gracefully; the next command that needs it will start a new one.

## `grafr merge-driver`

The Git merge driver. Git invokes it; you normally never run it yourself. See
[Team Workflows & Git Merging](../guides/git.md#the-semantic-merge-driver).

```sh
grafr merge-driver <BASE> <OURS> <THEIRS> [PATH_HINT]
```

| Argument | Git placeholder | Meaning |
| :--- | :--- | :--- |
| `BASE` | `%O` | Common ancestor |
| `OURS` | `%A` | Current branch; **overwritten in place** with the merge result |
| `THEIRS` | `%B` | Other branch |
| `PATH_HINT` | `%P` | Repo-relative path, e.g. `.grafr/vocabulary.ttl` |

Exits `0` on a clean merge and `1` on a semantic conflict.

## `grafr verify`

Run [Governance, Semantic, and Behavioral gates](../concepts/verification.md). Exits non-zero if any
fails.

```sh
grafr verify [--ci] [--mode <fast|affected|full>] [--require-bindings]
             [--baseline <REV_OR_DIGEST>] [--print-baseline-hash]
             [--allow-governance-edits] [--include-heuristic] [--actual-ttl <FILE>]
             [--pr-report <PATH>] [--receipt <PATH>] [--json] [--path <PATH>]
```

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--ci` | | Headless mode: non-interactive, and shuts down any daemon it started (incompatible with `--mode fast` and `--allow-governance-edits`) |
| `--mode <MODE>` | `full` | Verification mode: `fast` (Stages 1–2 only), `affected` (runs `[verification.scoped]` commands for changed files), or `full` (all `[verification]` commands) |
| `--require-bindings` | | Enforce Zero Undocumented Additions (every newly added public entity must have a documented `SemanticBinding`) |
| `--baseline <BASELINE>` | `HEAD` | Git revision or pinned `blake3:<64-hex>` digest Governance Artifacts are compared against |
| `--print-baseline-hash` | | Compute and print the deterministic `blake3:<64-hex>` Governance Artifact baseline digest and exit |
| `--allow-governance-edits` | | Permit uncommitted edits to Governance Artifacts (incompatible with `--ci`) |
| `--include-heuristic` | | Include heuristic relations in SHACL and plan evaluation |
| `--actual-ttl <FILE>` | | Extra Turtle file merged into `graph:actual` for validation |
| `--pr-report <PATH>` | | Write an executive-readable Markdown PR Architectural Review report to `<PATH>` (or `-` for stdout) |
| `--receipt <PATH>` | | Write a deterministic JSON `VerificationReceipt` to `<PATH>` (or `-` for stdout) |

## `grafr trust`

Manage whether Behavioral Gate commands in `.grafr/config.toml` may run. See
[Trust](../concepts/verification.md#trust).

```sh
grafr trust status [--json] [--path <PATH>]
grafr trust grant  [-y|--yes] [--json] [--path <PATH>]
grafr trust revoke [--json] [--path <PATH>]
grafr trust        [-y|--yes] [--json] [--path <PATH>]     # same as `grant`
```

| Form | Behavior |
| :--- | :--- |
| `grafr trust status` | Show whether the repository is trusted and how many commands are configured |
| `grafr trust` / `grafr trust grant` | List the configured commands and ask for confirmation |
| `grafr trust --yes` | Record trust without prompting |
| `grafr trust revoke` | Remove the recorded trust |

Without `--yes`, trusting requires an interactive terminal and fails otherwise.

## `grafr secret`

Manage BYOK LLM provider API keys in the OS-native keyring and inspect credential availability.
Unlike most subcommands, `grafr secret` operates globally and does not accept `--path`.

```sh
grafr secret set    <PROVIDER> [--json]
grafr secret delete <PROVIDER> [--json]
grafr secret status [--provider <PROVIDER>] [--json]
```

| Subcommand | Behavior |
| :--- | :--- |
| `set` | Read an API key from an interactive prompt or stdin and store it in the OS keyring (`openai`, `anthropic`, `gemini`) |
| `delete` | Remove a stored API key from the OS keyring (`openai`, `anthropic`, `gemini`) |
| `status` | Report whether credentials resolve from `env`, `keyring`, or `none` (also accepts `ollama`, `claude-cli`, `codex-cli`, `agy`, `opencode-cli`) |

## `grafr shapes`

```sh
grafr shapes list [--json] [--path <PATH>]
grafr shapes add-template <TEMPLATE> [options]
```

| Template | Options |
| :--- | :--- |
| `no-circular-modules` (aliases `forbid-circular-modules`, `circular-modules`) | `--file` |
| `forbid-dependency` (aliases `forbid-layer-dependency`, `layer-boundary`) | `--from <PREFIX>` (required), `--to <PREFIX>`, `--to-external <PKG>` (aliases `--to-package`, `--external-package`), `--file` |
| `require-endpoint-concept` (aliases `require-endpoint-domain-concept`, `endpoint-curated-concept`, `public-endpoints-curated`) | `--file` |

All accept `--json` and `--path`. `--file` selects a file inside `.grafr/shapes/` (default
`architecture.shacl.ttl`). See [Architectural Invariants](../guides/invariants.md).

## `grafr enrich`

Estimate or run LLM enrichment. See [Semantic Enrichment & Curation](../guides/enrichment.md).

```sh
grafr enrich [--dry-run] [-y|--yes] [--provider <P>] [--model <M>] [--endpoint <URL>]
             [--command <CMD>] [--module <PREFIX>] [--drifted-only] [--refresh-curated]
             [--unmapped-only] [--include-tests] [--two-pass] [--batch-size <N>] [--json] [--path <PATH>]
```

| Option | Meaning |
| :--- | :--- |
| `--dry-run` | Print a token and cost estimate; call no provider or subprocess |
| `-y, --yes` | Skip interactive confirmation prompt for paid BYOK providers and local CLI agents (required in non-interactive mode) |
| `--provider <PROVIDER>` | `ollama`, `openai`, `anthropic`, `gemini`, `claude-cli`, `codex-cli`, `agy` (alias `agy-cli`), `opencode-cli`, or `custom-cli` |
| `--model <MODEL>` | Model identifier (omitted or `"default"` lets a CLI agent use its configured default) |
| `--endpoint <ENDPOINT>` | Provider base URL (HTTP providers only; rejected for CLI agents) |
| `--command <CMD>` | Direct-argv custom local CLI command without a shell (implies `--provider custom-cli`; CLI-only, rejected in `config.toml` and over HTTP) |
| `--module <MODULE>` (alias `--scope`) | Limit to a repo-relative directory prefix |
| `--drifted-only` | Only entities whose bindings are `drifted` (skips protected `curated` bindings before calling the LLM and reports `skipped_curated_entities`) |
| `--refresh-curated` | Opt in (with `--drifted-only`) to replace drifted `curated` bindings with fresh `inferred` proposals for human re-curation |
| `--unmapped-only` | Enrich only Code Entities that do not yet have any Semantic Binding |
| `--include-tests` | Include test suites, fixtures, mocks, benchmarks, and example files (excluded by default) |
| `--two-pass` | Force two-pass enrichment (Pass 1 induces a locked global capability tree before classifying entity batches) |
| `--batch-size <N>` | Maximum Code Entities per enrichment batch (defaults to `60`) |

Defaults for provider, model, and endpoint come from `[enrichment]` in
[`config.toml`](configuration.md#enrichment). Live execution of CLI-agent providers is CLI-only
and rejected over HTTP (`403 Forbidden`).

## `grafr curate`

```sh
grafr curate promote [--all] [TARGETS]...
grafr curate reject  [--all-inferred] [--force] [TARGETS]...
grafr curate merge   <SOURCE> <TARGET>
```

| Subcommand | Behavior |
| :--- | :--- |
| `promote` | Make **Inferred** (or re-verify **Drifted**) concepts and bindings **Curated**. `TARGETS` are concept slugs/IRIs, binding IRIs, or entity IRIs. `--all` promotes every inferred concept and inferred/drifted binding. |
| `reject` | Delete noisy **Inferred** records. `--all-inferred` removes all inferred bindings and unused inferred concepts. Curated records are protected unless `--force`. |
| `merge` | Fold the duplicate concept `SOURCE` into `TARGET`, keeping its labels as SKOS synonyms. |

All accept `--json` and `--path`.

## `grafr plan`

Author and inspect the [Change Plan](../concepts/change-plans.md) in `.grafr/desired.trig`. All
subcommands accept `--json` and `--path`.

### `grafr plan add require-entity`

| Option | Aliases | Meaning |
| :--- | :--- | :--- |
| `--kind <KIND>` | `--entity-kind` | `Module`, `Callable`, `TypeDefinition`, `Endpoint`, or `DataStore` |
| `--target <IRI>` | `--target-entity`, `--entity` | Explicit target or placeholder entity IRI |
| `--repo-path <PATH>` | `--file` | Repo-relative file, e.g. `src/billing/refund.rs` |
| `--qualified-name <NAME>` | `--name`, `--symbol` | e.g. `RefundService::issue_refund` |
| `--concept <CONCEPT>` | `--bound-concept` | Domain Concept slug or IRI |
| `--role <ROLE>` | `--has-role` | `HttpHandler`, `Repository`, `EventPublisher`, `EventConsumer` |
| `--intent <TEXT>` | `--prompt` | Behavioral summary attached to the operation |
| `--require-bindings` | | Enforce Zero Undocumented Additions (`gr:requireSemanticBinding true`) |
| `--iri <IRI>` | | Explicit operation IRI |

### `grafr plan add require-relation`

```sh
grafr plan add require-relation --from <FROM> --to <TO> [--kind <KIND>] [--intent <TEXT>] [--iri <IRI>]
```

`--from` (aliases `--source`, `--relation-source`): source entity/module IRI, `RequireEntity`
operation IRI, or repo path. `--to` (aliases `--target`, `--relation-target`): target entity,
module, external symbol, operation IRI, or repo path. `--kind` (alias `--relation-kind`): `calls`,
`depends_on`, or `communicates_via`.

### `grafr plan add forbid-relation`

```sh
grafr plan add forbid-relation --from <FROM> --to <TO> [--kind <KIND>] [--intent <TEXT>] [--iri <IRI>]
```

`--from` is an entity/module IRI or a repo-relative path prefix. `--to` (aliases `--target`,
`--relation-target`, `--to-external`) is an entity/module/external-symbol IRI, an external package
such as `cargo:sqlx`, or a module path prefix.

### `grafr plan add intent-spec`

```sh
grafr plan add intent-spec --prompt <TEXT> [--target <TARGET>] [--concept <CONCEPT>]
                           [--test-target <TARGET>] [--test-command <CMD>] [--iri <IRI>]
```

`--prompt` (aliases `--intent`, `--intent-prompt`) is required. `--target` (aliases `--entity`,
`--subject`, `--target-entity`, `--subject-entity`) is an entity/module IRI, `RequireEntity`
operation IRI, or repo path. `--concept` (alias `--bound-concept`) is a Domain Concept.
`--test-target` requires `gr:verifies` test coverage for the target, and `--test-command` binds an
explicitly trusted verification command.

### `grafr plan add-scope-fence` *(alias `grafr plan add scope-fence`)*

Declare allowed and/or frozen repository-relative path prefixes (`gr:ScopeFence`). Frozen
prefixes always override allowed prefixes.

```sh
grafr plan add-scope-fence [--allow <PREFIX>]... [--freeze <PREFIX>]... [--intent <TEXT>] [--iri <IRI>]
```

### `grafr plan add-require-contract` *(alias `grafr plan add require-contract`)*

Require a normalized HTTP, RPC, or SQL contract (`gr:RequireContract`).

```sh
grafr plan add-require-contract --key <CONTRACT_KEY> [--target <TARGET>] [--polarity <provider|consumer|producer>] [--intent <TEXT>] [--iri <IRI>]
```

### `grafr plan add-forbid-entity` *(alias `grafr plan add forbid-entity`)*

Assert a deprecated or removed Code Entity or Module no longer exists (`gr:ForbidEntity`).

```sh
grafr plan add-forbid-entity --target <TARGET> [--intent <TEXT>] [--iri <IRI>]
```

### `grafr plan add-freeze-interface` *(alias `grafr plan add freeze-interface`)*

Freeze an entity's `gr:interfaceFingerprint` (`gr:FreezeInterface`, auto-populated from
`graph:actual` when `--fingerprint` is omitted).

```sh
grafr plan add-freeze-interface --target <TARGET> [--fingerprint <BLAKE3>] [--intent <TEXT>] [--iri <IRI>]
```

### `grafr plan add-require-test` *(alias `grafr plan add require-test`)*

Require `gr:verifies` test coverage and/or a trusted test command (`gr:RequireTest`).

```sh
grafr plan add-require-test [--target <TARGET>] [--command <CMD>] [--linked-intent <OP_IRI>] [--intent <TEXT>] [--iri <IRI>]
```

### `grafr plan add-acceptance-criterion` *(alias `grafr plan add acceptance-criterion`)*

Add a verifiable acceptance criterion (`gr:AcceptanceCriterion`).

```sh
grafr plan add-acceptance-criterion --prompt <TEXT> [--target <TARGET>] [--command <CMD>] [--linked-intent <OP_IRI>] [--iri <IRI>]
```

### `grafr plan simulate`

Simulate the active Change Plan (or `--draft` for `.grafr/plan-draft.trig`) against SHACL
Architectural Invariants without mutating disk state.

```sh
grafr plan simulate [--draft] [--include-heuristic]
```

### `grafr plan draft`

Inspect or discard a staged Change Plan draft in `.grafr/plan-draft.trig`.

```sh
grafr plan draft show [--include-heuristic]
grafr plan draft discard
```

### `grafr plan approve`

Human-only promotion of `.grafr/plan-draft.trig` into `.grafr/desired.trig` (clears the draft).

```sh
grafr plan approve [--replace-active]
```

### `grafr plan bind`

Record `gr:realizedBy` for a `RequireEntity`.

```sh
grafr plan bind --operation <OP_IRI> --entity <ENTITY_IRI>
```

Aliases: `--op` for `--operation`; `--realized-by`, `--target` for `--entity`.

### `grafr plan remove`

```sh
grafr plan remove <OPERATION_IRI>
```

### `grafr plan status`

Evaluate the plan against `graph:actual`.

```sh
grafr plan status [--include-heuristic]
```

### `grafr plan complete`

Verify the plan is satisfied, then clear `desired.trig` to empty.

```sh
grafr plan complete [--force] [--include-heuristic]
```

`--force` clears the plan even if operations remain unsatisfied.

### `grafr plan brief`

Generate a stakeholder Markdown specification or copy-paste-ready MCP coding-agent handoff prompt
from the active Change Plan in `.grafr/desired.trig`.

```sh
grafr plan brief [--format <markdown|prompt>] [--include-heuristic] [--json] [--path <PATH>]
```

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--format <FORMAT>` | `markdown` | `markdown` (stakeholder specification) or `prompt` (coding-agent handoff prompt) |
| `--include-heuristic` | | Include heuristic relations when evaluating the Change Plan |

With `--json`, outputs `{ active, total_operations, satisfied_count, unsatisfied_count, scope_summary, affected_capabilities, affected_modules, agent_prompt, markdown_spec }`.

## `grafr serve`

Launch or attach to the daemon's HTTP server and open the
[Visual Graph Studio](../guides/studio.md).

```sh
grafr serve [--port <PORT>] [--no-open] [--foreground] [--json] [--path <PATH>]
```

| Option | Meaning |
| :--- | :--- |
| `--port <PORT>` | Preferred loopback port (falls back to the next free one) |
| `--no-open` | Do not open a browser |
| `--foreground` | Run the server in this process until interrupted |
| `--json` | Print `{ url, base_url, ws_url, mcp_url, port, pid, worktree }` |

## `grafr export`

Export zero-server offline Manager Portals, deterministic Mermaid/SVG C4 diagrams, or
plain-English Markdown Architecture Dossiers. Pass `--offline` in CI or read-only environments
to read `.grafr/` via a lock-free ephemeral store without spawning a daemon or touching `.grafr/db/`.

```sh
grafr export html    --out <PATH> [--single-file] [--redact-source] [--offline] [--path <PATH>]
grafr export mermaid --out <PATH_OR_DASH> [--level <1|2|3>] [--lens <domain|role|contract>] [--parent <IRI>] [--offline] [--path <PATH>]
grafr export svg     --out <PATH_OR_DASH> [--level <1|2|3>] [--lens <domain|role|contract>] [--parent <IRI>] [--offline] [--path <PATH>]
grafr export dossier --out <PATH_OR_DASH> [--redact-source] [--offline] [--path <PATH>]
```

| Subcommand | Meaning |
| :--- | :--- |
| `html` | Export a read-only Explorer bundle (`index.html`, `grafr-snapshot.json`, `assets/`), or a self-contained `.html` file with `--single-file`. `--redact-source` strips source snippets, signatures, host paths, and daemon metadata. |
| `mermaid` | Export a deterministic Mermaid `flowchart TD` diagram (`-` for stdout). |
| `svg` | Export a deterministic self-contained vector SVG C4 diagram (`-` for stdout). |
| `dossier` | Export a plain-English Markdown Architecture Dossier (`-` for stdout); supports `--redact-source`. |

## `grafr mcp`

Start an MCP `stdio` session proxied to the worktree daemon. See
[Connecting Coding Agents](../guides/agents.md).

```sh
grafr mcp [--path <PATH>]
```

## Exit status

| Code | Meaning |
| :--- | :--- |
| `0` | Success |
| non-zero | Failure: verification failed, invalid arguments, not a Git repository, daemon error, or (for `merge-driver`) a semantic merge conflict |

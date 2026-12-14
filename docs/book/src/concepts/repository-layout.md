# Repository Layout

`grafr init` creates a `.grafr/` directory at the root of your repository. Everything except
the cache and the daemon runtime files is meant to be committed.

```text
.grafr/
├── config.toml                  # Languages, excludes, daemon, enrichment profile, verification commands  [Governance Artifact]
├── ontology.ttl                 # Closed OWL/RDFS structural & architectural metamodel                     [Governance Artifact]
├── vocabulary.ttl               # SKOS Domain Concepts (inferred / curated)
├── desired.trig                 # Active Change Plan — empty when no plan is active                       [Governance Artifact]
├── semantic/                    # Semantic Bindings, one shard per top-level directory
│   ├── billing.trig
│   └── auth.trig
├── shapes/
│   └── architecture.shacl.ttl   # SHACL Architectural Invariants                                          [Governance Artifact]
├── queries/                     # Optional custom .scm tree-sitter & *.rq Tier-2 SPARQL role overrides (empty by default)
├── .gitignore                   # Ignores the runtime files below
├── db/                          # Disposable Oxigraph/RocksDB cache                                       (ignored)
├── daemon.json                  # { pid, port, socket, token }, mode 0600                                 (ignored)
├── daemon.sock                  # Local IPC socket                                                        (ignored)
└── daemon.lock                  # Daemon startup lock                                                     (ignored)
```

## What `grafr init` changes outside `.grafr/`

`grafr init` also wires up the [semantic merge driver](../guides/git.md):

- **`.gitattributes`** gets:

  ```gitattributes
  .grafr/*.ttl merge=grafr-rdf
  .grafr/**/*.ttl merge=grafr-rdf
  .grafr/*.trig merge=grafr-rdf
  .grafr/**/*.trig merge=grafr-rdf
  ```

- **`.git/config`** (local) registers a `[merge "grafr-rdf"]` driver that runs
  `grafr merge-driver`.

> The `.git/config` entry is local to each clone. A teammate who clones the repo should run
> `grafr init` once. It is idempotent: existing `config.toml`, `ontology.ttl`, `vocabulary.ttl`,
> `desired.trig`, and shapes are left untouched, and `.gitattributes` rules are only added
> if missing.

## Canonical serialization

All committed files are written in a canonical form so diffs stay small and merges stay
predictable:

- no blank nodes (`_:b0`, `[ … ]`, or `( … )`), ever;
- prefixes and triples are sorted deterministically;
- every write is atomic (write to a temporary file, then rename).

## Governance Artifacts

The files marked **[Governance Artifact]** define what the code *should* look like. Coding
agents must not change them during implementation. The one exception is `gr:realizedBy`
bindings in `desired.trig`, recorded through the `bind_change_operation` MCP tool.
See [Verification Gates](verification.md#stage-1--governance-artifact-integrity).

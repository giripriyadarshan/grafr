# Architectural Invariants (SHACL)

An **Architectural Invariant** is a standing rule the repository must satisfy at all times,
unlike a [Change Plan](../concepts/change-plans.md), which describes work in flight. Invariants are
SHACL shapes in `.grafr/shapes/*.ttl`, and they are checked by the
[Semantic Gate](../concepts/verification.md#stage-2--semantic-gate).

You do not need to write SHACL by hand. Grafr ships templates for the common rules.

## List what is active

```sh
grafr shapes list
```

```text
Active SHACL shape files (1):
  - .grafr/shapes/architecture.shacl.ttl (27 triples, 2 NodeShape(s))
      * https://grafr.dev/ontology/core#ForbidDependency_src_db_To_module_src_billing_ff4b9384_Shape
      * https://grafr.dev/ontology/core#SemanticBindingIntegrityShape
Built-in templates:
  - no-circular-modules: Forbid circular module dependencies across Resolved Structural Relations
  - forbid-dependency: Forbid dependencies from Layer/Module prefix A to Layer/Module prefix B or External Symbol package X
  - require-endpoint-concept: Require every public gr:Endpoint to have a Curated Domain Concept Semantic Binding
```

## Built-in templates

```sh
grafr shapes add-template <template> [options]
```

### `no-circular-modules`

Forbids module dependency cycles.

```sh
grafr shapes add-template no-circular-modules
```

### `forbid-dependency`

Layer A must not depend on layer B, or on an external package.

```sh
# Domain must not depend on infrastructure
grafr shapes add-template forbid-dependency --from src/domain --to src/infra

# Domain must not use the sqlx crate
grafr shapes add-template forbid-dependency --from src/domain --to-external cargo:sqlx

# npm packages work too
grafr shapes add-template forbid-dependency --from web/src/ui --to-external @prisma/client
```

| Option | Meaning |
| :--- | :--- |
| `--from <prefix>` | Source layer or module path prefix (required) |
| `--to <prefix>` | Forbidden target path prefix |
| `--to-external <pkg>` | Forbidden external package (`sqlx`, `cargo:sqlx`, `@prisma/client`; alias `--to-package`) |

### `require-endpoint-concept`

Every public `Endpoint` must have a **curated** Domain Concept binding. This keeps your API
surface tied to the business language.

```sh
grafr shapes add-template require-endpoint-concept
```

All templates accept `--file <name>` to target another file inside `.grafr/shapes/` (default
`architecture.shacl.ttl`), plus `--json` and `--path`.

## Invariants vs. plan operations

| | Architectural Invariant | `ForbidRelation` in a Change Plan |
| :--- | :--- | :--- |
| Lifetime | Permanent | Until the plan is completed |
| Stored in | `.grafr/shapes/*.ttl` | `.grafr/desired.trig` |
| Language | SHACL | Typed operation |
| Use for | Standing architecture rules | "This particular change must not introduce X" |

## Custom shapes

Add your own `.ttl` file in `.grafr/shapes/` with arbitrary SHACL shapes over the
[ontology](../reference/ontology.md) terms. Keep them blank-node-free (use named shapes) like the
generated ones, so the files stay mergeable.

## Heuristic edges

By default, shapes are evaluated only against **resolved** relations, so a name-matching guess can
never fail your build. If you want a stricter check:

```sh
grafr verify --include-heuristic
```

## Protection

Shapes are Governance Artifacts. Changing or deleting them with uncommitted edits fails
verification, so commit shape changes on their own, reviewed like any other architectural decision.

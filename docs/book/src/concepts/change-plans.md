# Change Plans & Reconciliation

A **Change Plan** is an ephemeral, typed description of an architectural change you want to
make. It lives in `.grafr/desired.trig` (`graph:desired`) while the work is in progress and is
cleared when the work is accepted ([ADR-0003](../design/adr/0003.md)).

A plan is *not* a snapshot of the target architecture. It is a small set of targeted
requirements, so it stays meaningful as the rest of the code keeps changing.

## Change Operations

| Operation | Meaning | CLI |
| :--- | :--- | :--- |
| **`RequireEntity`** | A Code Entity of a given kind (and optionally path, name, Domain Concept, or Architectural Roles) must exist. | `grafr plan add require-entity` |
| **`RequireRelation`** | A resolved relation (`calls`, `depends_on`, `communicates_via`) must exist between two entities, modules, or paths. | `grafr plan add require-relation` |
| **`ForbidRelation`** | No resolved relation may exist from the source (entity, module, or path prefix) to the target (entity, module prefix, or external package such as `cargo:sqlx`). | `grafr plan add forbid-relation` |
| **`IntentSpec`** | A natural-language behavioral or acceptance requirement attached to an entity, operation, or Domain Concept. Not machine-checked; it is read by the agent and the reviewing human. | `grafr plan add intent-spec` |

Every operation has a deterministic IRI of the form `urn:grafr:plan:<kind>:<hash>`, so adding the
same operation twice is idempotent.

### Placeholders and `gr:realizedBy`

`RequireEntity` describes something that does not exist yet. When the agent creates it, the
agent **binds** the placeholder to the real Code Entity:

```sh
grafr plan bind \
  --operation urn:grafr:plan:require-entity:<hash> \
  --entity    urn:grafr:entity:src/billing/refund.rs#RefundService::issue_refund
```

This writes a `gr:realizedBy` triple. It is the only edit to `desired.trig` that the
[Governance check](verification.md) permits during an agent run.

Operations may refer to a `RequireEntity` placeholder by its operation IRI. For example, a
`RequireRelation` can say "the new handler must call the new service".

## Authoring a plan

### From the CLI

```sh
grafr plan add require-entity \
  --kind Callable --repo-path src/billing/refund.rs \
  --qualified-name RefundService::issue_refund \
  --concept refunds --role HttpHandler \
  --intent "Issue a full refund; reject if the order is older than 30 days"

grafr plan add require-relation \
  --from src/billing/refund.rs --to src/db/orders.rs --kind calls

grafr plan add forbid-relation \
  --from src/billing --to cargo:sqlx

grafr plan add intent-spec \
  --target src/billing/refund.rs \
  --prompt "Refunds must be idempotent per order id"
```

Every `add` command accepts `--iri` to choose the operation IRI yourself and `--json` for
machine-readable output.

### From the studio

The [Visual Graph Studio](../guides/studio.md) lets you add placeholders, draw required
relations, and mark existing edges as forbidden. Every action writes through to
`desired.trig` immediately.

### By hand

`desired.trig` is plain TriG. It is canonical and deterministic, so hand edits are fine if you
keep to the ontology. Prefer the CLI for anything non-trivial.

## Checking progress

```sh
grafr plan status            # satisfied vs unsatisfied operations
grafr plan status --json
```

Only **resolved** relations count, unless you add `--include-heuristic`.

## The reconciliation loop

**Reconciliation** is the workflow in which an external coding agent drives a plan to green:

1. A human writes or approves the plan and **commits it**, so it becomes the baseline for the
   Governance check.
2. The human tells the agent something like *"Reconcile the active Grafr change plan."*
3. The agent calls [`get_reconciliation_plan`](../reference/mcp.md#get_reconciliation_plan) to
   see what is unsatisfied and which
   [invariants](../guides/invariants.md) apply, and
   [`get_semantic_context`](../reference/mcp.md#get_semantic_context) to understand the
   surrounding code.
4. The agent edits the source code. Grafr never does ([ADR-0001](../design/adr/0001.md)).
5. For every new `RequireEntity`, the agent calls
   [`bind_change_operation`](../reference/mcp.md#bind_change_operation).
6. The agent calls [`verify_changes`](../reference/mcp.md#verify_changes) and iterates on the
   diagnostics until it passes.
7. The human reviews the result and runs `grafr plan complete`, which verifies the plan is
   satisfied and clears `desired.trig` (`--force` clears it regardless).

> [!NOTE]
> The agent cannot make verification pass by editing the plan, the invariants, the ontology, or
> `config.toml`. Those are Governance Artifacts, and any uncommitted change to them fails
> verification at Stage 1.

## Removing an operation

```sh
grafr plan remove urn:grafr:plan:forbid-relation:<hash>
```

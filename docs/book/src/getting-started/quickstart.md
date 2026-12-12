# Quickstart

This walkthrough indexes a small repository, queries the graph, writes a Change Plan, and watches
verification catch a violation. All output below was produced by a real run.

## 1. Initialize

From the root of any Git repository (or linked worktree):

```sh
grafr init
```

```text
Initialized Grafr in /work/shop/.grafr (ontology=91 quads, actual=179 quads across 6 files)
```

This scaffolds [`.grafr/`](../concepts/repository-layout.md), registers the Git merge driver,
starts the per-worktree daemon, and runs the first index. Commit the new files:

```sh
git add -A && git commit -m "Add Grafr"
```

## 2. Index and query

The daemon re-indexes on every file save. You can also trigger it explicitly:

```sh
grafr index
```

```text
Indexed 6 files (11 entities, 2 external symbols, 10 resolved relations, 1 heuristic relations, actual=179 quads)
```

Query the graph with SPARQL:

```sh
grafr query 'PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT ?entity ?kind WHERE {
  GRAPH <urn:grafr:graph:actual> {
    ?entity a ?kind . FILTER(?kind IN (gr:Callable, gr:TypeDefinition))
  }
} ORDER BY ?entity'
```

```text
entity                                                       kind
<urn:grafr:entity:src/billing/checkout.rs#charge>            <https://grafr.dev/ontology/core#Callable>
<urn:grafr:entity:src/db/orders.rs#OrderRepository>          <https://grafr.dev/ontology/core#TypeDefinition>
<urn:grafr:entity:src/db/orders.rs#OrderRepository::new>     <https://grafr.dev/ontology/core#Callable>
<urn:grafr:entity:src/db/orders.rs#OrderRepository::save>    <https://grafr.dev/ontology/core#Callable>
<urn:grafr:entity:src/main.rs#main>                          <https://grafr.dev/ontology/core#Callable>
```

Use `--json` or `--format turtle` for machine-readable output.

## 3. Write a Change Plan

Say billing code must never touch the `sqlx` crate directly:

```sh
grafr plan add forbid-relation \
  --from src/billing --to cargo:sqlx \
  --intent "Billing must reach the database only through the db layer"
```

```text
Added ForbidRelation urn:grafr:plan:forbid-relation:9412492ec71ba950892871f2 (4 desired quads)
```

```sh
grafr plan status
```

```text
Change Plan status: 1/1 satisfied (0 unsatisfied)
  [PASS] urn:grafr:plan:forbid-relation:… (ForbidRelation): Satisfied: zero Resolved (any) relations from <urn:grafr:entity:src/billing> to <urn:grafr:ext:cargo:sqlx>
```

## 4. Verify

Verify right after writing the plan and you will see this:

```text
Verification FAILED for /work/shop (baseline=HEAD)
  [FAIL] Governance Artifact integrity (1 violation(s)):
    - .grafr/desired.trig (UnauthorizedPlanEdit): protected Change Plan requirements … were modified …
  [SKIP] Semantic Gate (Change Plan & SHACL Architectural Invariants)
  [SKIP] Behavioral Gate (skipped_due_to_governance_failure)
```

That is the [Governance gate](../concepts/verification.md#stage-1--governance-artifact-integrity)
working as intended: the plan is an uncommitted edit to a protected file. **Commit the plan**
(or pass `--allow-governance-edits` while you are the one authoring it):

```sh
git add -A && git commit -m "Plan: billing must not use sqlx"
```

Now let an agent, or a careless edit, break the rule. Add `use sqlx::PgPool;` to
`src/billing/checkout.rs` and run `grafr verify` again:

```text
Verification FAILED for /work/shop (baseline=HEAD)
  [PASS] Governance Artifact integrity
  [FAIL] Semantic Gate (1 unsatisfied plan op(s), 0 SHACL violation(s)):
    - plan_op=urn:grafr:plan:forbid-relation:… (ForbidRelation): Violated ForbidRelation: found 1 Resolved (any) relation(s) from <urn:grafr:entity:src/billing> to <urn:grafr:ext:cargo:sqlx> (first: <urn:grafr:entity:src/billing/checkout.rs> --dependsOn--> <urn:grafr:ext:cargo:sqlx#PgPool>)
  [PASS] Behavioral Gate (0 commands configured)
Error: Grafr verification failed
```

Revert the edit and it passes:

```text
Verification PASSED for /work/shop (baseline=HEAD)
  [PASS] Governance Artifact integrity
  [PASS] Semantic Gate (1 shape file(s), 1 plan op(s), filtered_heuristic=1)
  [PASS] Behavioral Gate (0 commands configured)
```

## 5. Clear the plan

Once the work is accepted, clear the plan so `desired.trig` is empty at rest:

```sh
grafr plan complete
```

```text
Completed Change Plan (cleared 1 operation(s); .grafr/desired.trig is now empty at rest)
```

## 6. Open the studio and connect an agent

```sh
grafr serve            # prints and opens http://127.0.0.1:7878/#token=…
grafr mcp              # stdio MCP server for coding agents
```

* [Visual Graph Studio](../guides/studio.md)
* [Connecting Coding Agents (MCP)](../guides/agents.md)

When you are done, `grafr daemon stop` shuts the worktree daemon down (it would also stop on
its own after 15 idle minutes).

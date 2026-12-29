# MCP Tools & Resources

Grafr exposes a Model Context Protocol server (`v2` control plane with 13 tools and 4 resources)
so coding agents can search architecture, analyze blast radius, draft and simulate Change Plans,
work through reconciliation, and verify their changes without writing SPARQL or SHACL.

| Transport | How to connect |
| :--- | :--- |
| `stdio` | Run `grafr mcp` in the repository. It proxies to the worktree daemon, starting it if needed. |
| Streamable HTTP | `http://127.0.0.1:<port>/mcp` with `Authorization: Bearer <token>` from `.grafr/daemon.json`. |

See [Connecting Coding Agents](../guides/agents.md) for client configuration.

## Tools

### `search_architecture`

Searches Domain Concepts, Modules, Symbols, and HTTP/RPC/SQL Contracts with plain-English
`rdfs:comment` rationales, parent capability/module hints, and `gr:verifies` linked test counts.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `query` | string | required | Search text across Domain Concepts, Modules, Symbols, Contracts, and rationales |
| `scope` | string | `"all"` | `"all"`, `"concept"`, `"module"`, `"symbol"`, or `"contract"` |
| `limit` | integer | `20` | Maximum matches (`1`–`100`) |
| `include_tests` | bool | `false` | Include test/fixture entities in results |

### `analyze_impact`

Computes reverse-BFS blast radius for a target entity, module, or Domain Concept, returning
`risk_level`, `direct_callers`, `transitive_caller_count`, `affected_capabilities`,
`affected_endpoints`, `affected_modules`, applicable SHACL invariants, and `edge_confidence_summary`.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `target` | string | required | Domain Concept IRI/slug, Code Entity/Module IRI, `path#symbol`, repo path, or External Symbol IRI |
| `depth` | integer | `3` | Reverse-BFS depth (`1`–`4`) |
| `include_heuristic` | bool | `false` | Include heuristic relations |

### `trace_flow`

Traces bounded upstream and/or downstream execution and cross-language Contract Links
(`gr:calls`, `gr:callsEndpoint`, `gr:readsFrom`, `gr:writesTo`, `gr:publishesTo`, `gr:subscribesTo`,
`gr:implements`, `gr:extends`).

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `target` | string | required | Domain Concept IRI/slug, Code Entity/Module IRI, `path#symbol`, repo path, or External Symbol IRI |
| `direction` | string | `"both"` | `"both"`, `"upstream"`, or `"downstream"` |
| `depth` | integer | `3` | Traversal depth (`1`–`4`) |
| `include_heuristic` | bool | `false` | Include heuristic relations |

### `get_architecture_diff`

Compares current working-tree `graph:actual` and `graph:semantic` against the `HEAD` baseline
without mutating `.grafr/db/`, returning added/removed/interface-changed entities, added/removed
edges, `ScopeFence` `out_of_scope_paths`, `undocumented_public_entities`, `newly_drifted_bindings`,
and `affected_capabilities`.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `baseline` | string | `"HEAD"` | Locked to `"HEAD"` for agent safety; non-`"HEAD"` values are rejected |
| `include_heuristic` | bool | `false` | Include heuristic relations in edge comparison |

### `propose_change_plan`

Stages a guardrail-verified Change Plan draft **only** into `.grafr/plan-draft.trig` with W3C
PROV-O attribution (`prov:wasAttributedTo`), runs pre-flight SHACL simulation on the draft, and
broadcasts `plan_draft_updated`. Never touches `.grafr/desired.trig` and cannot self-approve; a
human must run `grafr plan approve` or approve in the Studio UI.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `summary` | string? | — | Human-readable summary of the proposed draft |
| `require_entities[]` | object | `[]` | `{ entity_kind?, repo_path?, qualified_name?, target_entity?, bound_concept?, required_roles[], intent_prompt?, require_semantic_binding? }` |
| `require_relations[]` | object | `[]` | `{ source, target, relation_kind?, intent_prompt? }` |
| `forbid_relations[]` | object | `[]` | `{ source, target, relation_kind?, intent_prompt? }` |
| `require_contracts[]` | object | `[]` | `{ contract_key, target_entity?, polarity?, intent_prompt? }` |
| `forbid_entities[]` | object | `[]` | `{ target, intent_prompt? }` |
| `freeze_interfaces[]` | object | `[]` | `{ target_entity, expected_fingerprint?, intent_prompt? }` |
| `scope_fence` / `scope_fences[]` | object | — | `{ allowed_prefixes[], frozen_prefixes[], intent_prompt? }` |
| `intent_specs[]` | object | `[]` | `{ intent_prompt, target_entity?, bound_concept?, required_test_target?, required_test_command? }` |
| `require_tests[]` | object | `[]` | `{ target?, command?, linked_intent?, intent_prompt? }` |
| `require_semantic_binding` | bool? | — | Enforce Zero Undocumented Additions (`gr:requireSemanticBinding true`) |
| `agent_id` | string? | `"urn:grafr:agent:mcp"` | PROV-O agent IRI or identifier |
| `include_heuristic` | bool | `false` | Include heuristic relations during simulation |

### `simulate_change_plan`

Simulates `.grafr/plan-draft.trig`, `.grafr/desired.trig`, or inline `candidate_operations`
against SHACL Architectural Invariants without mutating disk state, returning
`PlanSimulationReport` (`predicted_passed`, `risk_level`, `new_violations`,
`preexisting_violation_count`, `breaking_contract_warnings`, `edge_confidence_summary`).

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `source` | string | `"draft"` | `"draft"` (`.grafr/plan-draft.trig`) or `"active"` (`.grafr/desired.trig`) |
| `candidate_operations` | object? | — | Optional inline candidate operations for pure dry-run simulation without disk writes |
| `include_heuristic` | bool | `false` | Include heuristic relations during simulation |

### `get_reconciliation_plan`

Evaluates the active Change Plan (`graph:desired`) against `graph:actual`. Returns satisfied and
unsatisfied Change Operations, Intent Specs, affected inbound callers, bound Domain Concepts,
and the Architectural Invariants that apply.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `include_heuristic` | bool | `false` | Also count heuristic relations when evaluating relation requirements |

### `get_semantic_context`

Returns an importance-ranked, token-budgeted k-hop architectural neighborhood of a target:
signatures, extracted `doc_summary`, source line spans (`start_line`, `end_line`), Architectural
Roles, resolved relations, cross-language Contract Links, inbound callers, and Semantic Bindings
with drift status, plus truncation metadata (`total_matching_entities`, `omitted_entity_count`,
`truncated`).

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `target` | string | required | Domain Concept IRI or slug, Code Entity / Module IRI, or a repo-relative file or directory path |
| `hops` | integer | `2` | Traversal radius, `0`–`5` |
| `include_heuristic` | bool | `false` | Include heuristic relations |
| `detail_level` | string | `"full"` | `"summary"` (omits verbose signatures/doc details and compacts bindings) or `"full"` |
| `max_entities` | integer | `60` | Maximum ranked entities to return (`1`–`250`) |

### `bind_change_operation`

Records `gr:realizedBy`, linking a `RequireEntity` operation to the Code Entity the agent
actually created. This is the **only** change to `desired.trig` an agent may make; it does not
alter the plan's requirements and does not trip the Governance check.

| Argument | Type | Description |
| :--- | :--- | :--- |
| `operation_iri` | string | The `gr:RequireEntity` operation IRI (`urn:grafr:plan:require-entity:…`) |
| `realized_entity_iri` | string | The concrete entity IRI (`urn:grafr:entity:…`) |

### `verify_changes`

Runs all three [verification gates](../concepts/verification.md) (including Stage 1 `ScopeFence`
enforcement) and returns a structured report.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `baseline` | string | `"HEAD"` | Locked to `"HEAD"` for Stage 1 Governance Artifact tamper detection; any other value is rejected |
| `include_heuristic` | bool | `false` | Include heuristic relations in the Semantic Gate |
| `mode` | string | `"full"` | `"fast"` (Stages 1–2), `"affected"` (scoped commands for changed files), or `"full"` (all behavioral gates) |

### `list_domain_concepts`

Lists or searches SKOS Domain Concepts so agents reuse existing domain language before
proposing new terms. Returns labels, definitions, broader concepts, curation state, and bound
entity counts.

| Argument | Type | Description |
| :--- | :--- | :--- |
| `query` | string? | Case-insensitive filter over IRI, `prefLabel`, `altLabel`, and definition |
| `curation_state` | string? | `"curated"` or `"inferred"` |

### `propose_semantic_annotations`

Registers new **Inferred** Domain Concepts and/or Semantic Bindings, with W3C PROV-O agent
provenance and current Interface Fingerprints. Never overwrites Curated records and never
modifies `ontology.ttl`.

| Argument | Type | Description |
| :--- | :--- | :--- |
| `concepts[]` | object | `{ slug, pref_label, alt_labels[], broader_slugs[], definition? }` |
| `bindings[]` | object | `{ subject_entity_iri, concept_slug, rationale? }` |
| `agent_id` | string? | Agent IRI or identifier for provenance (default `urn:grafr:agent:mcp`) |

### `query_sparql`

Read-only SPARQL 1.1 (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`) across all five graphs. Any
SPARQL Update is rejected.

| Argument | Type | Description |
| :--- | :--- | :--- |
| `query` | string | The SPARQL query |

## Resources

| URI | MIME type | Contents |
| :--- | :--- | :--- |
| `grafr://ontology` | `text/turtle` | Combined canonical Turtle serialization of `urn:grafr:graph:ontology` and `urn:grafr:graph:vocabulary` |
| `grafr://shapes` | `text/turtle` | Canonical Turtle serialization of all active SHACL shapes from `.grafr/shapes/` — read these *before* editing code |
| `grafr://plan` | `application/trig` | Canonical TriG serialization of `urn:grafr:graph:desired` (the active Change Plan) |
| `grafr://plan-draft` | `application/trig` | Current staged Change Plan draft in `.grafr/plan-draft.trig` (if any) |

## The reconciliation loop

```text
search_architecture / analyze_impact ──▶ propose_change_plan ──▶ simulate_change_plan (0 violations)
                                                                          │
                                                            Human runs `grafr plan approve`
                                                                          │
get_reconciliation_plan ──▶ get_semantic_context ──▶ edit code ◀──────────┘
         ▲                                              │
         │                                              ▼
   verify_changes ◀── bind_change_operation (for each new RequireEntity)
         │
         └── green? done.  red? read diagnostics and loop.
```

See [Change Plans & Reconciliation](../concepts/change-plans.md).

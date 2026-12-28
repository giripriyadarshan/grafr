# MCP Tools & Resources

Grafr exposes a Model Context Protocol server so coding agents can read the architecture,
work through a Change Plan, and verify their changes without writing SPARQL or SHACL.

| Transport | How to connect |
| :--- | :--- |
| `stdio` | Run `grafr mcp` in the repository. It proxies to the worktree daemon, starting it if needed. |
| Streamable HTTP | `http://127.0.0.1:<port>/mcp` with `Authorization: Bearer <token>` from `.grafr/daemon.json`. |

See [Connecting Coding Agents](../guides/agents.md) for client configuration.

## Tools

### `get_reconciliation_plan`

Evaluates the active Change Plan (`graph:desired`) against `graph:actual`. Returns satisfied and
unsatisfied Change Operations, Intent Specs, affected inbound callers, bound Domain Concepts,
and the Architectural Invariants that apply.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `include_heuristic` | bool | `false` | Also count heuristic relations when evaluating relation requirements |

### `get_semantic_context`

Returns the k-hop neighborhood of a target: signatures, extracted `doc_summary`, source line spans
(`start_line`, `end_line`), Architectural Roles, resolved relations, cross-language Contract
Links, inbound callers, and Semantic Bindings with drift status.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `target` | string | required | Domain Concept IRI or slug, Code Entity / Module IRI, or a repo-relative file or directory path |
| `hops` | integer | `2` | Traversal radius, `0`–`5` |
| `include_heuristic` | bool | `false` | Include heuristic relations |

### `bind_change_operation`

Records `gr:realizedBy`, linking a `RequireEntity` operation to the Code Entity the agent
actually created. This is the **only** change to `desired.trig` an agent may make; it does not
alter the plan's requirements and does not trip the Governance check.

| Argument | Type | Description |
| :--- | :--- | :--- |
| `operation_iri` | string | The `gr:RequireEntity` operation IRI (`urn:grafr:plan:require-entity:…`) |
| `realized_entity_iri` | string | The concrete entity IRI (`urn:grafr:entity:…`) |

### `verify_changes`

Runs all three [verification gates](../concepts/verification.md) and returns a structured
report.

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `baseline` | string | `"HEAD"` | Locked to `"HEAD"` for Stage 1 Governance Artifact tamper detection; omitting it or passing `"HEAD"` uses `HEAD`, and any other value is rejected |
| `include_heuristic` | bool | `false` | Include heuristic relations in the Semantic Gate |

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

## The reconciliation loop

```text
get_reconciliation_plan ──▶ get_semantic_context ──▶ edit code
         ▲                                              │
         │                                              ▼
   verify_changes ◀── bind_change_operation (for each new RequireEntity)
         │
         └── green? done.  red? read diagnostics and loop.
```

See [Change Plans & Reconciliation](../concepts/change-plans.md).

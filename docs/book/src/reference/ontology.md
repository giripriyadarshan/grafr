# Ontology

The ontology is the **closed** metamodel in `.grafr/ontology.ttl`: the complete set of entity
kinds, roles, relations, and properties Grafr understands. It is human-governed; neither LLMs nor
agents change it ([ADR-0002](../design/adr/0002.md)).

- Namespace: `gr:` = `https://grafr.dev/ontology/core#`
- Other vocabularies: [SKOS](https://www.w3.org/TR/skos-reference/) for Domain Concepts,
  [PROV-O](https://www.w3.org/TR/prov-o/) for provenance, SHACL for invariants.

```turtle
@prefix gr:   <https://grafr.dev/ontology/core#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix sh:   <http://www.w3.org/ns/shacl#> .
```

## Classes

### Code (Tier 1)

| Class | Subclass of | Meaning |
| :--- | :--- | :--- |
| `gr:CodeEntity` | | Anything defined in the repository |
| `gr:Module` | `CodeEntity` | A file or module |
| `gr:TypeDefinition` | `CodeEntity` | Struct, class, enum, interface, type alias |
| `gr:Callable` | `CodeEntity` | Function or method |
| `gr:Endpoint` | `Callable` | An HTTP route handler |
| `gr:DataStore` | `CodeEntity` | A table or other persistent store |
| `gr:ExternalSymbol` | | A symbol from a dependency, minted from manifests and imports |
| `gr:StructuralRelation` | | A reified relation edge that carries its confidence |

### Architectural roles (Tier 2)

`gr:ArchitecturalRole` has four closed members, assigned deterministically from external-symbol usage
and structural patterns:

`gr:HttpHandler`, `gr:Repository`, `gr:EventPublisher`, `gr:EventConsumer`.

### Semantics (Tier 3)

| Class | Meaning |
| :--- | :--- |
| `gr:SemanticBinding` | Links a Code Entity to a Domain Concept, with fingerprint and curation state |
| `skos:Concept` | A Domain Concept in `vocabulary.ttl` |

### Change Plan

| Class | Meaning |
| :--- | :--- |
| `gr:ChangeOperation` | Base class of plan operations |
| `gr:RequireEntity`, `gr:RequireRelation`, `gr:ForbidRelation`, `gr:IntentSpec` | Core structural and intent Change Plan operations |
| `gr:ScopeFence`, `gr:RequireContract`, `gr:ForbidEntity`, `gr:FreezeInterface`, `gr:RequireTest`, `gr:AcceptanceCriterion` | Governance fence, contract, API-freeze, and test-traceability operations; see [Change Plans](../concepts/change-plans.md) |

## Properties

### On code entities

| Property | Meaning |
| :--- | :--- |
| `gr:repoPath` | Repo-relative file path |
| `gr:qualifiedName` | Qualified symbol name, e.g. `OrderRepository::save` |
| `gr:language` | Source language |
| `gr:signature` | Normalized public signature |
| `gr:visibility` | Visibility of the symbol |
| `gr:bodyDigest` | Body hash (local cache only; never exported to Git) |
| `gr:hasParseError` | `true` if the file had syntax errors (valid siblings are still extracted) |
| `gr:isTestEntity` | `true` if the entity is a test suite, test function, or test class (`xsd:boolean`) |
| `gr:contractKey` | Normalized route template, RPC name, or table name used to match Contract Links |
| `gr:docSummary` | Extracted doc comment summary for the entity (`xsd:string`) |
| `gr:startLine` | 1-indexed start line in the source file (`xsd:integer`) |
| `gr:endLine` | 1-indexed end line in the source file (`xsd:integer`) |
| `gr:hasRole` | Entity → `ArchitecturalRole` |
| `gr:defines` | Module → entity it defines |

### On external symbols

`gr:ecosystem` (`cargo`, `npm`, `pypi`, …) and `gr:packageName`.

### Relations

| Property | Meaning |
| :--- | :--- |
| `gr:calls` | Callable → callable |
| `gr:dependsOn` | General dependency (imports, type use, package dependency) |
| `gr:communicatesVia` | Cross-language **Contract Link** (shared HTTP route, RPC name, or SQL table) |
| `gr:implements` | Type/class → interface/trait/protocol it implements |
| `gr:extends` | Type/class → base class/type it inherits or embeds |
| `gr:readsFrom` | Entity → DataStore (table/collection) it queries (`SELECT`, `find`, `get`) |
| `gr:writesTo` | Entity → DataStore it mutates (`INSERT`, `UPDATE`, `DELETE`, `save`) |
| `gr:callsEndpoint` | Client/caller → Endpoint/RPC it invokes |
| `gr:publishesTo` | Producer → Event topic/queue/exchange it emits to |
| `gr:subscribesTo` | Consumer → Event topic/queue/handler it listens to |
| `gr:verifies` | Test entity (`gr:isTestEntity true`) → production entity it exercises |

When an edge needs metadata, it is reified as a `gr:StructuralRelation` with
`gr:relationSource`, `gr:relationTarget`, `gr:relationKind`, and
`gr:resolutionConfidence` (`"resolved"` or `"heuristic"`).

### On semantic bindings

| Property | Values / meaning |
| :--- | :--- |
| `gr:subjectEntity` | The bound Code Entity |
| `gr:boundConcept` | The `skos:Concept` it implements |
| `gr:implementsConcept` | Direct entity → concept shortcut |
| `gr:interfaceFingerprint` | BLAKE3 digest of the public interface when bound |
| `gr:curationState` | `"inferred"` or `"curated"` |
| `gr:driftState` | `"verified"` or `"drifted"` |
| `prov:*` | Provenance: which agent or model, and when |

### On change operations

| Property | Meaning |
| :--- | :--- |
| `gr:entityKind` | Required kind for a `RequireEntity` |
| `gr:targetEntity` | Entity or placeholder an operation targets |
| `gr:relationSource`, `gr:relationTarget`, `gr:relationKind` | Endpoints and kind of a required/forbidden relation |
| `gr:intentPrompt` | Natural-language requirement text |
| `gr:realizedBy` | Concrete entity that realizes a `RequireEntity` placeholder |
| `gr:allowedPathPrefix` | Allowed repository-relative path prefix on a `gr:ScopeFence` |
| `gr:frozenPathPrefix` | Frozen path prefix on a `gr:ScopeFence` (overrides `gr:allowedPathPrefix`) |
| `gr:requiredContractKey` | Normalized contract key required by `gr:RequireContract` |
| `gr:contractPolarity` | Expected contract polarity (`provider`, `consumer`, or `producer`) |
| `gr:expectedFingerprint` | Expected `blake3:...` interface digest enforced by `gr:FreezeInterface` |
| `gr:requiredTestTarget` | Target entity requiring `gr:verifies` test coverage |
| `gr:requiredTestCommand` | Explicitly trusted verification command required by `gr:RequireTest` / `gr:AcceptanceCriterion` |
| `gr:linkedIntent` | Links a `RequireTest` or `AcceptanceCriterion` to its governing `gr:IntentSpec` |
| `gr:requireSemanticBinding` | `true` to require a documented `gr:SemanticBinding` (`rdfs:comment`) on realized entities |

## Vocabulary (SKOS)

Domain Concepts live in `.grafr/vocabulary.ttl` with:

| Property | Meaning |
| :--- | :--- |
| `skos:prefLabel` | Preferred label (one per language) |
| `skos:altLabel` | Synonyms; `grafr curate merge` adds the merged concept's labels here |
| `skos:broader` | Parent concept |
| `skos:definition` | Short definition (one per language) |
| `gr:curationState` | `"inferred"` or `"curated"` |

## Querying examples

Entities with a heuristic outbound relation:

```sparql
PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT ?from ?to WHERE {
  GRAPH <urn:grafr:graph:actual> {
    ?rel a gr:StructuralRelation ;
         gr:relationSource ?from ; gr:relationTarget ?to ;
         gr:resolutionConfidence "heuristic" .
  }
}
```

Drifted bindings and their concepts:

```sparql
PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT ?entity ?concept WHERE {
  GRAPH <urn:grafr:graph:semantic> {
    ?b a gr:SemanticBinding ;
       gr:subjectEntity ?entity ; gr:boundConcept ?concept ;
       gr:driftState "drifted" .
  }
}
```

Public endpoints with no curated concept:

```sparql
PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT ?endpoint WHERE {
  GRAPH <urn:grafr:graph:actual> { ?endpoint a gr:Endpoint }
  FILTER NOT EXISTS {
    GRAPH <urn:grafr:graph:semantic> {
      ?b gr:subjectEntity ?endpoint ; gr:curationState "curated"
    }
  }
}
```

## File format guarantees

Every exported file is canonical Turtle/TriG: sorted prefixes and triples, **zero blank nodes**,
and deterministic IRIs for every node, so diffs are minimal and
[merges are semantic](../guides/git.md#the-semantic-merge-driver). Always read and write them with
Grafr or a standards-compliant RDF 1.1 parser; Grafr does not use RDF/XML or RDF 1.2 triple terms.

//! Canonical namespaces, five Named Graph IRIs, deterministic IRI constructors,
//! and top-level directory sharding rules for Semantic Bindings.

use std::collections::BTreeMap;

use oxrdf::NamedNode;

pub const GR_NAMESPACE: &str = "https://grafr.dev/ontology/core#";
pub const OWL_NAMESPACE: &str = "http://www.w3.org/2002/07/owl#";
pub const PROV_NAMESPACE: &str = "http://www.w3.org/ns/prov#";
pub const RDF_NAMESPACE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub const RDFS_NAMESPACE: &str = "http://www.w3.org/2000/01/rdf-schema#";
pub const SHACL_NAMESPACE: &str = "http://www.w3.org/ns/shacl#";
pub const SKOS_NAMESPACE: &str = "http://www.w3.org/2004/02/skos/core#";
pub const XSD_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema#";

pub const RDF_TYPE_IRI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

pub const ONTOLOGY_GRAPH_IRI: &str = "urn:grafr:graph:ontology";
pub const VOCABULARY_GRAPH_IRI: &str = "urn:grafr:graph:vocabulary";
pub const ACTUAL_GRAPH_IRI: &str = "urn:grafr:graph:actual";
pub const SEMANTIC_GRAPH_IRI: &str = "urn:grafr:graph:semantic";
pub const DESIRED_GRAPH_IRI: &str = "urn:grafr:graph:desired";

/// The five epistemic W3C RDF 1.1 Named Graphs used by Grafr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GraphKind {
    Ontology,
    Vocabulary,
    Actual,
    Semantic,
    Desired,
}

impl GraphKind {
    pub const ALL: [Self; 5] = [
        Self::Ontology,
        Self::Vocabulary,
        Self::Actual,
        Self::Semantic,
        Self::Desired,
    ];

    pub const fn iri(self) -> &'static str {
        match self {
            Self::Ontology => ONTOLOGY_GRAPH_IRI,
            Self::Vocabulary => VOCABULARY_GRAPH_IRI,
            Self::Actual => ACTUAL_GRAPH_IRI,
            Self::Semantic => SEMANTIC_GRAPH_IRI,
            Self::Desired => DESIRED_GRAPH_IRI,
        }
    }

    pub fn named_node(self) -> NamedNode {
        NamedNode::new_unchecked(self.iri())
    }

    pub fn from_iri(iri: &str) -> Option<Self> {
        match iri {
            ONTOLOGY_GRAPH_IRI => Some(Self::Ontology),
            VOCABULARY_GRAPH_IRI => Some(Self::Vocabulary),
            ACTUAL_GRAPH_IRI => Some(Self::Actual),
            SEMANTIC_GRAPH_IRI => Some(Self::Semantic),
            DESIRED_GRAPH_IRI => Some(Self::Desired),
            _ => None,
        }
    }
}

/// Canonically sorted standard prefix map used across Grafr's Turtle and TriG files.
pub fn canonical_prefixes() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("gr".to_string(), GR_NAMESPACE.to_string());
    map.insert("owl".to_string(), OWL_NAMESPACE.to_string());
    map.insert("prov".to_string(), PROV_NAMESPACE.to_string());
    map.insert("rdf".to_string(), RDF_NAMESPACE.to_string());
    map.insert("rdfs".to_string(), RDFS_NAMESPACE.to_string());
    map.insert("sh".to_string(), SHACL_NAMESPACE.to_string());
    map.insert("skos".to_string(), SKOS_NAMESPACE.to_string());
    map.insert("xsd".to_string(), XSD_NAMESPACE.to_string());
    map
}

/// Constructs a `gr:<local>` NamedNode in Grafr's closed core ontology namespace.
pub fn gr_node(local: &str) -> NamedNode {
    NamedNode::new(format!("{GR_NAMESPACE}{local}")).expect("valid gr:* IRI")
}

/// Normalizes a repository-relative path to forward slashes with no leading `./` or `/`.
pub fn normalize_repo_path(repo_rel_path: &str) -> String {
    grafr_kernel::iri::normalize_repo_path(repo_rel_path)
}

/// Deterministic IRI for a repository `Module`: `urn:grafr:entity:<repo_relative_path>`.
pub fn module_iri(repo_rel_path: &str) -> NamedNode {
    let norm = normalize_repo_path(repo_rel_path);
    NamedNode::new(format!("urn:grafr:entity:{norm}")).expect("valid module IRI")
}

/// Deterministic IRI for an in-repo `CodeEntity`:
/// `urn:grafr:entity:<repo_relative_path>#<qualified_symbol>`.
pub fn code_entity_iri(repo_rel_path: &str, qualified_symbol: &str) -> NamedNode {
    let norm_path = normalize_repo_path(repo_rel_path);
    let norm_sym = encode_iri_segment(qualified_symbol, false);
    NamedNode::new(format!("urn:grafr:entity:{norm_path}#{norm_sym}"))
        .expect("valid code entity IRI")
}

/// Appends a deterministic overload/trait disambiguator suffix `(disambiguator)` to a
/// qualified symbol name when `disambiguator` is present and non-empty.
pub fn disambiguated_qualified_symbol(
    qualified_symbol: &str,
    disambiguator: Option<&str>,
) -> String {
    match disambiguator.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => format!("{qualified_symbol}({d})"),
        None => qualified_symbol.to_string(),
    }
}

/// Deterministic IRI for an `ExternalSymbol`:
/// `urn:grafr:ext:<ecosystem>:<package>#<symbol>`.
pub fn external_symbol_iri(ecosystem: &str, package: &str, symbol: Option<&str>) -> NamedNode {
    let eco = encode_iri_segment(&ecosystem.trim().to_ascii_lowercase(), false);
    let pkg = encode_iri_segment(package.trim(), true);
    let raw = match symbol {
        Some(sym) if !sym.is_empty() => {
            let encoded_sym = encode_iri_segment(sym, false);
            format!("urn:grafr:ext:{eco}:{pkg}#{encoded_sym}")
        }
        _ => format!("urn:grafr:ext:{eco}:{pkg}"),
    };
    NamedNode::new(raw).expect("valid external symbol IRI")
}

/// Deterministic IRI for a SKOS `DomainConcept`: `urn:grafr:concept:<slug>`.
pub fn domain_concept_iri(slug: &str) -> NamedNode {
    let normalized = slugify(slug);
    NamedNode::new(format!("urn:grafr:concept:{normalized}")).expect("valid domain concept IRI")
}

/// Deterministic zero-blank-node IRI for a `gr:SemanticBinding` derived from
/// `(subject_entity_iri, bound_concept_iri)`.
pub fn semantic_binding_iri(subject_entity_iri: &str, bound_concept_iri: &str) -> NamedNode {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:semantic-binding:v1\0");
    hasher.update(subject_entity_iri.as_bytes());
    hasher.update(b"\0");
    hasher.update(bound_concept_iri.as_bytes());
    let hex = hasher.finalize().to_hex();
    NamedNode::new(format!("urn:grafr:binding:{}", &hex[..32])).expect("valid semantic binding IRI")
}

/// Deterministic zero-blank-node IRI for a reified `gr:StructuralRelation`.
pub fn structural_relation_iri(
    source_iri: &str,
    relation_kind: &str,
    target_iri: &str,
) -> NamedNode {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:structural-relation:v1\0");
    hasher.update(source_iri.as_bytes());
    hasher.update(b"\0");
    hasher.update(relation_kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_iri.as_bytes());
    let hex = hasher.finalize().to_hex();
    NamedNode::new(format!("urn:grafr:relation:{}", &hex[..32]))
        .expect("valid structural relation IRI")
}

/// Deterministic zero-blank-node IRI for a normalized schema or communication contract:
/// `urn:grafr:contract:<encoded_contract_key>`.
pub fn contract_iri(contract_key: &str) -> NamedNode {
    let trimmed = contract_key.trim();
    let encoded = if trimmed.is_empty() {
        "unnamed".to_string()
    } else {
        encode_iri_segment(trimmed, false)
    };
    NamedNode::new(format!("urn:grafr:contract:{encoded}")).expect("valid contract IRI")
}

/// Canonical `gr:ChangeOperation` kind slugs recognized by [`change_operation_iri`].
pub const CHANGE_OPERATION_KIND_SLUGS: [&str; 10] = [
    "require-entity",
    "require-relation",
    "forbid-relation",
    "intent-spec",
    "scope-fence",
    "require-contract",
    "forbid-entity",
    "freeze-interface",
    "require-test",
    "acceptance-criterion",
];

/// Deterministic zero-blank-node IRI for a `gr:ChangeOperation` in `urn:grafr:graph:desired`.
///
/// Supports both `v0.2.0` kinds (`"require-entity"`, `"require-relation"`, `"forbid-relation"`,
/// `"intent-spec"`) and `v0.3.0` kinds (`"scope-fence"`, `"require-contract"`, `"forbid-entity"`,
/// `"freeze-interface"`, `"require-test"`, `"acceptance-criterion"`).
pub fn change_operation_iri(operation_kind: &str, canonical_key: &str) -> NamedNode {
    let kind_slug = slugify(operation_kind);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:change-op:v1\0");
    hasher.update(kind_slug.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_key.as_bytes());
    let hex = hasher.finalize().to_hex();
    NamedNode::new(format!("urn:grafr:plan:{kind_slug}:{}", &hex[..24]))
        .expect("valid change operation IRI")
}

/// Computes the deterministic `.grafr/semantic/<shard>.trig` shard stem for a subject
/// `CodeEntity` IRI based on its top-level repository directory.
///
/// Entities in root-level files (without a directory separator) map to `"root"`.
pub fn semantic_shard_for_entity_iri(entity_iri: &str) -> String {
    grafr_kernel::iri::semantic_shard_for_entity_iri(entity_iri)
}

fn slugify(input: &str) -> String {
    grafr_kernel::iri::slugify(input)
}

fn encode_iri_segment(input: &str, allow_slash: bool) -> String {
    grafr_kernel::iri::encode_iri_segment(input, allow_slash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_and_v03_change_operation_iris_are_deterministic_and_blank_node_free() {
        let c1 = contract_iri("http:POST:/api/v1/orders");
        let c2 = contract_iri("  http:POST:/api/v1/orders  ");
        assert_eq!(c1, c2);
        assert!(c1.as_str().starts_with("urn:grafr:contract:http:POST:"));
        assert_eq!(contract_iri("   ").as_str(), "urn:grafr:contract:unnamed");

        for kind in [
            "scope-fence",
            "require-contract",
            "forbid-entity",
            "freeze-interface",
            "require-test",
            "acceptance-criterion",
        ] {
            let iri_a = change_operation_iri(kind, "billing::orders");
            let iri_b = change_operation_iri(kind, "billing::orders");
            assert_eq!(iri_a, iri_b);
            assert!(
                iri_a
                    .as_str()
                    .starts_with(&format!("urn:grafr:plan:{kind}:")),
                "unexpected IRI for {kind}: {iri_a}"
            );
        }
    }
}

#![forbid(unsafe_code)]
//! Zero-FFI, formally verified decision kernel for Grafr.
//!
//! Houses pure security boundaries, SPARQL guard policy, path containment, IRI normalization,
//! canonical RDF ordering, 3-way set-merge algebra, governance integrity rules, curation
//! protection, and Change Plan gate logic. All production crates delegate policy decisions here
//! so Kani bounded model checks, explicit-state protocol models, and property tests verify the
//! exact code shipped in production.

pub mod curation;
pub mod enrichment_guard;
pub mod governance;
pub mod http_guard;
pub mod iri;
pub mod merge;
pub mod path_guard;
pub mod plan_draft;
pub mod rdf_order;
pub mod redaction;
pub mod scope_fence;
pub mod sparql_guard;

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

pub const ENTITY_IRI_PREFIX: &str = "urn:grafr:entity:";
pub const REALIZED_BY_IRI: &str = "https://grafr.dev/ontology/core#realizedBy";

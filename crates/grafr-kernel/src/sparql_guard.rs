//! Epistemic Named Graph classification and SPARQL Update guard policy.

use core::fmt;

use crate::{
    ACTUAL_GRAPH_IRI, DESIRED_GRAPH_IRI, ONTOLOGY_GRAPH_IRI, SEMANTIC_GRAPH_IRI,
    VOCABULARY_GRAPH_IRI,
};

/// The five epistemic W3C RDF 1.1 Named Graphs used by Grafr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EpistemicGraph {
    Ontology,
    Vocabulary,
    Actual,
    Semantic,
    Desired,
}

impl EpistemicGraph {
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

    /// Only `vocabulary`, `semantic`, and `desired` may be mutated by SPARQL updates;
    /// `ontology` and `actual` are strictly protected.
    pub const fn is_mutable(self) -> bool {
        matches!(self, Self::Vocabulary | Self::Semantic | Self::Desired)
    }
}

/// Abstract graph target of a parsed SPARQL Update write operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateWriteTarget<'a> {
    DefaultGraph,
    AllGraphs,
    NamedGraphs,
    DynamicVariable,
    NamedIri(&'a str),
}

/// Summary of one parsed SPARQL Update write operation checked by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateOperationSummary<'a> {
    pub target: UpdateWriteTarget<'a>,
    pub introduces_blank_node: bool,
}

/// Policy rejection produced by SPARQL Update validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SparqlGuardViolation {
    ProtectedGraph(String),
    BlankNodeForbidden,
}

impl fmt::Display for SparqlGuardViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtectedGraph(target) => {
                write!(
                    f,
                    "mutation of protected graph target is forbidden: {target}"
                )
            }
            Self::BlankNodeForbidden => {
                write!(f, "blank nodes are forbidden in SPARQL update mutations")
            }
        }
    }
}

impl std::error::Error for SparqlGuardViolation {}

/// Validates that a SPARQL Update write target names one of the mutable epistemic graphs.
pub fn validate_update_target(
    target: UpdateWriteTarget<'_>,
) -> Result<EpistemicGraph, SparqlGuardViolation> {
    match target {
        UpdateWriteTarget::DefaultGraph => Err(SparqlGuardViolation::ProtectedGraph(
            "default (unnamed) graph".to_string(),
        )),
        UpdateWriteTarget::AllGraphs => Err(SparqlGuardViolation::ProtectedGraph(
            "ALL graphs".to_string(),
        )),
        UpdateWriteTarget::NamedGraphs => Err(SparqlGuardViolation::ProtectedGraph(
            "NAMED graphs".to_string(),
        )),
        UpdateWriteTarget::DynamicVariable => Err(SparqlGuardViolation::ProtectedGraph(
            "dynamic graph variable".to_string(),
        )),
        UpdateWriteTarget::NamedIri(iri) => match EpistemicGraph::from_iri(iri) {
            Some(graph) if graph.is_mutable() => Ok(graph),
            Some(_) | None => Err(SparqlGuardViolation::ProtectedGraph(iri.to_string())),
        },
    }
}

/// Validates a sequence of SPARQL Update write operations against epistemic protection and
/// the zero-blank-node invariant.
pub fn validate_update_operations(
    ops: &[UpdateOperationSummary<'_>],
) -> Result<(), SparqlGuardViolation> {
    for op in ops {
        validate_update_target(op.target)?;
        if op.introduces_blank_node {
            return Err(SparqlGuardViolation::BlankNodeForbidden);
        }
    }
    Ok(())
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn symbolic_target<'a>(variant: u8, iri_idx: usize) -> UpdateWriteTarget<'a> {
        const CANDIDATE_IRIS: [&str; 8] = [
            ONTOLOGY_GRAPH_IRI,
            VOCABULARY_GRAPH_IRI,
            ACTUAL_GRAPH_IRI,
            SEMANTIC_GRAPH_IRI,
            DESIRED_GRAPH_IRI,
            "urn:grafr:graph:foreign",
            "",
            "urn:grafr:graph:semantic ",
        ];
        match variant {
            0 => UpdateWriteTarget::DefaultGraph,
            1 => UpdateWriteTarget::AllGraphs,
            2 => UpdateWriteTarget::NamedGraphs,
            3 => UpdateWriteTarget::DynamicVariable,
            _ => UpdateWriteTarget::NamedIri(CANDIDATE_IRIS[iri_idx]),
        }
    }

    fn is_target_allowed(target: UpdateWriteTarget<'_>) -> bool {
        match target {
            UpdateWriteTarget::NamedIri(iri) => matches!(
                EpistemicGraph::from_iri(iri),
                Some(
                    EpistemicGraph::Vocabulary | EpistemicGraph::Semantic | EpistemicGraph::Desired
                )
            ),
            UpdateWriteTarget::DefaultGraph
            | UpdateWriteTarget::AllGraphs
            | UpdateWriteTarget::NamedGraphs
            | UpdateWriteTarget::DynamicVariable => false,
        }
    }

    #[kani::proof]
    #[kani::unwind(30)]
    fn verify_graph_classification_bijective_and_mutability_exact() {
        let i: usize = kani::any();
        let j: usize = kani::any();
        kani::assume(i < EpistemicGraph::ALL.len() && j < EpistemicGraph::ALL.len());

        let g1 = EpistemicGraph::ALL[i];
        let g2 = EpistemicGraph::ALL[j];

        assert_eq!(EpistemicGraph::from_iri(g1.iri()), Some(g1));
        assert_eq!(g1.iri() == g2.iri(), g1 == g2);
        assert_eq!(
            g1.is_mutable(),
            matches!(
                g1,
                EpistemicGraph::Vocabulary | EpistemicGraph::Semantic | EpistemicGraph::Desired
            )
        );
        assert_eq!(EpistemicGraph::from_iri("urn:grafr:graph:unknown"), None);
        assert_eq!(EpistemicGraph::from_iri(""), None);
    }

    #[kani::proof]
    #[kani::unwind(30)]
    fn verify_update_operations_block_all_protected_wildcard_and_blank_nodes() {
        let v1: u8 = kani::any();
        let v2: u8 = kani::any();
        let iri1: usize = kani::any();
        let iri2: usize = kani::any();
        kani::assume(v1 < 5 && v2 < 5 && iri1 < 8 && iri2 < 8);

        let op1 = UpdateOperationSummary {
            target: symbolic_target(v1, iri1),
            introduces_blank_node: kani::any(),
        };
        let op2 = UpdateOperationSummary {
            target: symbolic_target(v2, iri2),
            introduces_blank_node: kani::any(),
        };

        let expected_ok = is_target_allowed(op1.target)
            && !op1.introduces_blank_node
            && is_target_allowed(op2.target)
            && !op2.introduces_blank_node;

        assert_eq!(validate_update_operations(&[op1, op2]).is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_round_trip_and_mutability() {
        for graph in EpistemicGraph::ALL {
            assert_eq!(EpistemicGraph::from_iri(graph.iri()), Some(graph));
        }
        assert!(!EpistemicGraph::Ontology.is_mutable());
        assert!(!EpistemicGraph::Actual.is_mutable());
        assert!(EpistemicGraph::Vocabulary.is_mutable());
        assert!(EpistemicGraph::Semantic.is_mutable());
        assert!(EpistemicGraph::Desired.is_mutable());
        assert_eq!(EpistemicGraph::from_iri("urn:grafr:graph:other"), None);
    }

    #[test]
    fn update_guard_enforces_mutable_graphs_and_zero_blank_nodes() {
        assert_eq!(
            validate_update_target(UpdateWriteTarget::NamedIri(SEMANTIC_GRAPH_IRI)),
            Ok(EpistemicGraph::Semantic)
        );
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::NamedIri(ONTOLOGY_GRAPH_IRI)),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::NamedIri(ACTUAL_GRAPH_IRI)),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::DefaultGraph),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::AllGraphs),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::NamedGraphs),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));
        assert!(matches!(
            validate_update_target(UpdateWriteTarget::DynamicVariable),
            Err(SparqlGuardViolation::ProtectedGraph(_))
        ));

        let bnode_op = UpdateOperationSummary {
            target: UpdateWriteTarget::NamedIri(DESIRED_GRAPH_IRI),
            introduces_blank_node: true,
        };
        assert_eq!(
            validate_update_operations(&[bnode_op]),
            Err(SparqlGuardViolation::BlankNodeForbidden)
        );
    }
}

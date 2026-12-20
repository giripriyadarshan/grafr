//! Total canonical ordering for W3C RDF 1.1 terms, predicates, subjects, graph names, and quads.
//!
//! Guarantees deterministic Git diffs across platforms and enforces the invariant that `rdf:type`
//! always sorts strictly first among predicates for a given `(graph, subject)`.

use std::cmp::Ordering;

use crate::RDF_TYPE_IRI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphNameOrder<'a> {
    DefaultGraph,
    NamedNode(&'a str),
    BlankNode(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectOrder<'a> {
    NamedNode(&'a str),
    BlankNode(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermOrder<'a> {
    NamedNode(&'a str),
    Literal {
        value: &'a str,
        language: Option<&'a str>,
        datatype: &'a str,
    },
    BlankNode(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuadOrder<'a> {
    pub graph: GraphNameOrder<'a>,
    pub subject: SubjectOrder<'a>,
    pub predicate: &'a str,
    pub object: TermOrder<'a>,
}

fn cmp_predicate_with_type_flag(a_is_type: bool, b_is_type: bool, lex_cmp: Ordering) -> Ordering {
    match (a_is_type, b_is_type) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => lex_cmp,
    }
}

/// Orders predicate IRIs with `rdf:type` strictly minimal, otherwise lexicographical.
pub fn cmp_predicate_iri(a: &str, b: &str) -> Ordering {
    cmp_predicate_with_type_flag(a == RDF_TYPE_IRI, b == RDF_TYPE_IRI, a.cmp(b))
}

/// Orders graph names: `DefaultGraph < NamedNode < BlankNode`.
pub fn cmp_graph_name_order(a: &GraphNameOrder<'_>, b: &GraphNameOrder<'_>) -> Ordering {
    match (a, b) {
        (GraphNameOrder::DefaultGraph, GraphNameOrder::DefaultGraph) => Ordering::Equal,
        (GraphNameOrder::DefaultGraph, _) => Ordering::Less,
        (_, GraphNameOrder::DefaultGraph) => Ordering::Greater,
        (GraphNameOrder::NamedNode(na), GraphNameOrder::NamedNode(nb)) => na.cmp(nb),
        (GraphNameOrder::NamedNode(_), GraphNameOrder::BlankNode(_)) => Ordering::Less,
        (GraphNameOrder::BlankNode(_), GraphNameOrder::NamedNode(_)) => Ordering::Greater,
        (GraphNameOrder::BlankNode(ba), GraphNameOrder::BlankNode(bb)) => ba.cmp(bb),
    }
}

/// Orders RDF subjects: `NamedNode < BlankNode`.
pub fn cmp_subject_order(a: &SubjectOrder<'_>, b: &SubjectOrder<'_>) -> Ordering {
    match (a, b) {
        (SubjectOrder::NamedNode(na), SubjectOrder::NamedNode(nb)) => na.cmp(nb),
        (SubjectOrder::NamedNode(_), SubjectOrder::BlankNode(_)) => Ordering::Less,
        (SubjectOrder::BlankNode(_), SubjectOrder::NamedNode(_)) => Ordering::Greater,
        (SubjectOrder::BlankNode(ba), SubjectOrder::BlankNode(bb)) => ba.cmp(bb),
    }
}

/// Orders RDF terms: `NamedNode < Literal(value, language.unwrap_or(""), datatype) < BlankNode`.
pub fn cmp_term_order(a: &TermOrder<'_>, b: &TermOrder<'_>) -> Ordering {
    match (a, b) {
        (TermOrder::NamedNode(na), TermOrder::NamedNode(nb)) => na.cmp(nb),
        (TermOrder::NamedNode(_), _) => Ordering::Less,
        (_, TermOrder::NamedNode(_)) => Ordering::Greater,
        (
            TermOrder::Literal {
                value: va,
                language: la,
                datatype: da,
            },
            TermOrder::Literal {
                value: vb,
                language: lb,
                datatype: db,
            },
        ) => va
            .cmp(vb)
            .then_with(|| la.unwrap_or("").cmp(lb.unwrap_or("")))
            .then_with(|| da.cmp(db)),
        (TermOrder::Literal { .. }, _) => Ordering::Less,
        (_, TermOrder::Literal { .. }) => Ordering::Greater,
        (TermOrder::BlankNode(ba), TermOrder::BlankNode(bb)) => ba.cmp(bb),
    }
}

fn cmp_quad_order_with_predicate_cmp(
    a: &QuadOrder<'_>,
    b: &QuadOrder<'_>,
    pred_cmp: impl Fn(&str, &str) -> Ordering,
) -> Ordering {
    cmp_graph_name_order(&a.graph, &b.graph)
        .then_with(|| cmp_subject_order(&a.subject, &b.subject))
        .then_with(|| pred_cmp(a.predicate, b.predicate))
        .then_with(|| cmp_term_order(&a.object, &b.object))
}

/// Orders RDF quads lexicographically by `(graph, subject, predicate, object)`.
pub fn cmp_quad_order(a: &QuadOrder<'_>, b: &QuadOrder<'_>) -> Ordering {
    cmp_quad_order_with_predicate_cmp(a, b, cmp_predicate_iri)
}

/// Returns `true` if any quad position that can carry a blank node is blank.
pub const fn contains_blank_node(
    graph_is_blank: bool,
    subject_is_blank: bool,
    object_is_blank: bool,
) -> bool {
    graph_is_blank || subject_is_blank || object_is_blank
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    const SENTINEL_TYPE: &str = "T";

    fn cmp_pred_model(a: &str, b: &str) -> Ordering {
        cmp_predicate_with_type_flag(a == SENTINEL_TYPE, b == SENTINEL_TYPE, a.cmp(b))
    }

    fn any_ordered_str() -> &'static str {
        let tag: u8 = kani::any();
        kani::assume(tag < 4);
        match tag {
            0 => "",
            1 => "a",
            2 => "aa",
            _ => "b",
        }
    }

    fn any_quad_str() -> &'static str {
        if kani::any() { "a" } else { "b" }
    }

    fn any_predicate_model() -> &'static str {
        if kani::any() {
            SENTINEL_TYPE
        } else {
            any_ordered_str()
        }
    }

    fn any_quad_predicate_model() -> &'static str {
        if kani::any() {
            SENTINEL_TYPE
        } else {
            any_quad_str()
        }
    }

    fn any_graph_name() -> GraphNameOrder<'static> {
        let tag: u8 = kani::any();
        kani::assume(tag < 3);
        match tag {
            0 => GraphNameOrder::DefaultGraph,
            1 => GraphNameOrder::NamedNode(any_quad_str()),
            _ => GraphNameOrder::BlankNode(any_quad_str()),
        }
    }

    fn any_subject() -> SubjectOrder<'static> {
        if kani::any() {
            SubjectOrder::NamedNode(any_quad_str())
        } else {
            SubjectOrder::BlankNode(any_quad_str())
        }
    }

    fn any_term_with(pick_str: fn() -> &'static str) -> TermOrder<'static> {
        let tag: u8 = kani::any();
        kani::assume(tag < 3);
        match tag {
            0 => TermOrder::NamedNode(pick_str()),
            1 => {
                let language = if kani::any() { Some(pick_str()) } else { None };
                TermOrder::Literal {
                    value: pick_str(),
                    language,
                    datatype: pick_str(),
                }
            }
            _ => TermOrder::BlankNode(pick_str()),
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn verify_predicate_and_term_total_order_axioms() {
        let p0 = any_predicate_model();
        let p1 = any_predicate_model();
        let p2 = any_predicate_model();

        let cp00 = cmp_pred_model(p0, p0);
        let cp01 = cmp_pred_model(p0, p1);
        let cp10 = cmp_pred_model(p1, p0);
        let cp12 = cmp_pred_model(p1, p2);
        let cp02 = cmp_pred_model(p0, p2);
        let cp_type_0 = cmp_pred_model(SENTINEL_TYPE, p0);
        let cp_0_type = cmp_pred_model(p0, SENTINEL_TYPE);

        // Predicate reflexivity, antisymmetry, transitivity, and rdf:type minimality.
        assert_eq!(cp00, Ordering::Equal);
        assert_eq!(cp01, cp10.reverse());
        if cp01 != Ordering::Greater && cp12 != Ordering::Greater {
            assert_ne!(cp02, Ordering::Greater);
        }
        if cp01 == Ordering::Less && cp12 == Ordering::Less {
            assert_eq!(cp02, Ordering::Less);
        }
        assert_ne!(cp_type_0, Ordering::Greater);
        if p0 != SENTINEL_TYPE {
            assert_eq!(cp_type_0, Ordering::Less);
            assert_eq!(cp_0_type, Ordering::Greater);
        }

        // Term reflexivity, antisymmetry, and transitivity.
        let t0 = any_term_with(any_ordered_str);
        let t1 = any_term_with(any_ordered_str);
        let t2 = any_term_with(any_ordered_str);

        let ct00 = cmp_term_order(&t0, &t0);
        let ct01 = cmp_term_order(&t0, &t1);
        let ct10 = cmp_term_order(&t1, &t0);
        let ct12 = cmp_term_order(&t1, &t2);
        let ct02 = cmp_term_order(&t0, &t2);

        assert_eq!(ct00, Ordering::Equal);
        assert_eq!(ct01, ct10.reverse());
        if ct01 != Ordering::Greater && ct12 != Ordering::Greater {
            assert_ne!(ct02, Ordering::Greater);
        }
        if ct01 == Ordering::Less && ct12 == Ordering::Less {
            assert_eq!(ct02, Ordering::Less);
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn verify_quad_total_order_axioms() {
        let q0 = QuadOrder {
            graph: any_graph_name(),
            subject: any_subject(),
            predicate: any_quad_predicate_model(),
            object: any_term_with(any_quad_str),
        };
        let q1 = QuadOrder {
            graph: any_graph_name(),
            subject: any_subject(),
            predicate: any_quad_predicate_model(),
            object: any_term_with(any_quad_str),
        };
        let q2 = QuadOrder {
            graph: any_graph_name(),
            subject: any_subject(),
            predicate: any_quad_predicate_model(),
            object: any_term_with(any_quad_str),
        };

        let c00 = cmp_quad_order_with_predicate_cmp(&q0, &q0, cmp_pred_model);
        let c01 = cmp_quad_order_with_predicate_cmp(&q0, &q1, cmp_pred_model);
        let c10 = cmp_quad_order_with_predicate_cmp(&q1, &q0, cmp_pred_model);
        let c12 = cmp_quad_order_with_predicate_cmp(&q1, &q2, cmp_pred_model);
        let c02 = cmp_quad_order_with_predicate_cmp(&q0, &q2, cmp_pred_model);

        assert_eq!(c00, Ordering::Equal);
        assert_eq!(c01, c10.reverse());
        if c01 != Ordering::Greater && c12 != Ordering::Greater {
            assert_ne!(c02, Ordering::Greater);
        }
        if c01 == Ordering::Less && c12 == Ordering::Less {
            assert_eq!(c02, Ordering::Less);
        }

        // rdf:type minimizes predicate component when graph and subject match.
        let mut q0_type = q0;
        q0_type.predicate = SENTINEL_TYPE;
        if q0.predicate != SENTINEL_TYPE {
            assert_eq!(
                cmp_quad_order_with_predicate_cmp(&q0_type, &q0, cmp_pred_model),
                Ordering::Less
            );
        }

        // Blank node detector is exact disjunction.
        let gb: bool = kani::any();
        let sb: bool = kani::any();
        let ob: bool = kani::any();
        assert_eq!(contains_blank_node(gb, sb, ob), gb || sb || ob);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predicate_ordering_puts_rdf_type_first() {
        assert_eq!(
            cmp_predicate_iri(RDF_TYPE_IRI, "http://a.example/p"),
            Ordering::Less
        );
        assert_eq!(
            cmp_predicate_iri("http://a.example/p", RDF_TYPE_IRI),
            Ordering::Greater
        );
        assert_eq!(
            cmp_predicate_iri(RDF_TYPE_IRI, RDF_TYPE_IRI),
            Ordering::Equal
        );
        assert_eq!(cmp_predicate_iri("a", "b"), Ordering::Less);
    }

    #[test]
    fn graph_subject_term_and_quad_order_match_canonical_hierarchy() {
        let mut graphs = [
            GraphNameOrder::BlankNode("b0"),
            GraphNameOrder::NamedNode("urn:a"),
            GraphNameOrder::DefaultGraph,
        ];
        graphs.sort_by(cmp_graph_name_order);
        assert_eq!(
            graphs,
            [
                GraphNameOrder::DefaultGraph,
                GraphNameOrder::NamedNode("urn:a"),
                GraphNameOrder::BlankNode("b0"),
            ]
        );

        assert_eq!(
            cmp_subject_order(
                &SubjectOrder::NamedNode("urn:z"),
                &SubjectOrder::BlankNode("a")
            ),
            Ordering::Less
        );

        let mut terms = [
            TermOrder::BlankNode("b"),
            TermOrder::Literal {
                value: "v",
                language: Some("en"),
                datatype: "dt",
            },
            TermOrder::Literal {
                value: "v",
                language: None,
                datatype: "dt",
            },
            TermOrder::NamedNode("urn:z"),
        ];
        terms.sort_by(cmp_term_order);
        assert_eq!(
            terms,
            [
                TermOrder::NamedNode("urn:z"),
                TermOrder::Literal {
                    value: "v",
                    language: None,
                    datatype: "dt",
                },
                TermOrder::Literal {
                    value: "v",
                    language: Some("en"),
                    datatype: "dt",
                },
                TermOrder::BlankNode("b"),
            ]
        );

        let q_type = QuadOrder {
            graph: GraphNameOrder::NamedNode("urn:g"),
            subject: SubjectOrder::NamedNode("urn:s"),
            predicate: RDF_TYPE_IRI,
            object: TermOrder::NamedNode("urn:c"),
        };
        let q_other = QuadOrder {
            predicate: "http://a.example/p",
            ..q_type
        };
        assert_eq!(cmp_quad_order(&q_type, &q_other), Ordering::Less);
        assert!(!contains_blank_node(false, false, false));
        assert!(contains_blank_node(true, false, false));
        assert!(contains_blank_node(false, true, false));
        assert!(contains_blank_node(false, false, true));
    }
}

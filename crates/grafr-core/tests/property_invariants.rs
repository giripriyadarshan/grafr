//! Property-based invariant suites verifying `grafr-core` + `grafr-kernel` boundaries
//! against real `oxttl` serialization, real 3-way RDF merging, real `spargebra` parsing,
//! and kernel HTTP/IRI policy guards.

use std::collections::BTreeMap;

use grafr_core::iri::{
    ACTUAL_GRAPH_IRI, DESIRED_GRAPH_IRI, GR_NAMESPACE, GraphKind, ONTOLOGY_GRAPH_IRI, RDF_TYPE_IRI,
    SEMANTIC_GRAPH_IRI, SKOS_NAMESPACE, VOCABULARY_GRAPH_IRI, canonical_prefixes,
    change_operation_iri, code_entity_iri, domain_concept_iri, external_symbol_iri, module_iri,
    normalize_repo_path, semantic_binding_iri, semantic_shard_for_entity_iri,
    structural_relation_iri,
};
use grafr_core::merge_driver::{MergeDocumentFormat, MergeDriverError, merge_rdf_strings};
use grafr_core::rdf::{
    RdfError, cmp_quads, cmp_triples, parse_canonical_trig, parse_canonical_turtle,
    serialize_canonical_trig, serialize_canonical_turtle,
};
use grafr_core::store::{StoreError, validate_sparql_update_static};
use grafr_kernel::http_guard::{
    is_allowed_loopback_host_headers, is_allowed_loopback_origin_headers, parse_exact_port,
};
use oxrdf::{GraphName, Literal, NamedNode, Quad, Term, Triple};
use proptest::prelude::*;

fn safe_ident() -> impl Strategy<Value = String> {
    "[a-z0-9][a-z0-9_-]{0,10}"
}

fn safe_repo_path() -> impl Strategy<Value = String> {
    prop::collection::vec(safe_ident(), 1..=4).prop_map(|segs| segs.join("/"))
}

fn arb_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        safe_ident().prop_map(|id| Term::NamedNode(
            NamedNode::new(format!("urn:grafr:concept:{id}")).expect("valid IRI")
        )),
        "[a-zA-Z0-9 _.:/\\-]{0,20}".prop_map(|v| Term::Literal(Literal::new_simple_literal(v))),
        (
            "[a-zA-Z0-9 _-]{0,16}",
            prop_oneof![Just("en"), Just("fr"), Just("de")]
        )
            .prop_map(|(v, lang)| Term::Literal(
                Literal::new_language_tagged_literal(v, lang).expect("valid lang tag")
            )),
        (0i64..1000).prop_map(|n| Term::Literal(Literal::from(n))),
    ]
}

fn arb_triple() -> impl Strategy<Value = Triple> {
    let pred_strat = prop_oneof![
        Just(NamedNode::new_unchecked(RDF_TYPE_IRI)),
        Just(NamedNode::new_unchecked(format!(
            "{GR_NAMESPACE}realizedBy"
        ))),
        Just(NamedNode::new_unchecked(format!(
            "{GR_NAMESPACE}boundConcept"
        ))),
        Just(NamedNode::new_unchecked(format!(
            "{SKOS_NAMESPACE}prefLabel"
        ))),
        safe_ident().prop_map(|p| NamedNode::new(format!("https://example.org/p/{p}")).unwrap()),
    ];
    (safe_repo_path(), safe_ident(), pred_strat, arb_term())
        .prop_map(|(path, sym, pred, obj)| Triple::new(code_entity_iri(&path, &sym), pred, obj))
}

fn arb_quad() -> impl Strategy<Value = Quad> {
    let graph_strat = prop::sample::select(GraphKind::ALL.to_vec());
    (graph_strat, arb_triple())
        .prop_map(|(kind, t)| Quad::new(t.subject, t.predicate, t.object, kind.named_node()))
}

fn permute<T: Clone>(items: &[T], seed: usize) -> Vec<T> {
    let mut out = items.to_vec();
    let n = out.len();
    if n <= 1 {
        return out;
    }
    let mut state = seed.wrapping_add(0x9e37_79b9);
    for i in (1..n).rev() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let j = state % (i + 1);
        out.swap(i, j);
    }
    out
}

fn assert_safe_shard(shard: &str) {
    assert!(!shard.is_empty());
    assert_ne!(shard, ".");
    assert_ne!(shard, "..");
    assert!(!shard.contains(".."));
    assert!(!shard.contains('/'));
    assert!(!shard.contains('\\'));
    assert!(!shard.contains('\0'));
    assert!(!shard.starts_with('.'));
    assert!(
        shard
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    );
}

fn functional_slot_counts(triples: &[Triple]) -> BTreeMap<(String, String, Option<String>), usize> {
    let realized_by = format!("{GR_NAMESPACE}realizedBy");
    let bound_concept = format!("{GR_NAMESPACE}boundConcept");
    let pref_label = format!("{SKOS_NAMESPACE}prefLabel");
    let mut counts = BTreeMap::new();
    for t in triples {
        let pred = t.predicate.as_str();
        let lang = if pred == pref_label {
            Some(match &t.object {
                Term::Literal(lit) => lit.language().unwrap_or("").to_ascii_lowercase(),
                _ => String::new(),
            })
        } else if pred == realized_by || pred == bound_concept {
            None
        } else {
            continue;
        };
        *counts
            .entry((t.subject.to_string(), pred.to_string(), lang))
            .or_insert(0) += 1;
    }
    counts
}

fn subset_from_mask<T: Clone>(universe: &[T], mask: u64) -> Vec<T> {
    universe
        .iter()
        .enumerate()
        .filter(|(i, _)| (mask & (1u64 << i)) != 0)
        .map(|(_, item)| item.clone())
        .collect()
}

proptest! {
    #[test]
    fn prop_iri_constructors_never_panic_and_shard_never_traverses(
        raw_path in ".{0,48}",
        raw_sym in ".{0,32}",
        raw_eco in ".{0,16}",
        raw_pkg in ".{0,32}",
        opt_ext_sym in prop::option::of(".{0,24}"),
        raw_slug in ".{0,32}",
    ) {
        let norm = normalize_repo_path(&raw_path);
        prop_assert!(!norm.starts_with('/'));
        prop_assert!(!norm.starts_with("./"));
        prop_assert!(!norm.ends_with('/'));
        prop_assert!(!norm.contains('\\'));

        let m_iri = module_iri(&raw_path);
        let e_iri = code_entity_iri(&raw_path, &raw_sym);
        let ext_iri = external_symbol_iri(&raw_eco, &raw_pkg, opt_ext_sym.as_deref());
        let c_iri = domain_concept_iri(&raw_slug);
        let b_iri = semantic_binding_iri(e_iri.as_str(), c_iri.as_str());
        let r_iri = structural_relation_iri(e_iri.as_str(), "calls", ext_iri.as_str());
        let p_iri = change_operation_iri("forbid-relation", e_iri.as_str());

        prop_assert!(m_iri.as_str().starts_with("urn:grafr:entity:"));
        prop_assert!(e_iri.as_str().starts_with("urn:grafr:entity:"));
        prop_assert!(ext_iri.as_str().starts_with("urn:grafr:ext:"));
        prop_assert!(c_iri.as_str().starts_with("urn:grafr:concept:"));
        prop_assert!(b_iri.as_str().starts_with("urn:grafr:binding:"));
        prop_assert!(r_iri.as_str().starts_with("urn:grafr:relation:"));
        prop_assert!(p_iri.as_str().starts_with("urn:grafr:plan:"));

        assert_safe_shard(&semantic_shard_for_entity_iri(e_iri.as_str()));
        assert_safe_shard(&semantic_shard_for_entity_iri(&format!("urn:grafr:entity:{raw_path}")));
        assert_safe_shard(&semantic_shard_for_entity_iri(&format!("urn:grafr:entity:../{raw_path}#x")));
    }

    #[test]
    fn prop_canonical_turtle_and_trig_permutation_invariant_and_roundtrip(
        triples in prop::collection::vec(arb_triple(), 0..20),
        quads in prop::collection::vec(arb_quad(), 0..20),
        seed in any::<usize>(),
    ) {
        let prefixes = canonical_prefixes();

        let ttl_a = serialize_canonical_turtle(&triples, &prefixes).expect("serialize turtle A");
        let permuted_triples = permute(&triples, seed);
        let ttl_b = serialize_canonical_turtle(&permuted_triples, &prefixes).expect("serialize turtle B");
        prop_assert_eq!(&ttl_a, &ttl_b);

        let mut expected_triples = triples;
        expected_triples.sort_by(cmp_triples);
        expected_triples.dedup();
        let parsed_triples = parse_canonical_turtle(&ttl_a, "proptest.ttl").expect("parse turtle");
        prop_assert_eq!(parsed_triples, expected_triples);

        let trig_a = serialize_canonical_trig(&quads, &prefixes).expect("serialize trig A");
        let permuted_quads = permute(&quads, seed ^ 0x55aa_55aa);
        let trig_b = serialize_canonical_trig(&permuted_quads, &prefixes).expect("serialize trig B");
        prop_assert_eq!(&trig_a, &trig_b);

        let mut expected_quads = quads;
        expected_quads.sort_by(cmp_quads);
        expected_quads.dedup();
        let parsed_quads = parse_canonical_trig(&trig_a, "proptest.trig").expect("parse trig");
        prop_assert_eq!(parsed_quads, expected_quads);
    }

    #[test]
    fn prop_merge_rdf_strings_symmetry_identity_idempotence_and_functional_safety(
        o_mask in 0u64..(1u64 << 8),
        a_mask in 0u64..(1u64 << 8),
        b_mask in 0u64..(1u64 << 8),
    ) {
        let prefixes = canonical_prefixes();
        let subj = NamedNode::new_unchecked("urn:grafr:entity:src/lib.rs#fn_a");
        let universe = vec![
            // Multi-valued predicate
            Triple::new(subj.clone(), NamedNode::new_unchecked("https://example.org/tag"), Literal::new_simple_literal("alpha")),
            Triple::new(subj.clone(), NamedNode::new_unchecked("https://example.org/tag"), Literal::new_simple_literal("beta")),
            // Unconditionally functional predicates
            Triple::new(subj.clone(), NamedNode::new_unchecked(format!("{GR_NAMESPACE}realizedBy")), NamedNode::new_unchecked("urn:grafr:entity:src/a.rs#impl1")),
            Triple::new(subj.clone(), NamedNode::new_unchecked(format!("{GR_NAMESPACE}realizedBy")), NamedNode::new_unchecked("urn:grafr:entity:src/b.rs#impl2")),
            Triple::new(subj.clone(), NamedNode::new_unchecked(format!("{GR_NAMESPACE}boundConcept")), NamedNode::new_unchecked("urn:grafr:concept:orders")),
            Triple::new(subj.clone(), NamedNode::new_unchecked(format!("{GR_NAMESPACE}boundConcept")), NamedNode::new_unchecked("urn:grafr:concept:billing")),
            // Language-scoped SKOS functional predicate
            Triple::new(subj.clone(), NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}prefLabel")), Literal::new_language_tagged_literal("Orders", "en").unwrap()),
            Triple::new(subj, NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}prefLabel")), Literal::new_language_tagged_literal("Commandes", "fr").unwrap()),
        ];

        let o = subset_from_mask(&universe, o_mask);
        let a = subset_from_mask(&universe, a_mask);
        let b = subset_from_mask(&universe, b_mask);

        let o_ttl = serialize_canonical_turtle(&o, &prefixes).unwrap();
        let a_ttl = serialize_canonical_turtle(&a, &prefixes).unwrap();
        let b_ttl = serialize_canonical_turtle(&b, &prefixes).unwrap();

        // Symmetry: merge(O, A, B) vs merge(O, B, A).
        let ab = merge_rdf_strings(&o_ttl, &a_ttl, &b_ttl, MergeDocumentFormat::Turtle, None);
        let ba = merge_rdf_strings(&o_ttl, &b_ttl, &a_ttl, MergeDocumentFormat::Turtle, None);
        match (ab, ba) {
            (Ok(res_ab), Ok(res_ba)) => {
                prop_assert_eq!(&res_ab.rendered, &res_ba.rendered);
                let parsed = parse_canonical_turtle(&res_ab.rendered, "merged.ttl").unwrap();
                for (_slot, count) in functional_slot_counts(&parsed) {
                    prop_assert!(count <= 1, "merged functional slot exceeded cardinality 1: {count}");
                }
            }
            (
                Err(MergeDriverError::SemanticConflict { conflicts: c_ab, .. }),
                Err(MergeDriverError::SemanticConflict { conflicts: c_ba, .. }),
            ) => {
                let keys_ab: Vec<_> = c_ab.iter().map(|c| &c.key).collect();
                let keys_ba: Vec<_> = c_ba.iter().map(|c| &c.key).collect();
                prop_assert_eq!(keys_ab, keys_ba);
            }
            (left, right) => {
                prop_assert!(false, "asymmetric merge outcome: left={left:?}, right={right:?}");
            }
        }

        // Identity & idempotence hold whenever branch satisfies functional cardinality <= 1.
        let a_is_functional = functional_slot_counts(&a).values().all(|&c| c <= 1);
        let b_is_functional = functional_slot_counts(&b).values().all(|&c| c <= 1);
        if a_is_functional {
            let ao = merge_rdf_strings(&o_ttl, &a_ttl, &o_ttl, MergeDocumentFormat::Turtle, None).unwrap();
            let aa = merge_rdf_strings(&o_ttl, &a_ttl, &a_ttl, MergeDocumentFormat::Turtle, None).unwrap();
            prop_assert_eq!(&ao.rendered, &a_ttl);
            prop_assert_eq!(&aa.rendered, &a_ttl);
        }
        if b_is_functional {
            let ob = merge_rdf_strings(&o_ttl, &o_ttl, &b_ttl, MergeDocumentFormat::Turtle, None).unwrap();
            prop_assert_eq!(&ob.rendered, &b_ttl);
        }

        // Sanity: TriG merge symmetry on named graph as well.
        let g = GraphName::NamedNode(NamedNode::new_unchecked(SEMANTIC_GRAPH_IRI));
        let o_trig = serialize_canonical_trig(
            &o.iter().cloned().map(|t| Quad::new(t.subject, t.predicate, t.object, g.clone())).collect::<Vec<_>>(),
            &prefixes,
        ).unwrap();
        let a_trig = serialize_canonical_trig(
            &a.iter().cloned().map(|t| Quad::new(t.subject, t.predicate, t.object, g.clone())).collect::<Vec<_>>(),
            &prefixes,
        ).unwrap();
        let b_trig = serialize_canonical_trig(
            &b.iter()
                .cloned()
                .map(|t| Quad::new(t.subject, t.predicate, t.object, g.clone()))
                .collect::<Vec<_>>(),
            &prefixes,
        )
        .unwrap();
        prop_assert_eq!(
            merge_rdf_strings(&o_trig, &a_trig, &b_trig, MergeDocumentFormat::TriG, None).is_ok(),
            merge_rdf_strings(&o_trig, &b_trig, &a_trig, MergeDocumentFormat::TriG, None).is_ok()
        );
    }

    #[test]
    fn prop_sparql_update_guard_rejects_protected_wildcard_multi_statement_and_blank_nodes(
        protected in prop_oneof![
            Just(ACTUAL_GRAPH_IRI),
            Just(ONTOLOGY_GRAPH_IRI),
            Just("urn:grafr:graph:foreign"),
        ],
        mutable in prop_oneof![
            Just(VOCABULARY_GRAPH_IRI),
            Just(SEMANTIC_GRAPH_IRI),
            Just(DESIRED_GRAPH_IRI),
        ],
        wildcard in prop_oneof![Just("ALL"), Just("NAMED"), Just("DEFAULT")],
        silent in any::<bool>(),
        op_kind in 0u8..10,
        ident in safe_ident(),
    ) {
        let silent_kw = if silent { "SILENT " } else { "" };
        let valid_prefix = format!(
            "DELETE DATA {{ GRAPH <{mutable}> {{ <urn:grafr:concept:{ident}> <urn:grafr:p> \"v\" }} }}"
        );
        prop_assert!(validate_sparql_update_static(&valid_prefix).is_ok());

        let forbidden_attack = match op_kind {
            0 => format!("{valid_prefix}; CLEAR {silent_kw}GRAPH <{protected}>"),
            1 => format!("{valid_prefix}; DROP {silent_kw}GRAPH <{protected}>"),
            2 => format!("{valid_prefix}; CREATE {silent_kw}GRAPH <{protected}>"),
            3 => format!("{valid_prefix}; LOAD {silent_kw}<http://example.org/{ident}.ttl> INTO GRAPH <{protected}>"),
            4 => format!("{valid_prefix}; CLEAR {silent_kw}{wildcard}"),
            5 => format!("{valid_prefix}; DROP {silent_kw}{wildcard}"),
            6 => format!("INSERT DATA {{ GRAPH <{protected}> {{ <urn:grafr:concept:{ident}> <urn:grafr:p> \"v\" }} }}"),
            7 => format!("MOVE {silent_kw}GRAPH <{mutable}> TO GRAPH <{protected}>"),
            8 => format!("COPY {silent_kw}GRAPH <{mutable}> TO GRAPH <{protected}>"),
            _ => format!("ADD {silent_kw}GRAPH <{mutable}> TO GRAPH <{protected}>"),
        };
        let res = validate_sparql_update_static(&forbidden_attack);
        prop_assert!(
            matches!(res, Err(StoreError::ProtectedGraphMutation(_))),
            "expected ProtectedGraphMutation for `{forbidden_attack}`, got {res:?}"
        );

        let dynamic_graph_attack = "DELETE WHERE { GRAPH ?g { ?s ?p ?o } }";
        prop_assert!(matches!(
            validate_sparql_update_static(dynamic_graph_attack),
            Err(StoreError::ProtectedGraphMutation(_))
        ));

        let bnode_insert_data = format!(
            "INSERT DATA {{ GRAPH <{mutable}> {{ <urn:grafr:concept:{ident}> <urn:grafr:p> _:b1 }} }}"
        );
        let bnode_insert_ok = matches!(
            validate_sparql_update_static(&bnode_insert_data),
            Err(StoreError::Rdf(RdfError::BlankNodeForbidden { .. }))
        );
        prop_assert!(bnode_insert_ok, "expected BlankNodeForbidden for {bnode_insert_data}");

        let bnode_modify = format!(
            "INSERT {{ GRAPH <{mutable}> {{ <urn:grafr:concept:{ident}> <urn:grafr:p> [ <urn:grafr:q> \"v\" ] }} }} WHERE {{ }}"
        );
        let bnode_modify_ok = matches!(
            validate_sparql_update_static(&bnode_modify),
            Err(StoreError::Rdf(RdfError::BlankNodeForbidden { .. }))
        );
        prop_assert!(bnode_modify_ok, "expected BlankNodeForbidden for {bnode_modify}");
    }

    #[test]
    fn prop_loopback_host_and_origin_reject_plus_port_null_and_non_loopback(
        port in 1u16..=65535,
        loopback in prop_oneof![Just("127.0.0.1"), Just("localhost"), Just("LocalHost"), Just("[::1]")],
        bad_host in prop_oneof![
            Just("evil.com"),
            Just("127.0.0.2"),
            Just("localhost.evil.com"),
            Just("127.0.0.1@evil.com"),
            Just("[::2]"),
        ],
        scheme in prop_oneof![Just("http"), Just("https")],
    ) {
        let port_str = port.to_string();
        let plus_port = format!("+{port}");
        let leading_zero_port = format!("0{port}");

        prop_assert!(parse_exact_port(&port_str, port));
        prop_assert!(!parse_exact_port(&plus_port, port));
        prop_assert!(!parse_exact_port(&leading_zero_port, port));

        let good_host = format!("{loopback}:{port}");
        let plus_host = format!("{loopback}:+{port}");
        let leading_zero_host = format!("{loopback}:0{port}");
        let evil_host = format!("{bad_host}:{port}");
        prop_assert!(is_allowed_loopback_host_headers([Some(good_host.as_str())].into_iter(), port));
        prop_assert!(!is_allowed_loopback_host_headers(
            [Some(plus_host.as_str())].into_iter(),
            port
        ));
        prop_assert!(!is_allowed_loopback_host_headers(
            [Some(leading_zero_host.as_str())].into_iter(),
            port
        ));
        prop_assert!(!is_allowed_loopback_host_headers(
            [Some(evil_host.as_str())].into_iter(),
            port
        ));
        prop_assert!(!is_allowed_loopback_host_headers(
            [Some(good_host.as_str()), Some(good_host.as_str())].into_iter(),
            port
        ));

        let good_origin = format!("{scheme}://{loopback}:{port}");
        let plus_origin = format!("{scheme}://{loopback}:+{port}");
        let evil_origin = format!("{scheme}://{bad_host}:{port}");
        let ftp_origin = format!("ftp://{loopback}:{port}");
        prop_assert!(is_allowed_loopback_origin_headers([Some(good_origin.as_str())].into_iter(), port, None));
        prop_assert!(is_allowed_loopback_origin_headers(core::iter::empty(), port, None));
        prop_assert!(!is_allowed_loopback_origin_headers([Some("null")].into_iter(), port, None));
        prop_assert!(!is_allowed_loopback_origin_headers([Some("NULL")].into_iter(), port, None));
        prop_assert!(!is_allowed_loopback_origin_headers(
            [Some(plus_origin.as_str())].into_iter(),
            port,
            None
        ));
        prop_assert!(!is_allowed_loopback_origin_headers(
            [Some(evil_origin.as_str())].into_iter(),
            port,
            None
        ));
        prop_assert!(!is_allowed_loopback_origin_headers(
            [Some(ftp_origin.as_str())].into_iter(),
            port,
            None
        ));
    }
}

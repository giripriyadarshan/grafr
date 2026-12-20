//! Property-based invariants for `grafr-semantic` curation protection and interface fingerprinting.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
use grafr_core::iri::{
    GR_NAMESPACE, RDF_TYPE_IRI, RDFS_NAMESPACE, SKOS_NAMESPACE, domain_concept_iri, gr_node,
    semantic_binding_iri,
};
use grafr_extract::compute_interface_fingerprint;
use grafr_semantic::enrich::{apply_inferred_proposals_to_triples, normalize_concept_ref};
use oxrdf::{Literal, NamedNode, Term, Triple};
use proptest::prelude::*;

const MAX_CONCEPTS: usize = 8;
const MAX_ENTITIES: usize = 8;

fn concept_slug(idx: usize) -> String {
    format!("concept-{idx}")
}

fn entity_iri(idx: usize) -> String {
    format!("urn:grafr:entity:src/mod_{idx}.rs#sym_{idx}")
}

fn curation_literal(is_curated: bool, variant: u8) -> &'static str {
    match (is_curated, variant % 3) {
        (true, 0) => "curated",
        (true, 1) => "CURATED",
        (true, _) => " curated ",
        (false, 0) => "inferred",
        (false, 1) => "INFERRED",
        (false, _) => " inferred ",
    }
}

#[derive(Debug, Clone)]
struct ConceptSeed {
    is_curated: bool,
    state_variant: u8,
    has_conflicting_inferred_state: bool,
    label: String,
    alt_label: Option<String>,
    definition: Option<String>,
    extra_note: Option<String>,
}

#[derive(Debug, Clone)]
struct BindingSeed {
    entity_idx: usize,
    concept_idx: usize,
    is_curated: bool,
    state_variant: u8,
    has_conflicting_inferred_state: bool,
    fingerprint: String,
    rationale: Option<String>,
}

#[derive(Debug, Clone)]
struct EnrichmentCase {
    concepts: Vec<ConceptSeed>,
    bindings: Vec<BindingSeed>,
    proposed_concepts: Vec<(usize, String, Option<String>)>,
    proposed_bindings: Vec<(usize, usize, Option<String>)>,
}

fn enrichment_case_strategy() -> impl Strategy<Value = EnrichmentCase> {
    (
        prop::collection::vec(
            (
                any::<bool>(),
                any::<u8>(),
                any::<bool>(),
                "[a-zA-Z][a-zA-Z0-9 ]{0,16}",
                prop::option::of("[a-zA-Z][a-zA-Z0-9 ]{0,12}"),
                prop::option::of("[a-zA-Z0-9 .,]{1,24}"),
                prop::option::of("[a-zA-Z0-9 .,]{1,16}"),
            ),
            1..=MAX_CONCEPTS,
        ),
        prop::collection::vec(
            (
                0..MAX_ENTITIES,
                0..MAX_CONCEPTS,
                any::<bool>(),
                any::<u8>(),
                any::<bool>(),
                "[0-9a-f]{8}",
                prop::option::of("[a-zA-Z0-9 ]{1,20}"),
            ),
            0..=14,
        ),
        prop::collection::vec(
            (
                0..(MAX_CONCEPTS + 2),
                "[a-zA-Z][a-zA-Z0-9 ]{0,16}",
                prop::option::of("[a-zA-Z0-9 .,]{1,24}"),
            ),
            0..=10,
        ),
        prop::collection::vec(
            (
                0..MAX_ENTITIES,
                0..(MAX_CONCEPTS + 2),
                prop::option::of("[a-zA-Z0-9 ]{1,20}"),
            ),
            0..=14,
        ),
    )
        .prop_map(|(raw_concepts, raw_bindings, raw_prop_c, raw_prop_b)| {
            let concept_count = raw_concepts.len();
            let concepts = raw_concepts
                .into_iter()
                .map(
                    |(is_curated, state_variant, conflict, label, alt_label, definition, note)| {
                        ConceptSeed {
                            is_curated,
                            state_variant,
                            has_conflicting_inferred_state: is_curated && conflict,
                            label,
                            alt_label,
                            definition,
                            extra_note: note,
                        }
                    },
                )
                .collect();

            let bindings = raw_bindings
                .into_iter()
                .map(
                    |(e_idx, c_idx, is_curated, state_variant, conflict, fp_hex, rationale)| {
                        BindingSeed {
                            entity_idx: e_idx,
                            concept_idx: c_idx % concept_count,
                            is_curated,
                            state_variant,
                            has_conflicting_inferred_state: is_curated && conflict,
                            fingerprint: format!("blake3:{fp_hex}"),
                            rationale,
                        }
                    },
                )
                .collect();

            EnrichmentCase {
                concepts,
                bindings,
                proposed_concepts: raw_prop_c,
                proposed_bindings: raw_prop_b,
            }
        })
}

fn build_vocab_triples(concepts: &[ConceptSeed]) -> (Vec<Triple>, BTreeSet<String>) {
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let skos_concept = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}Concept"));
    let skos_pref_label = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}prefLabel"));
    let skos_alt_label = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}altLabel"));
    let skos_definition = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}definition"));
    let rdfs_comment = NamedNode::new_unchecked(format!("{RDFS_NAMESPACE}comment"));
    let p_curation = gr_node("curationState");

    let mut triples = Vec::new();
    let mut curated_iris = BTreeSet::new();

    for (idx, seed) in concepts.iter().enumerate() {
        let node = domain_concept_iri(&concept_slug(idx));
        if seed.is_curated {
            curated_iris.insert(node.as_str().to_string());
        }
        triples.push(Triple::new(
            node.clone(),
            rdf_type.clone(),
            skos_concept.clone(),
        ));
        triples.push(Triple::new(
            node.clone(),
            skos_pref_label.clone(),
            Literal::new_simple_literal(&seed.label),
        ));
        if let Some(ref alt) = seed.alt_label {
            triples.push(Triple::new(
                node.clone(),
                skos_alt_label.clone(),
                Literal::new_simple_literal(alt),
            ));
        }
        if let Some(ref def) = seed.definition {
            triples.push(Triple::new(
                node.clone(),
                skos_definition.clone(),
                Literal::new_simple_literal(def),
            ));
        }
        if let Some(ref note) = seed.extra_note {
            triples.push(Triple::new(
                node.clone(),
                rdfs_comment.clone(),
                Literal::new_simple_literal(note),
            ));
        }
        triples.push(Triple::new(
            node.clone(),
            p_curation.clone(),
            Literal::new_simple_literal(curation_literal(seed.is_curated, seed.state_variant)),
        ));
        if seed.has_conflicting_inferred_state {
            triples.push(Triple::new(
                node,
                p_curation.clone(),
                Literal::new_simple_literal("inferred"),
            ));
        }
    }

    (triples, curated_iris)
}

fn build_semantic_triples(
    bindings: &[BindingSeed],
) -> (
    Vec<Triple>,
    BTreeSet<String>,
    BTreeSet<String>,
    BTreeMap<String, String>,
) {
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let rdfs_comment = NamedNode::new_unchecked(format!("{RDFS_NAMESPACE}comment"));
    let cls_sem_binding = gr_node("SemanticBinding");
    let p_subject = gr_node("subjectEntity");
    let p_bound = gr_node("boundConcept");
    let p_fp = gr_node("interfaceFingerprint");
    let p_curation = gr_node("curationState");
    let p_drift = gr_node("driftState");
    let p_impl = gr_node("implementsConcept");

    let mut triples = Vec::new();
    let mut curated_binding_iris = BTreeSet::new();
    let mut curated_entity_iris = BTreeSet::new();
    let mut actual_fps = BTreeMap::new();

    for idx in 0..MAX_ENTITIES {
        actual_fps.insert(entity_iri(idx), format!("blake3:actual{idx:08}"));
    }

    for seed in bindings {
        let ent = entity_iri(seed.entity_idx);
        let ent_node = NamedNode::new_unchecked(ent.clone());
        let concept_node = domain_concept_iri(&concept_slug(seed.concept_idx));
        let b_node = semantic_binding_iri(&ent, concept_node.as_str());

        if seed.is_curated {
            curated_binding_iris.insert(b_node.as_str().to_string());
            curated_entity_iris.insert(ent.clone());
        }

        triples.push(Triple::new(
            b_node.clone(),
            rdf_type.clone(),
            cls_sem_binding.clone(),
        ));
        triples.push(Triple::new(
            b_node.clone(),
            p_subject.clone(),
            ent_node.clone(),
        ));
        triples.push(Triple::new(
            b_node.clone(),
            p_bound.clone(),
            concept_node.clone(),
        ));
        triples.push(Triple::new(
            b_node.clone(),
            p_fp.clone(),
            Literal::new_simple_literal(&seed.fingerprint),
        ));
        triples.push(Triple::new(
            b_node.clone(),
            p_curation.clone(),
            Literal::new_simple_literal(curation_literal(seed.is_curated, seed.state_variant)),
        ));
        if seed.has_conflicting_inferred_state {
            triples.push(Triple::new(
                b_node.clone(),
                p_curation.clone(),
                Literal::new_simple_literal("inferred"),
            ));
        }
        triples.push(Triple::new(
            b_node.clone(),
            p_drift.clone(),
            Literal::new_simple_literal("verified"),
        ));
        if let Some(ref rationale) = seed.rationale {
            triples.push(Triple::new(
                b_node,
                rdfs_comment.clone(),
                Literal::new_simple_literal(rationale),
            ));
        }
        triples.push(Triple::new(ent_node, p_impl.clone(), concept_node));
    }

    (
        triples,
        curated_binding_iris,
        curated_entity_iris,
        actual_fps,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_enrichment_never_mutates_or_deletes_curated_concepts_or_bindings(
        case in enrichment_case_strategy(),
    ) {
        let (vocab_triples, curated_concept_iris) = build_vocab_triples(&case.concepts);
        let (semantic_triples, curated_binding_iris, curated_entity_iris, actual_fps) =
            build_semantic_triples(&case.bindings);

        let proposed_concepts: Vec<DomainConceptProposal> = case
            .proposed_concepts
            .iter()
            .map(|(c_idx, pref_label, definition)| DomainConceptProposal {
                slug: concept_slug(*c_idx),
                pref_label: format!("ADV {pref_label}"),
                alt_labels: vec!["adversarial-alt".to_string()],
                broader_slugs: Vec::new(),
                definition: definition.clone(),
            })
            .collect();

        let proposed_bindings: Vec<SemanticBindingProposal> = case
            .proposed_bindings
            .iter()
            .map(|(e_idx, c_idx, rationale)| SemanticBindingProposal {
                subject_entity_iri: entity_iri(*e_idx),
                concept_slug: concept_slug(*c_idx),
                rationale: rationale.clone(),
            })
            .collect();

        let agent = NamedNode::new_unchecked("urn:grafr:agent:proptest");
        let outcome = apply_inferred_proposals_to_triples(
            &vocab_triples,
            &semantic_triples,
            &actual_fps,
            &proposed_concepts,
            &proposed_bindings,
            &agent,
        );

        let expected_skipped_concepts = proposed_concepts
            .iter()
            .filter(|p| curated_concept_iris.contains(normalize_concept_ref(&p.slug).as_str()))
            .count();
        prop_assert_eq!(outcome.skipped_curated_concepts, expected_skipped_concepts);

        let expected_skipped_bindings = proposed_bindings
            .iter()
            .filter(|p| {
                let ent = p.subject_entity_iri.trim();
                let concept_node = normalize_concept_ref(&p.concept_slug);
                let b_node = semantic_binding_iri(ent, concept_node.as_str());
                curated_entity_iris.contains(ent)
                    || curated_binding_iris.contains(b_node.as_str())
            })
            .count();
        prop_assert_eq!(outcome.skipped_curated_bindings, expected_skipped_bindings);

        // Every triple belonging to a curated concept must survive verbatim with no additions.
        let orig_curated_vocab: HashSet<&Triple> = vocab_triples
            .iter()
            .filter(|t| match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(s) => curated_concept_iris.contains(s.as_str()),
                oxrdf::NamedOrBlankNode::BlankNode(_) => false,
            })
            .collect();
        let out_curated_vocab: HashSet<&Triple> = outcome
            .vocab_triples
            .iter()
            .filter(|t| match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(s) => curated_concept_iris.contains(s.as_str()),
                oxrdf::NamedOrBlankNode::BlankNode(_) => false,
            })
            .collect();
        prop_assert_eq!(out_curated_vocab, orig_curated_vocab);

        // Every triple belonging to a curated binding must survive verbatim with no additions.
        let orig_curated_bindings: HashSet<&Triple> = semantic_triples
            .iter()
            .filter(|t| match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(s) => curated_binding_iris.contains(s.as_str()),
                oxrdf::NamedOrBlankNode::BlankNode(_) => false,
            })
            .collect();
        let out_curated_bindings: HashSet<&Triple> = outcome
            .semantic_triples
            .iter()
            .filter(|t| match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(s) => curated_binding_iris.contains(s.as_str()),
                oxrdf::NamedOrBlankNode::BlankNode(_) => false,
            })
            .collect();
        prop_assert_eq!(out_curated_bindings, orig_curated_bindings);

        // Every `gr:implementsConcept` link on a curated entity must survive verbatim with no additions.
        let impl_pred = format!("{GR_NAMESPACE}implementsConcept");
        let is_curated_entity_impl = |t: &&Triple| {
            t.predicate.as_str() == impl_pred
                && matches!(
                    (&t.subject, &t.object),
                    (oxrdf::NamedOrBlankNode::NamedNode(s), Term::NamedNode(_))
                        if curated_entity_iris.contains(s.as_str())
                )
        };
        let orig_curated_impl: HashSet<&Triple> = semantic_triples
            .iter()
            .filter(is_curated_entity_impl)
            .collect();
        let out_curated_impl: HashSet<&Triple> = outcome
            .semantic_triples
            .iter()
            .filter(is_curated_entity_impl)
            .collect();
        prop_assert_eq!(out_curated_impl, orig_curated_impl);

        // No new binding subject may point at a curated entity.
        let subject_pred = format!("{GR_NAMESPACE}subjectEntity");
        let orig_binding_subjects: HashSet<&Triple> = semantic_triples
            .iter()
            .filter(|t| t.predicate.as_str() == subject_pred)
            .collect();
        for t in &outcome.semantic_triples {
            if t.predicate.as_str() == subject_pred
                && let Term::NamedNode(ent) = &t.object
                && curated_entity_iris.contains(ent.as_str())
            {
                prop_assert!(orig_binding_subjects.contains(t));
            }
        }
    }

    #[test]
    fn prop_interface_fingerprint_order_and_duplicate_invariant(
        sig_a in ".*",
        sig_b in ".*",
        rels in prop::collection::vec("[a-zA-Z0-9_:/#.-]{0,32}", 0..=20),
        swap_seeds in prop::collection::vec(0usize..20, 0..=20),
        extra_dup_indices in prop::collection::vec(0usize..20, 0..=15),
    ) {
        let base_fp = compute_interface_fingerprint(&sig_a, &rels);
        prop_assert!(base_fp.starts_with("blake3:"));
        let hex = &base_fp["blake3:".len()..];
        prop_assert_eq!(hex.len(), 32);
        prop_assert!(hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        // Arbitrary permutation via random swaps must match.
        if !rels.is_empty() {
            let mut permuted = rels.clone();
            let n = permuted.len();
            for (i, seed) in swap_seeds.iter().enumerate() {
                permuted.swap(i % n, seed % n);
            }
            prop_assert_eq!(&compute_interface_fingerprint(&sig_a, &permuted), &base_fp);

            // Adding duplicates of existing relations must match.
            let mut with_dups = permuted;
            for idx in &extra_dup_indices {
                with_dups.push(rels[idx % n].clone());
            }
            prop_assert_eq!(&compute_interface_fingerprint(&sig_a, &with_dups), &base_fp);
        }

        // Distinct signatures must produce distinct digests.
        if sig_a != sig_b {
            let other_fp = compute_interface_fingerprint(&sig_b, &rels);
            prop_assert_ne!(other_fp, base_fp);
        }
    }
}

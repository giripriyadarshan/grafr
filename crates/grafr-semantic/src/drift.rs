//! Interface Fingerprint Semantic Drift reconciliation across `graph:actual` and `graph:semantic`.

use std::collections::BTreeMap;

use grafr_core::iri::{GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, gr_node};
use grafr_core::rdf::cmp_quads;
use grafr_core::store::{GrafrStore, StoreError};
use grafr_kernel::curation::{DriftState, reconcile_binding_drift};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DriftSummary {
    pub bindings_checked: usize,
    pub drifted_bindings: Vec<String>,
    pub newly_drifted_bindings: Vec<String>,
    pub restored_bindings: Vec<String>,
}

/// Evaluates every `gr:SemanticBinding` in `urn:grafr:graph:semantic` against the current
/// `gr:interfaceFingerprint` in `urn:grafr:graph:actual`.
///
/// - When the bound entity is absent from `graph:actual` (deleted and not relocated) or `actual_fp != binding_fp`, sets `gr:driftState "drifted"`.
/// - When `actual_fp == binding_fp` and binding was `"drifted"`, restores `gr:driftState "verified"`.
/// - When `actual_fp == binding_fp` and binding is not `"drifted"`, performs zero mutations or disk writes.
pub fn reconcile_semantic_drift(store: &GrafrStore) -> Result<DriftSummary, StoreError> {
    let semantic_quads = store.collect_graph_quads(GraphKind::Semantic)?;
    if semantic_quads.is_empty() {
        return Ok(DriftSummary::default());
    }

    let fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let subject_entity_pred = format!("{GR_NAMESPACE}subjectEntity");
    let drift_state_pred = format!("{GR_NAMESPACE}driftState");
    let sem_binding_cls = format!("{GR_NAMESPACE}SemanticBinding");

    #[derive(Default)]
    struct BindingState {
        is_binding: bool,
        subject_entity: Option<String>,
        fingerprint: Option<String>,
        drift_state: Option<String>,
    }

    let mut bindings: BTreeMap<String, BindingState> = BTreeMap::new();
    for q in &semantic_quads {
        let NamedOrBlankNode::NamedNode(subj) = &q.subject else {
            continue;
        };
        let pred = q.predicate.as_str();
        if pred == RDF_TYPE_IRI {
            if let Term::NamedNode(obj) = &q.object
                && obj.as_str() == sem_binding_cls
            {
                bindings
                    .entry(subj.as_str().to_string())
                    .or_default()
                    .is_binding = true;
            }
        } else if pred == subject_entity_pred {
            if let Term::NamedNode(obj) = &q.object {
                bindings
                    .entry(subj.as_str().to_string())
                    .or_default()
                    .subject_entity = Some(obj.as_str().to_string());
            }
        } else if pred == fp_pred {
            if let Term::Literal(lit) = &q.object {
                bindings
                    .entry(subj.as_str().to_string())
                    .or_default()
                    .fingerprint = Some(lit.value().to_string());
            }
        } else if pred == drift_state_pred
            && let Term::Literal(lit) = &q.object
        {
            bindings
                .entry(subj.as_str().to_string())
                .or_default()
                .drift_state = Some(lit.value().to_string());
        }
    }

    // Lookup `gr:interfaceFingerprint` in `graph:actual` strictly for bound subject entities.
    let actual_graph_ref =
        oxrdf::GraphNameRef::NamedNode(oxrdf::NamedNodeRef::new_unchecked(GraphKind::Actual.iri()));
    let fp_pred_ref = oxrdf::NamedNodeRef::new_unchecked(&fp_pred);
    let mut actual_fingerprints: BTreeMap<String, String> = BTreeMap::new();
    for st in bindings.values() {
        if !st.is_binding {
            continue;
        }
        let Some(ref entity_iri) = st.subject_entity else {
            continue;
        };
        if actual_fingerprints.contains_key(entity_iri) {
            continue;
        }
        let Ok(subj_ref) = oxrdf::NamedNodeRef::new(entity_iri) else {
            continue;
        };
        for item in store.raw_store().quads_for_pattern(
            Some(oxrdf::NamedOrBlankNodeRef::NamedNode(subj_ref)),
            Some(fp_pred_ref),
            None,
            Some(actual_graph_ref),
        ) {
            let q = item?;
            if let Term::Literal(lit) = q.object {
                actual_fingerprints.insert(entity_iri.clone(), lit.value().to_string());
                break;
            }
        }
    }

    let mut updates: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut summary = DriftSummary::default();

    for (binding_iri, st) in &bindings {
        if !st.is_binding {
            continue;
        }
        let Some(entity_iri) = &st.subject_entity else {
            continue;
        };
        let actual_fp = actual_fingerprints.get(entity_iri).map(String::as_str);
        let bound_fp = match (actual_fp, st.fingerprint.as_deref()) {
            (Some(_), None) => continue,
            (None, None) => "",
            (_, Some(fp)) => fp,
        };
        let current_state = st.drift_state.as_deref().and_then(DriftState::parse);
        let (target_state, changed) = reconcile_binding_drift(actual_fp, bound_fp, current_state);

        summary.bindings_checked += 1;
        match target_state {
            DriftState::Drifted => {
                summary.drifted_bindings.push(binding_iri.clone());
                if changed {
                    summary.newly_drifted_bindings.push(binding_iri.clone());
                    updates.insert(binding_iri.clone(), target_state.as_str());
                }
            }
            DriftState::Verified => {
                if changed {
                    summary.restored_bindings.push(binding_iri.clone());
                    updates.insert(binding_iri.clone(), target_state.as_str());
                }
            }
        }
    }

    if updates.is_empty() {
        return Ok(summary);
    }

    let semantic_graph = GraphKind::Semantic.named_node();
    let p_drift = gr_node("driftState");
    let mut updated_quads: Vec<Quad> = semantic_quads
        .iter()
        .filter(|q| {
            if q.predicate.as_str() == drift_state_pred
                && let NamedOrBlankNode::NamedNode(subj) = &q.subject
            {
                !updates.contains_key(subj.as_str())
            } else {
                true
            }
        })
        .cloned()
        .collect();

    for (binding_iri, new_state) in updates {
        let subj = NamedNode::new(binding_iri).expect("valid existing binding IRI");
        updated_quads.push(Quad::new(
            subj,
            p_drift.clone(),
            Literal::new_simple_literal(new_state),
            semantic_graph.clone(),
        ));
    }
    updated_quads.sort_by(cmp_quads);
    updated_quads.dedup();

    if updated_quads != semantic_quads {
        store.replace_named_graph(GraphKind::Semantic, &updated_quads)?;
        store.write_through_semantic(&updated_quads)?;
    }

    Ok(summary)
}

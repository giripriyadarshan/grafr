//! Governed Tier-3 Curation operations (`promote`, `reject`, and `merge`) across
//! `.grafr/vocabulary.ttl` (`urn:grafr:graph:vocabulary`) and sharded `.grafr/semantic/*.trig`
//! (`urn:grafr:graph:semantic`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, SKOS_NAMESPACE, gr_node, semantic_binding_iri,
};
use grafr_core::rdf::cmp_triples;
use grafr_kernel::curation::{CurationState, can_reject_record};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::SemanticError;
use crate::backend::SemanticBackend;
use crate::enrich::normalize_concept_ref;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PromoteReport {
    pub promoted_concepts: Vec<String>,
    pub promoted_bindings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RejectReport {
    pub rejected_concepts: Vec<String>,
    pub rejected_bindings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MergeReport {
    pub source_concept: String,
    pub target_concept: String,
    pub preserved_alt_labels: Vec<String>,
    pub rewritten_bindings: usize,
}

#[derive(Default)]
struct ConceptRecord {
    exists: bool,
    pref_label: Option<String>,
    alt_labels: Vec<String>,
    broader_iris: Vec<String>,
    definition: Option<String>,
    curation_state: Option<String>,
}

#[derive(Clone, Default)]
struct BindingRecord {
    is_binding: bool,
    subject_entity: Option<String>,
    bound_concept: Option<String>,
    curation_state: Option<String>,
    drift_state: Option<String>,
    triples: Vec<Triple>,
}

/// Promotes `inferred` (or `drifted`) `DomainConcept`s and `SemanticBinding`s to `curated`,
/// refreshing promoted bindings' `gr:interfaceFingerprint` against current `graph:actual`
/// and resetting `gr:driftState` to `"verified"`.
pub fn curate_promote(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    targets: &[String],
    promote_all: bool,
) -> Result<PromoteReport, SemanticError> {
    if !promote_all && targets.is_empty() {
        return Err(SemanticError::InvalidInput(
            "specify at least one concept/binding/entity target or pass `--all`".to_string(),
        ));
    }

    backend.sync_worktree(worktree_root)?;
    let vocab_triples = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;

    let concepts = parse_concepts(&vocab_triples);
    let (bindings, non_binding_semantic) = parse_bindings(&semantic_triples);
    let actual_fps = parse_actual_fingerprints(&actual_triples);

    let mut target_concepts: BTreeSet<String> = BTreeSet::new();
    let mut target_bindings: BTreeSet<String> = BTreeSet::new();

    if promote_all {
        for (c_iri, c) in &concepts {
            if c.exists && c.curation_state.as_deref() != Some("curated") {
                target_concepts.insert(c_iri.clone());
            }
        }
        for (b_iri, b) in &bindings {
            if b.is_binding
                && (b.curation_state.as_deref() != Some("curated")
                    || b.drift_state.as_deref() == Some("drifted"))
            {
                target_bindings.insert(b_iri.clone());
                if let Some(ref c_iri) = b.bound_concept
                    && concepts
                        .get(c_iri)
                        .is_some_and(|c| c.curation_state.as_deref() != Some("curated"))
                {
                    target_concepts.insert(c_iri.clone());
                }
            }
        }
    } else {
        for raw_target in targets {
            let trimmed = raw_target.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(b) = bindings.get(trimmed)
                && b.is_binding
            {
                target_bindings.insert(trimmed.to_string());
                if let Some(ref c_iri) = b.bound_concept
                    && concepts
                        .get(c_iri)
                        .is_some_and(|c| c.curation_state.as_deref() != Some("curated"))
                {
                    target_concepts.insert(c_iri.clone());
                }
                continue;
            }

            // Check if target is a `CodeEntity` IRI (or Module IRI expanding to child entities).
            let entity_bindings = collect_entity_or_module_bindings(&bindings, trimmed);
            if !entity_bindings.is_empty() {
                for (b_iri, b) in entity_bindings {
                    target_bindings.insert(b_iri.clone());
                    if let Some(ref c_iri) = b.bound_concept
                        && concepts
                            .get(c_iri)
                            .is_some_and(|c| c.curation_state.as_deref() != Some("curated"))
                    {
                        target_concepts.insert(c_iri.clone());
                    }
                }
                continue;
            }

            let concept_node = normalize_concept_ref(trimmed);
            if concepts
                .get(concept_node.as_str())
                .is_some_and(|c| c.exists)
            {
                target_concepts.insert(concept_node.as_str().to_string());
                continue;
            }

            return Err(SemanticError::InvalidInput(format!(
                "curation target '{trimmed}' not found in vocabulary or semantic bindings"
            )));
        }
    }

    let curation_state_pred = format!("{GR_NAMESPACE}curationState");
    let drift_state_pred = format!("{GR_NAMESPACE}driftState");
    let fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let p_curation = gr_node("curationState");
    let p_drift = gr_node("driftState");
    let p_fp = gr_node("interfaceFingerprint");

    let mut new_vocab: Vec<Triple> = vocab_triples
        .iter()
        .filter(|t| {
            if t.predicate.as_str() == curation_state_pred
                && let NamedOrBlankNode::NamedNode(s) = &t.subject
            {
                !target_concepts.contains(s.as_str())
            } else {
                true
            }
        })
        .cloned()
        .collect();
    for c_iri in &target_concepts {
        let subj = NamedNode::new(c_iri.clone()).expect("valid concept IRI");
        new_vocab.push(Triple::new(
            subj,
            p_curation.clone(),
            Literal::new_simple_literal("curated"),
        ));
    }
    new_vocab.sort_by(cmp_triples);
    new_vocab.dedup();

    let mut new_semantic = non_binding_semantic;
    for (b_iri, b) in bindings {
        if !target_bindings.contains(&b_iri) {
            new_semantic.extend(b.triples);
            continue;
        }
        let refreshed_fp = b
            .subject_entity
            .as_ref()
            .and_then(|ent| actual_fps.get(ent))
            .cloned();

        for t in b.triples {
            let p = t.predicate.as_str();
            if p == curation_state_pred || p == drift_state_pred {
                continue;
            }
            if p == fp_pred && refreshed_fp.is_some() {
                continue;
            }
            new_semantic.push(t);
        }

        let b_node = NamedNode::new(b_iri).expect("valid binding IRI");
        new_semantic.push(Triple::new(
            b_node.clone(),
            p_curation.clone(),
            Literal::new_simple_literal("curated"),
        ));
        new_semantic.push(Triple::new(
            b_node.clone(),
            p_drift.clone(),
            Literal::new_simple_literal("verified"),
        ));
        if let Some(fp) = refreshed_fp {
            new_semantic.push(Triple::new(
                b_node,
                p_fp.clone(),
                Literal::new_simple_literal(fp),
            ));
        }
    }
    new_semantic.sort_by(cmp_triples);
    new_semantic.dedup();

    backend.commit_vocabulary_and_semantic(&new_vocab, &new_semantic)?;

    Ok(PromoteReport {
        promoted_concepts: target_concepts.into_iter().collect(),
        promoted_bindings: target_bindings.into_iter().collect(),
    })
}

/// Rejects noisy `inferred` `DomainConcept`s and/or `SemanticBinding`s, strictly refusing
/// to delete any `curated` record unless `force` (`--force`) is explicitly enabled.
pub fn curate_reject(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    targets: &[String],
    all_inferred: bool,
    force: bool,
) -> Result<RejectReport, SemanticError> {
    if !all_inferred && targets.is_empty() {
        return Err(SemanticError::InvalidInput(
            "specify at least one concept/binding/entity target or pass `--all-inferred`"
                .to_string(),
        ));
    }

    backend.sync_worktree(worktree_root)?;
    let vocab_triples = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;

    let concepts = parse_concepts(&vocab_triples);
    let (bindings, non_binding_semantic) = parse_bindings(&semantic_triples);

    let mut reject_concepts: BTreeSet<String> = BTreeSet::new();
    let mut reject_bindings: BTreeSet<String> = BTreeSet::new();

    if all_inferred {
        let mut concepts_used_by_curated: BTreeSet<String> = BTreeSet::new();
        for (b_iri, b) in &bindings {
            if !b.is_binding {
                continue;
            }
            if !can_reject_record(parse_curation_state(b.curation_state.as_deref()), false) {
                if let Some(ref c_iri) = b.bound_concept {
                    concepts_used_by_curated.insert(c_iri.clone());
                }
            } else {
                reject_bindings.insert(b_iri.clone());
            }
        }
        for (c_iri, c) in &concepts {
            if c.exists
                && can_reject_record(parse_curation_state(c.curation_state.as_deref()), false)
                && !concepts_used_by_curated.contains(c_iri)
            {
                reject_concepts.insert(c_iri.clone());
            }
        }
    } else {
        for raw_target in targets {
            let trimmed = raw_target.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(b) = bindings.get(trimmed)
                && b.is_binding
            {
                if !can_reject_record(parse_curation_state(b.curation_state.as_deref()), force) {
                    return Err(SemanticError::CurationProtected(format!(
                        "refusing to reject curated SemanticBinding '{trimmed}' without `--force`"
                    )));
                }
                reject_bindings.insert(trimmed.to_string());
                continue;
            }

            let entity_bindings = collect_entity_or_module_bindings(&bindings, trimmed);
            if !entity_bindings.is_empty() {
                for (b_iri, b) in entity_bindings {
                    if !can_reject_record(parse_curation_state(b.curation_state.as_deref()), force)
                    {
                        return Err(SemanticError::CurationProtected(format!(
                            "refusing to reject curated SemanticBinding '{b_iri}' on '{trimmed}' without `--force`"
                        )));
                    }
                    reject_bindings.insert(b_iri.clone());
                }
                continue;
            }

            let concept_node = normalize_concept_ref(trimmed);
            let c_str = concept_node.as_str();
            if let Some(c) = concepts.get(c_str)
                && c.exists
            {
                if !can_reject_record(parse_curation_state(c.curation_state.as_deref()), force) {
                    return Err(SemanticError::CurationProtected(format!(
                        "refusing to reject curated DomainConcept '{c_str}' without `--force`"
                    )));
                }
                for (b_iri, b) in &bindings {
                    if b.is_binding && b.bound_concept.as_deref() == Some(c_str) {
                        if !can_reject_record(
                            parse_curation_state(b.curation_state.as_deref()),
                            force,
                        ) {
                            return Err(SemanticError::CurationProtected(format!(
                                "refusing to reject DomainConcept '{c_str}' referenced by curated SemanticBinding '{b_iri}' without `--force`"
                            )));
                        }
                        reject_bindings.insert(b_iri.clone());
                    }
                }
                reject_concepts.insert(c_str.to_string());
                continue;
            }

            return Err(SemanticError::InvalidInput(format!(
                "curation target '{trimmed}' not found in vocabulary or semantic bindings"
            )));
        }
    }

    let broader_pred = format!("{SKOS_NAMESPACE}broader");
    let impl_concept_pred = format!("{GR_NAMESPACE}implementsConcept");

    let mut new_vocab: Vec<Triple> = vocab_triples
        .into_iter()
        .filter(|t| {
            let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
                return false;
            };
            if reject_concepts.contains(s.as_str()) {
                return false;
            }
            if t.predicate.as_str() == broader_pred
                && let Term::NamedNode(ref o) = t.object
                && reject_concepts.contains(o.as_str())
            {
                return false;
            }
            true
        })
        .collect();
    new_vocab.sort_by(cmp_triples);
    new_vocab.dedup();

    let mut surviving_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut rejected_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut new_semantic = Vec::new();

    for (b_iri, b) in bindings {
        if reject_bindings.contains(&b_iri) {
            if let (Some(ent), Some(con)) = (b.subject_entity, b.bound_concept) {
                rejected_pairs.insert((ent, con));
            }
        } else {
            if let (Some(ent), Some(con)) = (&b.subject_entity, &b.bound_concept) {
                surviving_pairs.insert((ent.clone(), con.clone()));
            }
            new_semantic.extend(b.triples);
        }
    }

    for t in non_binding_semantic {
        if t.predicate.as_str() == impl_concept_pred
            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
        {
            if reject_concepts.contains(o.as_str()) {
                continue;
            }
            let pair = (s.as_str().to_string(), o.as_str().to_string());
            if rejected_pairs.contains(&pair) && !surviving_pairs.contains(&pair) {
                continue;
            }
        }
        new_semantic.push(t);
    }
    new_semantic.sort_by(cmp_triples);
    new_semantic.dedup();

    backend.commit_vocabulary_and_semantic(&new_vocab, &new_semantic)?;

    Ok(RejectReport {
        rejected_concepts: reject_concepts.into_iter().collect(),
        rejected_bindings: reject_bindings.into_iter().collect(),
    })
}

/// Merges a duplicate `source` `DomainConcept` into `target`, preserving `source`'s
/// `skos:prefLabel` and `skos:altLabel`s as `skos:altLabel` synonyms on `target`, and rewriting
/// all `gr:boundConcept` and `gr:implementsConcept` references across `.grafr/vocabulary.ttl`
/// and `.grafr/semantic/*.trig`.
pub fn curate_merge(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    source: &str,
    target: &str,
) -> Result<MergeReport, SemanticError> {
    let source_node = normalize_concept_ref(source);
    let target_node = normalize_concept_ref(target);
    let source_iri = source_node.as_str().to_string();
    let target_iri = target_node.as_str().to_string();

    if source_iri == target_iri {
        return Err(SemanticError::InvalidInput(format!(
            "cannot merge DomainConcept '{source_iri}' into itself"
        )));
    }

    backend.sync_worktree(worktree_root)?;
    let vocab_triples = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;

    let concepts = parse_concepts(&vocab_triples);
    let Some(src_rec) = concepts.get(&source_iri).filter(|c| c.exists) else {
        return Err(SemanticError::InvalidInput(format!(
            "source DomainConcept '{source_iri}' does not exist in vocabulary.ttl"
        )));
    };
    let Some(dst_rec) = concepts.get(&target_iri).filter(|c| c.exists) else {
        return Err(SemanticError::InvalidInput(format!(
            "target DomainConcept '{target_iri}' does not exist in vocabulary.ttl"
        )));
    };

    let broader_pred = format!("{SKOS_NAMESPACE}broader");
    let curation_state_pred = format!("{GR_NAMESPACE}curationState");
    let skos_alt_label = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}altLabel"));
    let skos_broader = NamedNode::new_unchecked(broader_pred.clone());
    let skos_definition = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}definition"));
    let p_curation = gr_node("curationState");

    let target_pref = dst_rec.pref_label.as_deref().unwrap_or("");
    let mut preserved_alts: Vec<String> = dst_rec.alt_labels.clone();
    if let Some(ref src_pref) = src_rec.pref_label
        && !src_pref.eq_ignore_ascii_case(target_pref)
        && !preserved_alts.iter().any(|a| a == src_pref)
    {
        preserved_alts.push(src_pref.clone());
    }
    for alt in &src_rec.alt_labels {
        if !alt.eq_ignore_ascii_case(target_pref) && !preserved_alts.iter().any(|a| a == alt) {
            preserved_alts.push(alt.clone());
        }
    }
    preserved_alts.sort();
    preserved_alts.dedup();

    let merged_curated = dst_rec.curation_state.as_deref() == Some("curated")
        || src_rec.curation_state.as_deref() == Some("curated");

    // 1. Rebuild `vocabulary.ttl`: drop `source_iri` triples, rewrite `skos:broader <source>` -> `<target>`,
    // and enrich `<target>` with merged `skos:altLabel`s, inherited `skos:definition` / `skos:broader`, and monotonic `curationState`.
    let mut new_vocab = Vec::new();
    for t in vocab_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        if s.as_str() == source_iri {
            continue;
        }
        if s.as_str() == target_iri && t.predicate.as_str() == curation_state_pred {
            continue;
        }
        if t.predicate.as_str() == broader_pred
            && let Term::NamedNode(ref o) = t.object
            && o.as_str() == source_iri
        {
            if s.as_str() != target_iri {
                new_vocab.push(Triple::new(
                    s.clone(),
                    skos_broader.clone(),
                    target_node.clone(),
                ));
            }
            continue;
        }
        new_vocab.push(t);
    }

    for alt in &preserved_alts {
        new_vocab.push(Triple::new(
            target_node.clone(),
            skos_alt_label.clone(),
            Literal::new_simple_literal(alt),
        ));
    }
    for parent_iri in &src_rec.broader_iris {
        if parent_iri != &target_iri
            && let Ok(parent_node) = NamedNode::new(parent_iri.clone())
        {
            new_vocab.push(Triple::new(
                target_node.clone(),
                skos_broader.clone(),
                parent_node,
            ));
        }
    }
    if dst_rec.definition.is_none()
        && let Some(ref inherited_def) = src_rec.definition
    {
        new_vocab.push(Triple::new(
            target_node.clone(),
            skos_definition,
            Literal::new_simple_literal(inherited_def),
        ));
    }
    new_vocab.push(Triple::new(
        target_node.clone(),
        p_curation,
        Literal::new_simple_literal(if merged_curated {
            "curated"
        } else {
            "inferred"
        }),
    ));
    new_vocab.sort_by(cmp_triples);
    new_vocab.dedup();

    // 2. Rewrite `semantic/*.trig`: rewrite `gr:boundConcept <source>` -> `<target>` (re-minting deterministic
    // binding IRIs and deduplicating collisions so `curated` wins) and `gr:implementsConcept <source>` -> `<target>`.
    let (bindings, non_binding_semantic) = parse_bindings(&semantic_triples);
    let bound_concept_pred = format!("{GR_NAMESPACE}boundConcept");
    let impl_concept_pred = format!("{GR_NAMESPACE}implementsConcept");
    let p_bound_concept = gr_node("boundConcept");
    let p_impl_concept = gr_node("implementsConcept");

    let mut final_bindings_by_pair: BTreeMap<(String, String), (bool, Vec<Triple>)> =
        BTreeMap::new();
    let mut passthrough_bindings: Vec<Triple> = Vec::new();
    let mut rewritten_bindings = 0usize;

    for (_b_iri, b) in bindings {
        let (Some(subj_ent), Some(con_iri)) = (&b.subject_entity, &b.bound_concept) else {
            passthrough_bindings.extend(b.triples);
            continue;
        };
        let is_curated = b.curation_state.as_deref() == Some("curated");

        if con_iri == &source_iri {
            rewritten_bindings += 1;
            let new_b_node = semantic_binding_iri(subj_ent, &target_iri);
            let mut rewritten = Vec::with_capacity(b.triples.len());
            for t in b.triples {
                if t.predicate.as_str() == bound_concept_pred {
                    rewritten.push(Triple::new(
                        new_b_node.clone(),
                        p_bound_concept.clone(),
                        target_node.clone(),
                    ));
                } else {
                    rewritten.push(Triple::new(new_b_node.clone(), t.predicate, t.object));
                }
            }
            let key = (subj_ent.clone(), target_iri.clone());
            match final_bindings_by_pair.get(&key) {
                Some((existing_curated, _)) if *existing_curated && !is_curated => {}
                _ => {
                    final_bindings_by_pair.insert(key, (is_curated, rewritten));
                }
            }
        } else {
            let key = (subj_ent.clone(), con_iri.clone());
            match final_bindings_by_pair.get(&key) {
                Some((existing_curated, _)) if *existing_curated && !is_curated => {}
                _ => {
                    final_bindings_by_pair.insert(key, (is_curated, b.triples));
                }
            }
        }
    }

    let mut new_semantic = passthrough_bindings;
    for (_, triples) in final_bindings_by_pair.into_values() {
        new_semantic.extend(triples);
    }
    for t in non_binding_semantic {
        if t.predicate.as_str() == impl_concept_pred
            && let Term::NamedNode(ref o) = t.object
            && o.as_str() == source_iri
        {
            new_semantic.push(Triple::new(
                t.subject,
                p_impl_concept.clone(),
                target_node.clone(),
            ));
        } else {
            new_semantic.push(t);
        }
    }
    new_semantic.sort_by(cmp_triples);
    new_semantic.dedup();

    backend.commit_vocabulary_and_semantic(&new_vocab, &new_semantic)?;

    Ok(MergeReport {
        source_concept: source_iri,
        target_concept: target_iri,
        preserved_alt_labels: preserved_alts,
        rewritten_bindings,
    })
}

fn parse_curation_state(raw: Option<&str>) -> CurationState {
    raw.and_then(CurationState::parse)
        .unwrap_or(CurationState::Inferred)
}

fn collect_entity_or_module_bindings<'a>(
    bindings: &'a BTreeMap<String, BindingRecord>,
    target: &str,
) -> Vec<(&'a String, &'a BindingRecord)> {
    let direct: Vec<(&'a String, &'a BindingRecord)> = bindings
        .iter()
        .filter(|(_, b)| b.is_binding && b.subject_entity.as_deref() == Some(target))
        .collect();
    if !direct.is_empty() {
        return direct;
    }
    if target.starts_with("urn:grafr:entity:") && !target.contains('#') {
        let member_prefix = format!("{target}#");
        return bindings
            .iter()
            .filter(|(_, b)| {
                b.is_binding
                    && b.subject_entity
                        .as_deref()
                        .is_some_and(|s| s == target || s.starts_with(&member_prefix))
            })
            .collect();
    }
    Vec::new()
}

fn parse_concepts(vocab_triples: &[Triple]) -> BTreeMap<String, ConceptRecord> {
    let skos_concept = format!("{SKOS_NAMESPACE}Concept");
    let pref_pred = format!("{SKOS_NAMESPACE}prefLabel");
    let alt_pred = format!("{SKOS_NAMESPACE}altLabel");
    let broader_pred = format!("{SKOS_NAMESPACE}broader");
    let def_pred = format!("{SKOS_NAMESPACE}definition");
    let curation_pred = format!("{GR_NAMESPACE}curationState");

    let mut map: BTreeMap<String, ConceptRecord> = BTreeMap::new();
    for t in vocab_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let rec = map.entry(s.as_str().to_string()).or_default();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object
                && o.as_str() == skos_concept
            {
                rec.exists = true;
            }
        } else if p == pref_pred {
            if let Term::Literal(ref lit) = t.object {
                rec.exists = true;
                rec.pref_label = Some(lit.value().to_string());
            }
        } else if p == alt_pred {
            if let Term::Literal(ref lit) = t.object {
                rec.alt_labels.push(lit.value().to_string());
            }
        } else if p == broader_pred {
            if let Term::NamedNode(ref o) = t.object {
                rec.broader_iris.push(o.as_str().to_string());
            }
        } else if p == def_pred {
            if let Term::Literal(ref lit) = t.object {
                rec.definition = Some(lit.value().to_string());
            }
        } else if p == curation_pred
            && let Term::Literal(ref lit) = t.object
        {
            rec.curation_state = Some(lit.value().to_string());
        }
    }
    map
}

fn parse_bindings(semantic_triples: &[Triple]) -> (BTreeMap<String, BindingRecord>, Vec<Triple>) {
    let sem_binding_cls = format!("{GR_NAMESPACE}SemanticBinding");
    let subj_pred = format!("{GR_NAMESPACE}subjectEntity");
    let concept_pred = format!("{GR_NAMESPACE}boundConcept");
    let curation_pred = format!("{GR_NAMESPACE}curationState");
    let drift_pred = format!("{GR_NAMESPACE}driftState");

    let mut binding_iris: BTreeSet<String> = BTreeSet::new();
    for t in semantic_triples {
        if t.predicate.as_str() == RDF_TYPE_IRI
            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
            && o.as_str() == sem_binding_cls
        {
            binding_iris.insert(s.as_str().to_string());
        }
    }

    let mut bindings: BTreeMap<String, BindingRecord> = BTreeMap::new();
    let mut others: Vec<Triple> = Vec::new();

    for t in semantic_triples {
        if let NamedOrBlankNode::NamedNode(ref s) = t.subject
            && binding_iris.contains(s.as_str())
        {
            let rec = bindings.entry(s.as_str().to_string()).or_default();
            rec.is_binding = true;
            let p = t.predicate.as_str();
            if p == subj_pred {
                if let Term::NamedNode(ref o) = t.object {
                    rec.subject_entity = Some(o.as_str().to_string());
                }
            } else if p == concept_pred {
                if let Term::NamedNode(ref o) = t.object {
                    rec.bound_concept = Some(o.as_str().to_string());
                }
            } else if p == curation_pred {
                if let Term::Literal(ref lit) = t.object {
                    rec.curation_state = Some(lit.value().to_string());
                }
            } else if p == drift_pred
                && let Term::Literal(ref lit) = t.object
            {
                rec.drift_state = Some(lit.value().to_string());
            }
            rec.triples.push(t.clone());
        } else {
            others.push(t.clone());
        }
    }

    (bindings, others)
}

fn parse_actual_fingerprints(actual_triples: &[Triple]) -> BTreeMap<String, String> {
    let fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let mut out = BTreeMap::new();
    for t in actual_triples {
        if t.predicate.as_str() == fp_pred
            && let (NamedOrBlankNode::NamedNode(s), Term::Literal(lit)) = (&t.subject, &t.object)
        {
            out.insert(s.as_str().to_string(), lit.value().to_string());
        }
    }
    out
}

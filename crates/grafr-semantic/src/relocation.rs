//! Local `.grafr/db/` body/signature digest persistence and automatic `SemanticBinding`
//! relocation across file moves and renames.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, gr_node, semantic_binding_iri,
};
use grafr_core::rdf::{RdfError, atomic_write_str, cmp_quads};
use grafr_core::store::{GrafrStore, StoreError};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use serde::{Deserialize, Serialize};

const DIGEST_CACHE_FILENAME: &str = "entity_digests.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedEntityDigest {
    pub entity_iri: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub short_name: String,
    pub kind_group: String,
    pub signature: String,
    pub signature_digest: String,
    pub body_digest: String,
    pub interface_fingerprint: String,
    pub outbound_resolved_relations: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalDigestCache {
    pub previous_live_iris: BTreeSet<String>,
    pub known_entities: BTreeMap<String, CachedEntityDigest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RelocationSummary {
    pub relocated_entities: BTreeMap<String, String>,
    pub rewritten_bindings: usize,
}

/// Loads persisted local entity digests from `<worktree_root>/.grafr/db/entity_digests.json`
/// and merges in any live `CodeEntity` records currently stored in `urn:grafr:graph:actual`
/// before `graph:actual` is replaced by a fresh extraction pass.
pub fn snapshot_pre_index_digests(
    worktree_root: &Path,
    store: &GrafrStore,
) -> Result<LocalDigestCache, StoreError> {
    let cache_path = worktree_root.join(".grafr/db").join(DIGEST_CACHE_FILENAME);
    let mut cache: LocalDigestCache = if cache_path.is_file() {
        fs::read_to_string(&cache_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    } else {
        LocalDigestCache::default()
    };

    let current_actual = extract_digests_from_actual_graph(store)?;
    if !current_actual.is_empty() {
        cache.previous_live_iris = current_actual.keys().cloned().collect();
        for (iri, rec) in current_actual {
            cache.known_entities.insert(iri, rec);
        }
    }

    Ok(cache)
}

/// Persists updated local entity digests inside `<worktree_root>/.grafr/db/entity_digests.json`
/// (strictly inside `.grafr/db/`, never exported to Git).
pub fn persist_post_index_digests(
    worktree_root: &Path,
    mut cache: LocalDigestCache,
    current_entities: &BTreeMap<String, CachedEntityDigest>,
) -> Result<(), RdfError> {
    cache.previous_live_iris = current_entities.keys().cloned().collect();
    for (iri, rec) in current_entities {
        cache.known_entities.insert(iri.clone(), rec.clone());
    }
    let db_dir = worktree_root.join(".grafr/db");
    if db_dir.is_dir()
        && let Ok(serialized) = serde_json::to_string(&cache)
    {
        atomic_write_str(&db_dir.join(DIGEST_CACHE_FILENAME), &serialized)?;
    }
    Ok(())
}

/// Extracts `CachedEntityDigest` records for every `CodeEntity` currently in `urn:grafr:graph:actual`.
pub fn extract_digests_from_actual_graph(
    store: &GrafrStore,
) -> Result<BTreeMap<String, CachedEntityDigest>, StoreError> {
    let actual_quads = store.collect_graph_quads(GraphKind::Actual)?;
    let code_entity_cls = format!("{GR_NAMESPACE}CodeEntity");
    let module_cls = format!("{GR_NAMESPACE}Module");
    let type_cls = format!("{GR_NAMESPACE}TypeDefinition");
    let callable_cls = format!("{GR_NAMESPACE}Callable");
    let endpoint_cls = format!("{GR_NAMESPACE}Endpoint");
    let datastore_cls = format!("{GR_NAMESPACE}DataStore");
    let structural_rel_cls = format!("{GR_NAMESPACE}StructuralRelation");

    let repo_path_pred = format!("{GR_NAMESPACE}repoPath");
    let qualified_name_pred = format!("{GR_NAMESPACE}qualifiedName");
    let signature_pred = format!("{GR_NAMESPACE}signature");
    let body_digest_pred = format!("{GR_NAMESPACE}bodyDigest");
    let interface_fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let rel_source_pred = format!("{GR_NAMESPACE}relationSource");
    let rel_target_pred = format!("{GR_NAMESPACE}relationTarget");
    let rel_kind_pred = format!("{GR_NAMESPACE}relationKind");
    let res_conf_pred = format!("{GR_NAMESPACE}resolutionConfidence");

    #[derive(Default)]
    struct RawEntity {
        is_code_entity: bool,
        types: BTreeSet<String>,
        repo_path: String,
        qualified_name: String,
        signature: String,
        body_digest: String,
        interface_fp: String,
    }

    #[derive(Default)]
    struct RawRel {
        is_rel: bool,
        source: Option<String>,
        target: Option<String>,
        kind: Option<String>,
        confidence: Option<String>,
    }

    let mut entities: BTreeMap<String, RawEntity> = BTreeMap::new();
    let mut relations: BTreeMap<String, RawRel> = BTreeMap::new();

    for q in &actual_quads {
        let NamedOrBlankNode::NamedNode(subj) = &q.subject else {
            continue;
        };
        let s = subj.as_str();
        let p = q.predicate.as_str();

        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(obj) = &q.object {
                let o = obj.as_str();
                if o == structural_rel_cls {
                    relations.entry(s.to_string()).or_default().is_rel = true;
                } else {
                    let ent = entities.entry(s.to_string()).or_default();
                    if o == code_entity_cls {
                        ent.is_code_entity = true;
                    }
                    ent.types.insert(o.to_string());
                }
            }
        } else if p == rel_source_pred {
            if let Term::NamedNode(obj) = &q.object {
                relations.entry(s.to_string()).or_default().source = Some(obj.as_str().to_string());
            }
        } else if p == rel_target_pred {
            if let Term::NamedNode(obj) = &q.object {
                relations.entry(s.to_string()).or_default().target = Some(obj.as_str().to_string());
            }
        } else if p == rel_kind_pred {
            if let Term::Literal(lit) = &q.object {
                relations.entry(s.to_string()).or_default().kind = Some(lit.value().to_string());
            }
        } else if p == res_conf_pred {
            if let Term::Literal(lit) = &q.object {
                relations.entry(s.to_string()).or_default().confidence =
                    Some(lit.value().to_string());
            }
        } else if p == repo_path_pred {
            if let Term::Literal(lit) = &q.object {
                entities.entry(s.to_string()).or_default().repo_path = lit.value().to_string();
            }
        } else if p == qualified_name_pred {
            if let Term::Literal(lit) = &q.object {
                entities.entry(s.to_string()).or_default().qualified_name =
                    lit.value().to_string();
            }
        } else if p == signature_pred {
            if let Term::Literal(lit) = &q.object {
                entities.entry(s.to_string()).or_default().signature = lit.value().to_string();
            }
        } else if p == body_digest_pred {
            if let Term::Literal(lit) = &q.object {
                entities.entry(s.to_string()).or_default().body_digest = lit.value().to_string();
            }
        } else if p == interface_fp_pred
            && let Term::Literal(lit) = &q.object
        {
            entities.entry(s.to_string()).or_default().interface_fp = lit.value().to_string();
        }
    }

    let mut outbound_resolved: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in relations.values() {
        if rel.is_rel
            && rel.confidence.as_deref() == Some("resolved")
            && let (Some(src), Some(kind), Some(dst)) = (&rel.source, &rel.kind, &rel.target)
        {
            outbound_resolved
                .entry(src.clone())
                .or_default()
                .push(format!("{kind}:{dst}"));
        }
    }
    for list in outbound_resolved.values_mut() {
        list.sort();
        list.dedup();
    }

    let mut out = BTreeMap::new();
    for (iri, raw) in entities {
        if !raw.is_code_entity || raw.body_digest.is_empty() {
            continue;
        }
        let kind_group = if raw.types.contains(&module_cls) {
            "module"
        } else if raw.types.contains(&callable_cls) || raw.types.contains(&endpoint_cls) {
            "callable"
        } else if raw.types.contains(&type_cls) {
            "type"
        } else if raw.types.contains(&datastore_cls) {
            "datastore"
        } else {
            "entity"
        }
        .to_string();

        let short_name = raw
            .qualified_name
            .rsplit("::")
            .next()
            .unwrap_or(&raw.qualified_name)
            .to_string();
        let signature_digest = compute_signature_digest(&raw.signature);
        let resolved_rels = outbound_resolved.remove(&iri).unwrap_or_default();

        out.insert(
            iri.clone(),
            CachedEntityDigest {
                entity_iri: iri,
                repo_path: raw.repo_path,
                qualified_name: raw.qualified_name,
                short_name,
                kind_group,
                signature: raw.signature,
                signature_digest,
                body_digest: raw.body_digest,
                interface_fingerprint: raw.interface_fp,
                outbound_resolved_relations: resolved_rels,
            },
        );
    }

    Ok(out)
}

/// Detects moved or renamed `CodeEntity` symbols using local `.grafr/db/` body and signature
/// digests and rewrites affected `gr:SemanticBinding` (`gr:subjectEntity` + deterministic binding
/// IRI) and `gr:implementsConcept` quads across `.grafr/semantic/*.trig` shards.
pub fn relocate_moved_semantic_bindings(
    store: &GrafrStore,
    pre_cache: &LocalDigestCache,
    current_entities: &BTreeMap<String, CachedEntityDigest>,
) -> Result<RelocationSummary, StoreError> {
    let semantic_quads = store.collect_graph_quads(GraphKind::Semantic)?;
    if semantic_quads.is_empty() || pre_cache.known_entities.is_empty() {
        return Ok(RelocationSummary::default());
    }

    let sem_binding_cls = format!("{GR_NAMESPACE}SemanticBinding");
    let subject_entity_pred = format!("{GR_NAMESPACE}subjectEntity");
    let bound_concept_pred = format!("{GR_NAMESPACE}boundConcept");
    let curation_state_pred = format!("{GR_NAMESPACE}curationState");
    let fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let impl_concept_pred = format!("{GR_NAMESPACE}implementsConcept");

    // 1. Check whether any bound entity in `graph:semantic` is missing from `current_entities`.
    let mut missing_bound_entities: BTreeSet<String> = BTreeSet::new();
    for q in &semantic_quads {
        if q.predicate.as_str() == subject_entity_pred
            && let Term::NamedNode(obj) = &q.object
            && !current_entities.contains_key(obj.as_str())
        {
            missing_bound_entities.insert(obj.as_str().to_string());
        } else if q.predicate.as_str() == impl_concept_pred
            && let NamedOrBlankNode::NamedNode(subj) = &q.subject
            && !current_entities.contains_key(subj.as_str())
        {
            missing_bound_entities.insert(subj.as_str().to_string());
        }
    }
    if missing_bound_entities.is_empty() {
        return Ok(RelocationSummary::default());
    }

    // 2. Match all disappeared entities from `previous_live_iris` (plus any missing bound entities
    // known in `pre_cache.known_entities`) against newly appeared entities first, then fallback
    // unclaimed live entities. Matching all co-moved symbols lets us verify whether intra-file
    // Resolved relations were preserved across the move!
    let mut disappeared_iris: BTreeSet<String> = pre_cache
        .previous_live_iris
        .iter()
        .filter(|iri| !current_entities.contains_key(*iri))
        .cloned()
        .collect();
    for missing in &missing_bound_entities {
        if pre_cache.known_entities.contains_key(missing) {
            disappeared_iris.insert(missing.clone());
        }
    }

    let newly_appeared: Vec<&CachedEntityDigest> = current_entities
        .values()
        .filter(|e| !pre_cache.previous_live_iris.contains(&e.entity_iri))
        .collect();

    let mut relocated_map = match_moved_entities(&disappeared_iris, &pre_cache.known_entities, &newly_appeared);

    // Fallback for multi-step `cp` (indexed while both files existed) followed by `rm`:
    let still_missing: BTreeSet<String> = missing_bound_entities
        .iter()
        .filter(|iri| !relocated_map.contains_key(*iri) && pre_cache.known_entities.contains_key(*iri))
        .cloned()
        .collect();
    if !still_missing.is_empty() {
        let already_claimed: BTreeSet<&str> = relocated_map.values().map(String::as_str).collect();
        let fallback_candidates: Vec<&CachedEntityDigest> = current_entities
            .values()
            .filter(|e| !already_claimed.contains(e.entity_iri.as_str()))
            .collect();
        let extra = match_moved_entities(&still_missing, &pre_cache.known_entities, &fallback_candidates);
        relocated_map.extend(extra);
    }

    let any_bound_relocated = missing_bound_entities
        .iter()
        .any(|iri| relocated_map.contains_key(iri));
    if !any_bound_relocated {
        return Ok(RelocationSummary::default());
    }

    // 3. Group `graph:semantic` quads by subject so bindings can be deterministically rewritten
    // and deduplicated (`curated` winning over `inferred` on target collisions).
    #[derive(Clone, Default)]
    struct ParsedBinding {
        is_binding: bool,
        subject_entity: Option<String>,
        bound_concept: Option<String>,
        curation_state: Option<String>,
        fingerprint: Option<String>,
        quads: Vec<Quad>,
    }

    let mut binding_map: BTreeMap<String, ParsedBinding> = BTreeMap::new();
    let mut non_binding_quads: Vec<Quad> = Vec::new();

    // First identify all subjects that are `a gr:SemanticBinding`.
    let mut binding_subjects: BTreeSet<String> = BTreeSet::new();
    for q in &semantic_quads {
        if q.predicate.as_str() == RDF_TYPE_IRI
            && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                (&q.subject, &q.object)
            && obj.as_str() == sem_binding_cls
        {
            binding_subjects.insert(subj.as_str().to_string());
        }
    }

    for q in &semantic_quads {
        if let NamedOrBlankNode::NamedNode(subj) = &q.subject
            && binding_subjects.contains(subj.as_str())
        {
            let entry = binding_map.entry(subj.as_str().to_string()).or_default();
            entry.is_binding = true;
            let p = q.predicate.as_str();
            if p == subject_entity_pred {
                if let Term::NamedNode(obj) = &q.object {
                    entry.subject_entity = Some(obj.as_str().to_string());
                }
            } else if p == bound_concept_pred {
                if let Term::NamedNode(obj) = &q.object {
                    entry.bound_concept = Some(obj.as_str().to_string());
                }
            } else if p == curation_state_pred {
                if let Term::Literal(lit) = &q.object {
                    entry.curation_state = Some(lit.value().to_string());
                }
            } else if p == fp_pred
                && let Term::Literal(lit) = &q.object
            {
                entry.fingerprint = Some(lit.value().to_string());
            }
            entry.quads.push(q.clone());
        } else {
            non_binding_quads.push(q.clone());
        }
    }

    let semantic_graph = GraphKind::Semantic.named_node();
    let p_subject_entity = gr_node("subjectEntity");
    let p_interface_fp = gr_node("interfaceFingerprint");

    let mut final_bindings_by_pair: BTreeMap<(String, String), (bool, Vec<Quad>)> = BTreeMap::new();
    let mut orphan_binding_quads: Vec<Quad> = Vec::new();
    let mut rewritten_bindings = 0usize;
    let mut bound_relocations_used: BTreeMap<String, String> = BTreeMap::new();

    for (_old_b_iri, b) in binding_map {
        let (Some(subj_ent), Some(concept)) = (&b.subject_entity, &b.bound_concept) else {
            orphan_binding_quads.extend(b.quads);
            continue;
        };

        let is_curated = b.curation_state.as_deref() == Some("curated");

        if let Some(new_ent_iri) = relocated_map.get(subj_ent) {
            rewritten_bindings += 1;
            bound_relocations_used.insert(subj_ent.clone(), new_ent_iri.clone());

            let new_binding_node = semantic_binding_iri(new_ent_iri, concept);
            let new_ent_node = NamedNode::new(new_ent_iri.clone()).expect("valid relocated entity IRI");

            let refresh_fp = match (
                pre_cache.known_entities.get(subj_ent),
                current_entities.get(new_ent_iri),
                &b.fingerprint,
            ) {
                (Some(old_rec), Some(new_rec), Some(bound_fp))
                    if bound_fp == &old_rec.interface_fingerprint
                        && is_contract_preserved_across_move(old_rec, new_rec, &relocated_map) =>
                {
                    Some(new_rec.interface_fingerprint.clone())
                }
                _ => None,
            };

            let mut rewritten_quads = Vec::with_capacity(b.quads.len());
            for q in b.quads {
                let p = q.predicate.as_str();
                if p == subject_entity_pred {
                    rewritten_quads.push(Quad::new(
                        new_binding_node.clone(),
                        p_subject_entity.clone(),
                        new_ent_node.clone(),
                        semantic_graph.clone(),
                    ));
                } else if p == fp_pred {
                    let fp_val = refresh_fp
                        .as_deref()
                        .or(b.fingerprint.as_deref())
                        .unwrap_or("");
                    rewritten_quads.push(Quad::new(
                        new_binding_node.clone(),
                        p_interface_fp.clone(),
                        Literal::new_simple_literal(fp_val),
                        semantic_graph.clone(),
                    ));
                } else {
                    rewritten_quads.push(Quad::new(
                        new_binding_node.clone(),
                        q.predicate,
                        q.object,
                        semantic_graph.clone(),
                    ));
                }
            }

            let pair_key = (new_ent_iri.clone(), concept.clone());
            match final_bindings_by_pair.get(&pair_key) {
                Some((existing_curated, _)) if *existing_curated && !is_curated => {}
                _ => {
                    final_bindings_by_pair.insert(pair_key, (is_curated, rewritten_quads));
                }
            }
        } else {
            let pair_key = (subj_ent.clone(), concept.clone());
            match final_bindings_by_pair.get(&pair_key) {
                Some((existing_curated, _)) if *existing_curated && !is_curated => {}
                _ => {
                    final_bindings_by_pair.insert(pair_key, (is_curated, b.quads));
                }
            }
        }
    }

    // Rewrite `<old_entity> gr:implementsConcept <concept>` (and any other entity-subject quads in `graph:semantic`).
    let mut updated_quads = Vec::with_capacity(semantic_quads.len());
    for (_, quads) in final_bindings_by_pair.into_values() {
        updated_quads.extend(quads);
    }
    updated_quads.extend(orphan_binding_quads);

    for q in non_binding_quads {
        if let NamedOrBlankNode::NamedNode(ref subj) = q.subject
            && let Some(new_ent_iri) = relocated_map.get(subj.as_str())
        {
            bound_relocations_used.insert(subj.as_str().to_string(), new_ent_iri.clone());
            let new_subj = NamedNode::new(new_ent_iri.clone()).expect("valid relocated entity IRI");
            updated_quads.push(Quad::new(
                new_subj,
                q.predicate,
                q.object,
                semantic_graph.clone(),
            ));
        } else {
            updated_quads.push(q);
        }
    }

    updated_quads.sort_by(cmp_quads);
    updated_quads.dedup();

    if updated_quads != semantic_quads {
        store.replace_named_graph(GraphKind::Semantic, &updated_quads)?;
        store.write_through_semantic(&updated_quads)?;
    }

    Ok(RelocationSummary {
        relocated_entities: bound_relocations_used,
        rewritten_bindings,
    })
}

fn match_moved_entities(
    missing_iris: &BTreeSet<String>,
    known_entities: &BTreeMap<String, CachedEntityDigest>,
    candidates: &[&CachedEntityDigest],
) -> BTreeMap<String, String> {
    if missing_iris.is_empty() || candidates.is_empty() {
        return BTreeMap::new();
    }

    // Score all plausible `(score, old_iri, new_iri)` pairs and assign greedily from highest confidence down.
    let mut scored_pairs: Vec<(u32, String, String)> = Vec::new();

    for old_iri in missing_iris {
        let Some(old) = known_entities.get(old_iri) else {
            continue;
        };
        for cand in candidates {
            if cand.entity_iri == old.entity_iri || cand.kind_group != old.kind_group {
                continue;
            }
            if let Some(score) = score_relocation_pair(old, cand) {
                scored_pairs.push((score, old.entity_iri.clone(), cand.entity_iri.clone()));
            }
        }
    }

    scored_pairs.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut assigned_old = BTreeSet::new();
    let mut assigned_new = BTreeSet::new();
    let mut result = BTreeMap::new();

    for (_score, old_iri, new_iri) in scored_pairs {
        if assigned_old.contains(&old_iri) || assigned_new.contains(&new_iri) {
            continue;
        }
        // Check for exact tie ambiguity on this `old_iri` or `new_iri`?
        assigned_old.insert(old_iri.clone());
        assigned_new.insert(new_iri.clone());
        result.insert(old_iri, new_iri);
    }

    result
}

fn score_relocation_pair(old: &CachedEntityDigest, cand: &CachedEntityDigest) -> Option<u32> {
    let same_body = old.body_digest == cand.body_digest;
    let same_sig = old.signature_digest == cand.signature_digest;
    let same_qualified = old.qualified_name == cand.qualified_name;
    let same_short = old.short_name == cand.short_name;
    let trivial_body = is_trivial_body_digest(&old.body_digest);

    let base = if same_body && same_sig {
        300
    } else if same_body && (!trivial_body || same_qualified || same_short) {
        200
    } else if same_sig && (same_qualified || same_short) {
        100
    } else {
        return None;
    };

    let mut bonus = 0u32;
    if same_qualified {
        bonus += 20;
    } else if same_short {
        bonus += 10;
    }
    if file_basename(&old.repo_path) == file_basename(&cand.repo_path) {
        bonus += 5;
    }

    Some(base + bonus)
}

fn is_contract_preserved_across_move(
    old_rec: &CachedEntityDigest,
    new_rec: &CachedEntityDigest,
    relocated_map: &BTreeMap<String, String>,
) -> bool {
    let sig_preserved = if old_rec.kind_group == "module" {
        old_rec.signature == format!("module {}", old_rec.repo_path)
            && new_rec.signature == format!("module {}", new_rec.repo_path)
    } else {
        old_rec.signature == new_rec.signature
    };
    if !sig_preserved {
        return false;
    }

    let mut mapped_old_rels: Vec<String> = old_rec
        .outbound_resolved_relations
        .iter()
        .map(|entry| {
            if let Some((kind, target)) = entry.split_once(':')
                && let Some(new_target) = relocated_map.get(target)
            {
                format!("{kind}:{new_target}")
            } else {
                entry.clone()
            }
        })
        .collect();
    mapped_old_rels.sort();
    mapped_old_rels.dedup();

    mapped_old_rels == new_rec.outbound_resolved_relations
}

fn compute_signature_digest(signature: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:signature:v1\0");
    hasher.update(signature.as_bytes());
    let hex = hasher.finalize().to_hex();
    format!("blake3:{}", &hex[..32])
}

fn is_trivial_body_digest(body_digest: &str) -> bool {
    for trivial in ["", "{}", "{ }", "pass", "return;", ";"] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"grafr:body:v1\0");
        hasher.update(trivial.as_bytes());
        let hex = hasher.finalize().to_hex();
        if body_digest == format!("blake3:{}", &hex[..32]) {
            return true;
        }
    }
    false
}

fn file_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

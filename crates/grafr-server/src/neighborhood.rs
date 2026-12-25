//! 1–2 hop architectural neighborhood (`GET /api/v1/graph/neighborhood`) combining
//! structural relations, cross-language `ContractLink`s, `DomainConcept`s & `SemanticBinding`s,
//! active `ChangeOperation`s, SHACL violations, and live status badges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::{code_entity_iri, domain_concept_iri, module_iri, normalize_repo_path};
use grafr_mcp::context::{
    AffectedCallerSummary, ContextBindingSummary, ContextContractLink, ContextEntitySummary,
    ContextExternalSymbolSummary, ContextRelationSummary, DomainConceptDetail,
};
use grafr_verify::plan::EvaluatedPlanOperation;
use grafr_verify::report::ShaclViolation;
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::graph::{WorkspaceGraphSnapshot, bad_request, internal_error, ordered_badges};

const fn default_neighborhood_hops() -> usize {
    1
}

#[derive(Debug, Deserialize)]
pub struct NeighborhoodQueryParams {
    #[serde(alias = "target", alias = "uri")]
    pub iri: String,
    #[serde(default = "default_neighborhood_hops", alias = "depth")]
    pub hops: usize,
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeighborhoodEntity {
    #[serde(flatten)]
    pub summary: ContextEntitySummary,
    pub badges: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeighborhoodResponse {
    pub iri: String,
    pub resolved_target_kind: String,
    pub hops: usize,
    pub include_heuristic: bool,
    pub seed_entities: Vec<String>,
    pub entities: Vec<NeighborhoodEntity>,
    pub external_symbols: Vec<ContextExternalSymbolSummary>,
    pub relations: Vec<ContextRelationSummary>,
    pub contract_links: Vec<ContextContractLink>,
    pub inbound_callers: Vec<AffectedCallerSummary>,
    pub domain_concepts: Vec<DomainConceptDetail>,
    pub active_change_operations: Vec<EvaluatedPlanOperation>,
    pub shacl_violations: Vec<ShaclViolation>,
    pub badges_by_iri: BTreeMap<String, Vec<String>>,
}

pub async fn get_neighborhood(
    State(state): State<ServerState>,
    Query(params): Query<NeighborhoodQueryParams>,
) -> Response {
    let target = params.iri.trim().to_string();
    if target.is_empty() {
        return bad_request("`iri` query parameter must not be empty");
    }
    let hops = params.hops.min(3);
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let snap = cache.get_or_load(&handle, include_heuristic)?;
        build_neighborhood_from_snapshot(&snap, &target, hops, include_heuristic)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => {
            if msg.contains("did not match any") {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": msg })),
                )
                    .into_response()
            } else {
                bad_request(&msg)
            }
        }
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn build_neighborhood_from_snapshot(
    snap: &WorkspaceGraphSnapshot,
    target: &str,
    hops: usize,
    include_heuristic: bool,
) -> Result<NeighborhoodResponse, String> {
    let trimmed_target = target.trim();
    if trimmed_target.is_empty() {
        return Err("`target` must not be empty".to_string());
    }

    let candidate_concept_iri = if trimmed_target.starts_with("urn:grafr:concept:") {
        Some(trimmed_target.to_string())
    } else if !trimmed_target.contains('/')
        && !trimmed_target.contains('#')
        && !trimmed_target.starts_with("urn:")
    {
        let slug_iri = domain_concept_iri(trimmed_target).as_str().to_string();
        snap.concepts.contains_key(&slug_iri).then_some(slug_iri)
    } else {
        None
    };

    let (resolved_target_kind, mut seed_entities, seed_concept_iri) = if let Some(c_iri) =
        candidate_concept_iri
        && snap.concepts.contains_key(&c_iri)
    {
        let mut seeds = BTreeSet::new();
        if let Some(bound) = snap.entities_by_concept.get(&c_iri) {
            for ent in bound {
                if snap.entities.contains_key(ent) {
                    seeds.insert(ent.clone());
                }
            }
        }
        // Also include entities bound to direct narrower child concepts of `c_iri`.
        if let Some(children) = snap.concept_children.get(&c_iri) {
            for child_iri in children {
                if let Some(bound) = snap.entities_by_concept.get(child_iri) {
                    for ent in bound {
                        if snap.entities.contains_key(ent) {
                            seeds.insert(ent.clone());
                        }
                    }
                }
            }
        }
        (
            "domain_concept".to_string(),
            seeds.into_iter().collect::<Vec<_>>(),
            Some(c_iri),
        )
    } else {
        let direct_entity = if snap.entities.contains_key(trimmed_target)
            || snap.external_symbols.contains_key(trimmed_target)
        {
            Some(trimmed_target.to_string())
        } else if let Some((p, sym)) = trimmed_target.split_once('#') {
            let candidate = code_entity_iri(p, sym).as_str().to_string();
            snap.entities.contains_key(&candidate).then_some(candidate)
        } else {
            None
        };

        if let Some(ent_iri) = direct_entity {
            let mut seeds = vec![ent_iri.clone()];
            if let Some(children) = snap.module_children.get(&ent_iri) {
                for child in children {
                    if !seeds.contains(child) {
                        seeds.push(child.clone());
                    }
                }
            }
            ("code_entity".to_string(), seeds, None)
        } else {
            let norm_path = normalize_repo_path(trimmed_target);
            let dir_prefix = format!("{norm_path}/");
            let path_matches: Vec<String> = snap
                .entities
                .values()
                .filter(|e| e.repo_path == norm_path || e.repo_path.starts_with(&dir_prefix))
                .map(|e| e.iri.clone())
                .collect();

            if path_matches.is_empty() {
                return Err(format!(
                    "target '{trimmed_target}' did not match any DomainConcept, CodeEntity, or repository path"
                ));
            }
            ("repo_path".to_string(), path_matches, None)
        }
    };

    seed_entities.sort();
    seed_entities.dedup();
    let seed_set: BTreeSet<String> = seed_entities.iter().cloned().collect();

    // Bidirectional k-hop BFS across StructuralRelations and cross-boundary ContractLinks.
    let mut visited: BTreeSet<String> = seed_set.clone();
    let mut queue: VecDeque<(String, usize)> =
        seed_entities.iter().map(|s| (s.clone(), 0usize)).collect();

    while let Some((curr, depth)) = queue.pop_front() {
        if depth >= hops {
            continue;
        }
        if let Some(idxs) = snap.outbound_struct_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.structural_edges[i].target_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.inbound_struct_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.structural_edges[i].source_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.outbound_contract_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.contract_edges[i].target_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.contract_edges[i].source_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
    }

    let mut neighborhood_iris = BTreeSet::new();
    let mut badges_by_iri = BTreeMap::new();
    let mut entities = Vec::new();
    let mut referenced_concepts = BTreeSet::new();
    if let Some(c_iri) = seed_concept_iri {
        referenced_concepts.insert(c_iri);
    }

    for iri in &visited {
        let Some(raw_ent) = snap.entities.get(iri) else {
            continue;
        };
        let semantic_bindings: Vec<ContextBindingSummary> = snap
            .bindings_by_entity
            .get(iri)
            .map(|list| {
                list.iter()
                    .map(|b| {
                        referenced_concepts.insert(b.concept_iri.clone());
                        ContextBindingSummary {
                            binding_iri: b.binding_iri.clone(),
                            concept_iri: b.concept_iri.clone(),
                            concept_pref_label: snap
                                .concepts
                                .get(&b.concept_iri)
                                .map(|c| c.pref_label.clone()),
                            curation_state: b.curation_state.clone(),
                            drift_state: b.drift_state.clone(),
                            interface_fingerprint: b.interface_fingerprint.clone(),
                            attributed_to: b.attributed_to.clone(),
                            rationale: b.rationale.clone(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let ent = ContextEntitySummary {
            entity_iri: raw_ent.iri.clone(),
            entity_kind: raw_ent.entity_kind.clone(),
            repo_path: raw_ent.repo_path.clone(),
            qualified_name: raw_ent.qualified_name.clone(),
            language: raw_ent.language.clone(),
            visibility: raw_ent.visibility.clone(),
            signature: raw_ent.signature.clone(),
            interface_fingerprint: raw_ent.interface_fingerprint.clone(),
            doc_summary: raw_ent.doc_summary.clone(),
            start_line: raw_ent.start_line,
            end_line: raw_ent.end_line,
            architectural_roles: raw_ent.roles.iter().cloned().collect(),
            contract_keys: raw_ent.contract_keys.iter().cloned().collect(),
            semantic_bindings,
        };

        neighborhood_iris.insert(ent.entity_iri.clone());
        if !ent.repo_path.is_empty() {
            neighborhood_iris.insert(module_iri(&ent.repo_path).as_str().to_string());
        }
        let badge_set = if ent.entity_kind == "Module" {
            snap.module_badges
                .get(&ent.entity_iri)
                .or_else(|| snap.entity_badges.get(&ent.entity_iri))
        } else {
            snap.entity_badges.get(&ent.entity_iri)
        };
        let badges = ordered_badges(badge_set);
        badges_by_iri.insert(ent.entity_iri.clone(), badges.clone());
        entities.push(NeighborhoodEntity {
            summary: ent,
            badges,
        });
    }

    let mut external_symbols = Vec::new();
    for iri in &visited {
        if let Some(ext) = snap.external_symbols.get(iri) {
            neighborhood_iris.insert(iri.clone());
            external_symbols.push(ContextExternalSymbolSummary {
                symbol_iri: iri.clone(),
                ecosystem: ext.ecosystem.clone(),
                package_name: ext.package_name.clone(),
                qualified_name: ext.qualified_name.clone(),
            });
        }
    }

    let mut relations_set = BTreeSet::new();
    let mut contract_links_set = BTreeSet::new();
    for src in &visited {
        if let Some(idxs) = snap.outbound_struct_adj.get(src) {
            for &i in idxs {
                let r = &snap.structural_edges[i];
                if visited.contains(&r.target_iri) {
                    relations_set.insert(ContextRelationSummary {
                        source_iri: r.source_iri.clone(),
                        target_iri: r.target_iri.clone(),
                        relation_kind: r.kind.clone(),
                        resolution_confidence: r.confidence.clone(),
                    });
                }
            }
        }
        if let Some(idxs) = snap.outbound_contract_adj.get(src) {
            for &i in idxs {
                let c = &snap.contract_edges[i];
                if visited.contains(&c.target_iri) {
                    contract_links_set.insert(ContextContractLink {
                        source_iri: c.source_iri.clone(),
                        target_iri: c.target_iri.clone(),
                        shared_contract_keys: c.contract_keys.clone(),
                    });
                }
            }
        }
    }
    let relations: Vec<ContextRelationSummary> = relations_set.into_iter().collect();
    let contract_links: Vec<ContextContractLink> = contract_links_set.into_iter().collect();

    let mut inbound_callers_set = BTreeSet::new();
    for dst in &seed_set {
        if let Some(idxs) = snap.inbound_struct_adj.get(dst) {
            for &i in idxs {
                let r = &snap.structural_edges[i];
                if r.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&r.source_iri)
                {
                    inbound_callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: r.kind.clone(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(dst) {
            for &i in idxs {
                let c = &snap.contract_edges[i];
                if c.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&c.source_iri)
                {
                    inbound_callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: "communicatesVia".to_string(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
    }
    let inbound_callers: Vec<AffectedCallerSummary> = inbound_callers_set.into_iter().collect();

    let mut domain_concepts = Vec::new();
    for c_iri in referenced_concepts {
        let Some(rec) = snap.concepts.get(&c_iri) else {
            continue;
        };
        let bound_entities: Vec<String> = snap
            .entities_by_concept
            .get(&c_iri)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        neighborhood_iris.insert(c_iri.clone());
        badges_by_iri.insert(
            c_iri.clone(),
            ordered_badges(snap.concept_badges.get(&c_iri)),
        );
        domain_concepts.push(DomainConceptDetail {
            concept_iri: c_iri,
            pref_label: rec.pref_label.clone(),
            alt_labels: rec.alt_labels.clone(),
            definition: rec.definition.clone(),
            broader_iris: rec.broader_iris.clone(),
            curation_state: rec.curation_state.clone(),
            bound_entity_count: bound_entities.len(),
            bound_entities,
        });
    }

    let matches_neighborhood = |candidate: &str| -> bool {
        if neighborhood_iris.contains(candidate) {
            return true;
        }
        if !candidate.contains('#') && candidate.starts_with("urn:grafr:entity:") {
            let slash = format!("{candidate}/");
            let hash = format!("{candidate}#");
            return neighborhood_iris
                .iter()
                .any(|iri| iri.starts_with(&slash) || iri.starts_with(&hash));
        }
        false
    };

    let active_change_operations: Vec<EvaluatedPlanOperation> = snap
        .plan_status
        .operations
        .iter()
        .filter(|op| {
            if op
                .bound_concept
                .as_deref()
                .is_some_and(|c| neighborhood_iris.contains(c))
            {
                return true;
            }
            if op
                .repo_path
                .as_deref()
                .is_some_and(|rp| matches_neighborhood(module_iri(rp).as_str()))
            {
                return true;
            }
            for ep in [
                Some(op.operation_iri.as_str()),
                op.target_entity.as_deref(),
                op.realized_by.as_deref(),
                op.resolved_entity_iri.as_deref(),
                op.relation_source.as_deref(),
                op.resolved_source_iri.as_deref(),
                op.relation_target.as_deref(),
                op.resolved_target_iri.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if matches_neighborhood(ep) {
                    return true;
                }
            }
            op.violating_relations.iter().any(|vr| {
                matches_neighborhood(&vr.source_iri) || matches_neighborhood(&vr.target_iri)
            })
        })
        .cloned()
        .collect();

    let shacl_violations: Vec<ShaclViolation> = snap
        .shacl_violations
        .iter()
        .filter(|v| {
            matches_neighborhood(&v.focus_node)
                || v.value.as_deref().is_some_and(matches_neighborhood)
        })
        .cloned()
        .collect();

    Ok(NeighborhoodResponse {
        iri: trimmed_target.to_string(),
        resolved_target_kind,
        hops,
        include_heuristic,
        seed_entities,
        entities,
        external_symbols,
        relations,
        contract_links,
        inbound_callers,
        domain_concepts,
        active_change_operations,
        shacl_violations,
        badges_by_iri,
    })
}

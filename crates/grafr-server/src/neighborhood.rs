//! 1–2 hop architectural neighborhood (`GET /api/v1/graph/neighborhood`) combining
//! structural relations, cross-language `ContractLink`s, `DomainConcept`s & `SemanticBinding`s,
//! active `ChangeOperation`s, SHACL violations, and live status badges.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::module_iri;
use grafr_mcp::context::{
    AffectedCallerSummary, ContextContractLink, ContextEntitySummary, ContextExternalSymbolSummary,
    ContextRelationSummary, DomainConceptDetail, get_semantic_context_in_store,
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

    let res = tokio::task::spawn_blocking(move || {
        let snap = WorkspaceGraphSnapshot::load(&handle, include_heuristic)?;
        let ctx = handle.with_store(false, |store| {
            get_semantic_context_in_store(store, &target, hops, include_heuristic)
        })?;

        let mut neighborhood_iris = BTreeSet::new();
        let mut badges_by_iri = BTreeMap::new();
        let mut entities = Vec::with_capacity(ctx.entities.len());

        for ent in ctx.entities {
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

        for ext in &ctx.external_symbols {
            neighborhood_iris.insert(ext.symbol_iri.clone());
        }
        for concept in &ctx.domain_concepts {
            neighborhood_iris.insert(concept.concept_iri.clone());
            badges_by_iri.insert(
                concept.concept_iri.clone(),
                ordered_badges(snap.concept_badges.get(&concept.concept_iri)),
            );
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
            .into_iter()
            .filter(|v| {
                matches_neighborhood(&v.focus_node)
                    || v.value.as_deref().is_some_and(&matches_neighborhood)
            })
            .collect();

        Ok::<NeighborhoodResponse, String>(NeighborhoodResponse {
            iri: ctx.target,
            resolved_target_kind: ctx.resolved_target_kind,
            hops: ctx.hops,
            include_heuristic: ctx.include_heuristic,
            seed_entities: ctx.seed_entities,
            entities,
            external_symbols: ctx.external_symbols,
            relations: ctx.relations,
            contract_links: ctx.contract_links,
            inbound_callers: ctx.inbound_callers,
            domain_concepts: ctx.domain_concepts,
            active_change_operations,
            shacl_violations,
            badges_by_iri,
        })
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

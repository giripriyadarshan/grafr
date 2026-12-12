//! Write-through mutation and Dual/Three-Stage Verification REST endpoints:
//! - `GET /api/v1/plan` & `POST /api/v1/plan/mutate`
//! - `POST /api/v1/semantic/enrich`
//! - `POST /api/v1/semantic/curate`
//! - `GET /api/v1/shapes` & `POST /api/v1/shapes/template`
//! - `POST /api/v1/verify/run`

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::daemon::protocol::CachedVerificationSummary;
use grafr_mcp::context::{ReconciliationPlanReport, get_reconciliation_plan_in_store};
use grafr_semantic::SemanticError;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::curate::{curate_merge, curate_promote, curate_reject};
use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
use grafr_verify::behavioral::evaluate_behavioral_gate;
use grafr_verify::governance::evaluate_governance_integrity;
use grafr_verify::plan::{
    ForbidRelationSpec, IntentSpecInput, PlanBackend, PlanMutation, PlanMutationOutcome,
    RequireEntitySpec, RequireRelationSpec, apply_plan_mutation,
};
use grafr_verify::report::{VerificationOptions, VerificationReport, VerifyError};
use grafr_verify::shacl_gate::{execute_prepared_semantic_gate, prepare_semantic_gate_inputs};
use grafr_verify::shapes::{
    ForbiddenDependencyTarget, ShapeTemplate, install_shape_template, list_worktree_shapes,
};
use grafr_verify::{VerifyBackend, skipped_report_on_governance_failure};
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::graph::{bad_request, internal_error};

#[derive(Debug, Default, Deserialize)]
pub struct GetPlanQueryParams {
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlanMutateRequest {
    #[serde(alias = "require_entity")]
    AddRequireEntity(RequireEntitySpec),

    #[serde(alias = "require_relation")]
    AddRequireRelation {
        #[serde(default)]
        operation_iri: Option<String>,
        #[serde(alias = "from")]
        source: String,
        #[serde(alias = "to")]
        target: String,
        #[serde(default, alias = "kind")]
        relation_kind: Option<String>,
        #[serde(default, alias = "intent")]
        intent_prompt: Option<String>,
    },

    #[serde(alias = "forbid_relation")]
    AddForbidRelation {
        #[serde(default)]
        operation_iri: Option<String>,
        #[serde(alias = "from")]
        source: String,
        #[serde(alias = "to")]
        target: String,
        #[serde(default, alias = "kind")]
        relation_kind: Option<String>,
        #[serde(default, alias = "intent")]
        intent_prompt: Option<String>,
    },

    #[serde(alias = "intent_spec")]
    AddIntentSpec {
        #[serde(default)]
        operation_iri: Option<String>,
        #[serde(default, alias = "target")]
        target_entity: Option<String>,
        #[serde(default, alias = "concept")]
        bound_concept: Option<String>,
        #[serde(alias = "prompt")]
        intent_prompt: String,
    },

    #[serde(alias = "bind", alias = "realized_by")]
    BindOperation {
        #[serde(alias = "operation")]
        operation_iri: String,
        #[serde(alias = "realized_by", alias = "entity")]
        realized_entity_iri: String,
    },

    #[serde(alias = "remove")]
    RemoveOperation {
        #[serde(alias = "operation")]
        operation_iri: String,
    },

    #[serde(alias = "complete", alias = "clear")]
    CompletePlan {
        #[serde(default)]
        force: bool,
        #[serde(default)]
        include_heuristic: bool,
    },
}

impl From<PlanMutateRequest> for PlanMutation {
    fn from(req: PlanMutateRequest) -> Self {
        match req {
            PlanMutateRequest::AddRequireEntity(spec) => Self::AddRequireEntity(spec),
            PlanMutateRequest::AddRequireRelation {
                operation_iri,
                source,
                target,
                relation_kind,
                intent_prompt,
            } => Self::AddRequireRelation(RequireRelationSpec {
                operation_iri,
                source,
                target,
                relation_kind,
                intent_prompt,
            }),
            PlanMutateRequest::AddForbidRelation {
                operation_iri,
                source,
                target,
                relation_kind,
                intent_prompt,
            } => Self::AddForbidRelation(ForbidRelationSpec {
                operation_iri,
                source,
                target,
                relation_kind,
                intent_prompt,
            }),
            PlanMutateRequest::AddIntentSpec {
                operation_iri,
                target_entity,
                bound_concept,
                intent_prompt,
            } => Self::AddIntentSpec(IntentSpecInput {
                operation_iri,
                target_entity,
                bound_concept,
                intent_prompt,
            }),
            PlanMutateRequest::BindOperation {
                operation_iri,
                realized_entity_iri,
            } => Self::BindOperation {
                operation_iri,
                realized_entity_iri,
            },
            PlanMutateRequest::RemoveOperation { operation_iri } => {
                Self::RemoveOperation { operation_iri }
            }
            PlanMutateRequest::CompletePlan {
                force,
                include_heuristic,
            } => Self::CompletePlan {
                force,
                include_heuristic,
            },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PlanMutateResponse {
    pub outcome: PlanMutationOutcome,
    pub plan: ReconciliationPlanReport,
}

pub async fn get_plan(
    State(state): State<ServerState>,
    Query(params): Query<GetPlanQueryParams>,
) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        handle.with_store(false, |store| {
            store
                .reload_canonical_graphs()
                .map_err(|e| e.to_string())?;
            indexer.index_worktree(&root, store)?;
            get_reconciliation_plan_in_store(&root, store, params.include_heuristic)
        })
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn mutate_plan(
    State(state): State<ServerState>,
    Json(req): Json<PlanMutateRequest>,
) -> Response {
    let mutation: PlanMutation = req.into();
    let handle = state.handle.clone();

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        let (outcome, plan) = handle
            .with_store(false, |store| {
                let backend = PlanBackend::Store {
                    store,
                    indexer: indexer.as_ref(),
                };
                let outcome = apply_plan_mutation(&root, &backend, mutation)
                    .map_err(|e| format!("__verify_err__:{e}"))?;
                store
                    .reload_canonical_graphs()
                    .map_err(|e| e.to_string())?;
                indexer.index_worktree(&root, store)?;
                let plan = get_reconciliation_plan_in_store(&root, store, false)?;
                Ok((outcome, plan))
            })
            .map_err(|e| {
                if let Some(rest) = e.strip_prefix("__verify_err__:") {
                    (StatusCode::BAD_REQUEST, rest.to_string())
                } else {
                    (StatusCode::INTERNAL_SERVER_ERROR, e)
                }
            })?;

        handle.broadcast_event(
            "plan_updated",
            serde_json::json!({
                "outcome": outcome,
                "active": plan.active,
                "all_satisfied": plan.all_satisfied,
                "total_operations": plan.total_operations,
                "unsatisfied_count": plan.unsatisfied_count,
            }),
        );

        Ok::<PlanMutateResponse, (StatusCode, String)>(PlanMutateResponse { outcome, plan })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SemanticEnrichRequest {
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default, alias = "scope", alias = "module")]
    pub module_prefix: Option<String>,
    #[serde(default)]
    pub drifted_only: bool,
}

pub async fn enrich_semantics(
    State(state): State<ServerState>,
    body: Option<Json<SemanticEnrichRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let options = EnrichOptions {
        provider_override: req.provider,
        model_override: req.model,
        endpoint_override: req.endpoint,
        module_prefix: req.module_prefix,
        drifted_only: req.drifted_only,
        dry_run: req.dry_run,
    };

    let root = state.handle.worktree_root().to_path_buf();
    let backend = SemanticBackend::DaemonHandle(&state.handle);
    let injected = state.adapters.llm_provider.as_deref();
    let secret_store = state.adapters.secret_store.as_ref();

    match run_enrichment(&root, &backend, &options, secret_store, injected).await {
        Ok(report) => {
            if !report.dry_run {
                state.handle.broadcast_event(
                    "semantic_updated",
                    serde_json::json!({
                        "action": "enrich",
                        "proposed_concepts_written": report.proposed_concepts_written,
                        "proposed_bindings_written": report.proposed_bindings_written,
                    }),
                );
            }
            (StatusCode::OK, Json(report)).into_response()
        }
        Err(err) => semantic_error_to_response(err),
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SemanticCurateRequest {
    Promote {
        #[serde(default)]
        targets: Vec<String>,
        #[serde(default, alias = "target")]
        iri: Option<String>,
        #[serde(default)]
        all: bool,
    },
    Reject {
        #[serde(default)]
        targets: Vec<String>,
        #[serde(default, alias = "target")]
        iri: Option<String>,
        #[serde(default)]
        all_inferred: bool,
        #[serde(default)]
        force: bool,
    },
    Merge {
        #[serde(alias = "source", alias = "source_concept")]
        source_concept_iri: String,
        #[serde(alias = "target", alias = "target_concept")]
        target_concept_iri: String,
    },
}

pub async fn curate_semantics(
    State(state): State<ServerState>,
    Json(req): Json<SemanticCurateRequest>,
) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let backend = SemanticBackend::DaemonHandle(&handle);

        let payload = match req {
            SemanticCurateRequest::Promote {
                mut targets,
                iri,
                all,
            } => {
                if let Some(single) = iri {
                    targets.push(single);
                }
                let report = curate_promote(&root, &backend, &targets, all)?;
                serde_json::json!({
                    "action": "promote",
                    "promoted_concepts": report.promoted_concepts,
                    "promoted_bindings": report.promoted_bindings,
                })
            }
            SemanticCurateRequest::Reject {
                mut targets,
                iri,
                all_inferred,
                force,
            } => {
                if let Some(single) = iri {
                    targets.push(single);
                }
                let report = curate_reject(&root, &backend, &targets, all_inferred, force)?;
                serde_json::json!({
                    "action": "reject",
                    "rejected_concepts": report.rejected_concepts,
                    "rejected_bindings": report.rejected_bindings,
                })
            }
            SemanticCurateRequest::Merge {
                source_concept_iri,
                target_concept_iri,
            } => {
                let report =
                    curate_merge(&root, &backend, &source_concept_iri, &target_concept_iri)?;
                serde_json::json!({
                    "action": "merge",
                    "source_concept": report.source_concept,
                    "target_concept": report.target_concept,
                    "preserved_alt_labels": report.preserved_alt_labels,
                    "rewritten_bindings": report.rewritten_bindings,
                })
            }
        };

        handle.broadcast_event("semantic_updated", payload.clone());
        Ok::<serde_json::Value, SemanticError>(payload)
    })
    .await;

    match res {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(err)) => semantic_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn semantic_error_to_response(err: SemanticError) -> Response {
    let status = match &err {
        SemanticError::CurationProtected(_) => StatusCode::CONFLICT,
        SemanticError::InvalidInput(_)
        | SemanticError::Rdf(_)
        | SemanticError::Config(_)
        | SemanticError::Llm(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(serde_json::json!({ "error": err.to_string() }))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct InstallShapeTemplateRequest {
    pub template: String,
    #[serde(default, alias = "from_prefix")]
    pub from: Option<String>,
    #[serde(default, alias = "to_prefix", alias = "module_prefix")]
    pub to: Option<String>,
    #[serde(default, alias = "external_package", alias = "to_package")]
    pub to_external: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
}

pub async fn get_shapes(State(state): State<ServerState>) -> Response {
    let root = state.handle.worktree_root().to_path_buf();
    let res = tokio::task::spawn_blocking(move || list_worktree_shapes(&root)).await;
    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn install_shape(
    State(state): State<ServerState>,
    Json(req): Json<InstallShapeTemplateRequest>,
) -> Response {
    let template = match parse_shape_template(&req) {
        Ok(t) => t,
        Err(msg) => return bad_request(&msg),
    };

    let handle = state.handle.clone();
    let target_file = req.file.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let report = install_shape_template(&root, &template, target_file.as_deref())?;
        handle.broadcast_event(
            "shapes_updated",
            serde_json::json!({
                "shape_iri": report.shape_iri,
                "file_path": report.file_path,
                "total_triples": report.total_triples,
            }),
        );
        Ok::<_, VerifyError>(report)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn parse_shape_template(req: &InstallShapeTemplateRequest) -> Result<ShapeTemplate, String> {
    match req.template.trim().to_ascii_lowercase().as_str() {
        "no-circular-modules" | "no_circular_modules" | "forbid-circular-modules" => {
            Ok(ShapeTemplate::NoCircularModules)
        }
        "require-endpoint-concept"
        | "require_endpoint_concept"
        | "require_public_endpoint_curated_concept"
        | "public-endpoints-curated" => Ok(ShapeTemplate::RequirePublicEndpointCuratedConcept),
        "forbid-dependency" | "forbid_dependency" | "forbid_layer_dependency" => {
            let from_prefix = req
                .from
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`forbid-dependency` template requires non-empty `from`".to_string())?
                .to_string();
            let target = match (&req.to, &req.to_external) {
                (Some(to_mod), None) if !to_mod.trim().is_empty() => {
                    ForbiddenDependencyTarget::ModulePrefix(to_mod.trim().to_string())
                }
                (None, Some(ext_pkg)) if !ext_pkg.trim().is_empty() => {
                    ForbiddenDependencyTarget::ExternalPackage(ext_pkg.trim().to_string())
                }
                _ => {
                    return Err(
                        "`forbid-dependency` template requires exactly one of `to` or `to_external`"
                            .to_string(),
                    );
                }
            };
            Ok(ShapeTemplate::ForbidLayerDependency {
                from_prefix,
                target,
            })
        }
        other => Err(format!(
            "unknown SHACL template '{other}'; expected no-circular-modules, forbid-dependency, or require-endpoint-concept"
        )),
    }
}

fn default_baseline() -> String {
    "HEAD".to_string()
}

#[derive(Debug, Deserialize)]
pub struct VerifyRunRequest {
    #[serde(default = "default_baseline")]
    pub baseline: String,
    #[serde(default)]
    pub allow_governance_edits: bool,
    #[serde(default)]
    pub include_heuristic: bool,
}

impl Default for VerifyRunRequest {
    fn default() -> Self {
        Self {
            baseline: default_baseline(),
            allow_governance_edits: false,
            include_heuristic: false,
        }
    }
}

pub async fn run_verify(
    State(state): State<ServerState>,
    body: Option<Json<VerifyRunRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let handle = state.handle.clone();

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let baseline = {
            let trimmed = req.baseline.trim();
            if trimmed.is_empty() {
                "HEAD".to_string()
            } else {
                trimmed.to_string()
            }
        };

        let options = VerificationOptions {
            baseline,
            allow_governance_edits: req.allow_governance_edits,
            include_heuristic: req.include_heuristic,
            ci: false,
            extra_actual_ttl: None,
        };

        let governance = evaluate_governance_integrity(
            &root,
            &options.baseline,
            options.allow_governance_edits,
        )?;
        let report = if !governance.passed {
            skipped_report_on_governance_failure(root, &options, governance)
        } else {
            let indexer = Arc::clone(handle.indexer());
            let prepared = handle
                .with_store(false, |store| {
                    let backend = VerifyBackend::Store {
                        store,
                        indexer: indexer.as_ref(),
                    };
                    prepare_semantic_gate_inputs(&root, &backend, options.include_heuristic, None)
                        .map_err(|e| e.to_string())
                })
                .map_err(VerifyError::Index)?;
            let semantic_gate = execute_prepared_semantic_gate(prepared)?;
            let behavioral_gate = evaluate_behavioral_gate(&root)?;
            let passed = governance.passed && semantic_gate.passed && behavioral_gate.passed;
            VerificationReport {
                passed,
                worktree: root,
                baseline: options.baseline,
                include_heuristic: options.include_heuristic,
                governance,
                semantic_gate,
                behavioral_gate,
            }
        };

        cache_and_broadcast_verification_report(&handle, &report);
        Ok::<VerificationReport, VerifyError>(report)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn cache_and_broadcast_verification_report(
    handle: &grafr_core::daemon::server::DaemonHandle,
    report: &VerificationReport,
) {
    let mut failed_focus_nodes = BTreeSet::new();
    for v in &report.semantic_gate.violations {
        failed_focus_nodes.insert(v.focus_node.clone());
    }
    for op in &report.semantic_gate.unsatisfied_plan_operations {
        failed_focus_nodes.insert(op.operation_iri.clone());
        for ep in [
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
            failed_focus_nodes.insert(ep.to_string());
        }
        for vr in &op.violating_relations {
            failed_focus_nodes.insert(vr.source_iri.clone());
            failed_focus_nodes.insert(vr.target_iri.clone());
        }
    }

    handle.set_cached_verification(CachedVerificationSummary {
        ran: true,
        passed: report.passed,
        governance_passed: report.governance.passed,
        semantic_passed: report.semantic_gate.passed,
        behavioral_passed: report.behavioral_gate.passed,
        failed_focus_nodes,
    });

    handle.broadcast_event(
        "verification_completed",
        serde_json::json!({
            "passed": report.passed,
            "governance_passed": report.governance.passed,
            "semantic_passed": report.semantic_gate.passed,
            "behavioral_passed": report.behavioral_gate.passed,
            "shacl_violation_count": report.semantic_gate.violations.len(),
            "unsatisfied_plan_count": report.semantic_gate.unsatisfied_plan_operations.len(),
        }),
    );
}

fn verify_error_to_response(err: VerifyError) -> Response {
    let status = match &err {
        VerifyError::InvalidTemplate(_)
        | VerifyError::InvalidPlan(_)
        | VerifyError::PlanUnsatisfied(_)
        | VerifyError::Rdf(_)
        | VerifyError::Config(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(serde_json::json!({ "error": err.to_string() }))).into_response()
}

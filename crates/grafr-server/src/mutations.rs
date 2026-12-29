//! Write-through mutation and Dual/Three-Stage Verification REST endpoints:
//! - `GET /api/v1/plan` & `POST /api/v1/plan/mutate`
//! - `POST /api/v1/semantic/enrich`
//! - `POST /api/v1/semantic/curate`
//! - `GET /api/v1/shapes` & `POST /api/v1/shapes/template`
//! - `POST /api/v1/verify/run`

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::adapters::LlmProviderError;
use grafr_kernel::enrichment_guard::EnrichmentSurface;
use grafr_mcp::context::ReconciliationPlanReport;
use grafr_semantic::SemanticError;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::curate::{curate_merge, curate_promote, curate_reject};
use grafr_semantic::enrich::{
    EnrichOptions, EnrichProgressCallback, EnrichReport, run_enrichment,
    run_enrichment_with_progress,
};
use grafr_verify::plan::{
    ForbidRelationSpec, IntentSpecInput, PlanActor, PlanBackend, PlanMutation, PlanMutationOutcome,
    PlanSimulationReport, PlanStatusReport, RequireEntitySpec, RequireRelationSpec,
    apply_plan_mutation, approve_plan_draft, discard_plan_draft, read_plan_draft_triples,
    read_plan_draft_with_backend, simulate_change_plan, simulate_change_plan_with_backend,
};
use grafr_verify::report::{
    VerificationMode, VerificationOptions, VerificationReport, VerifyError,
    cache_and_broadcast_verification,
};
use grafr_verify::shapes::{
    ForbiddenDependencyTarget, ShapeTemplate, install_shape_template, list_worktree_shapes,
};
use grafr_verify::{VerifyBackend, verify_worktree_with_backend};
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::brief::build_reconciliation_report_from_snapshot;
use crate::explore::{FriendlyViolation, translate_shacl_violations};
use crate::graph::{bad_request, internal_error};

#[derive(Debug, Default, Deserialize)]
pub struct GetPlanQueryParams {
    #[serde(default)]
    pub include_heuristic: bool,
    #[serde(default)]
    pub sync: bool,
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
                required_test_target: None,
                required_test_command: None,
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
pub struct PlanHttpResponse {
    #[serde(flatten)]
    pub plan: ReconciliationPlanReport,
    pub friendly_violations: Vec<FriendlyViolation>,
}

#[derive(Debug, Serialize)]
pub struct PlanMutateResponse {
    pub outcome: PlanMutationOutcome,
    pub plan: ReconciliationPlanReport,
    pub friendly_violations: Vec<FriendlyViolation>,
}

#[derive(Debug, Serialize)]
pub struct PlanDraftResponse {
    pub has_draft: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub draft_quad_count: usize,
    pub plan: PlanStatusReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulation: Option<PlanSimulationReport>,
    pub friendly_violations: Vec<FriendlyViolation>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ApprovePlanDraftRequest {
    #[serde(default)]
    pub replace_active: bool,
}

#[derive(Debug, Serialize)]
pub struct ApprovePlanDraftResponse {
    pub approved: bool,
    pub plan: ReconciliationPlanReport,
    pub friendly_violations: Vec<FriendlyViolation>,
}

#[derive(Debug, Serialize)]
pub struct DiscardPlanDraftResponse {
    pub discarded: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct SimulatePlanRequest {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Serialize)]
pub struct PlanSimulateResponse {
    #[serde(flatten)]
    pub simulation: PlanSimulationReport,
    pub friendly_violations: Vec<FriendlyViolation>,
}

pub async fn get_plan(
    State(state): State<ServerState>,
    Query(params): Query<GetPlanQueryParams>,
) -> Response {
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        if params.sync {
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store.reload_canonical_graphs().map_err(|e| e.to_string())?;
                indexer.index_worktree(&root, store)?;
                Ok(())
            })?;
        }
        let snap = cache.get_or_load(&handle, params.include_heuristic)?;
        let invariants = cache.get_or_load_invariants(&root)?;
        let friendly_violations = translate_shacl_violations(&snap, &snap.shacl_violations);
        let plan = build_reconciliation_report_from_snapshot(
            &snap,
            invariants.as_ref().clone(),
            params.include_heuristic,
        );
        Ok::<PlanHttpResponse, String>(PlanHttpResponse {
            plan,
            friendly_violations,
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
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        // `commit_desired_triples` already updates Oxigraph + `.grafr/desired.trig` atomically,
        // and `BindOperation` / `CompletePlan` sync the worktree internally before mutating.
        let outcome = handle.with_store_typed(
            true,
            |e| (StatusCode::INTERNAL_SERVER_ERROR, e),
            |store| {
                let backend = PlanBackend::Store {
                    store,
                    indexer: indexer.as_ref(),
                };
                apply_plan_mutation(&root, &backend, mutation)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
            },
        )?;
        let snap = cache
            .get_or_load(&handle, false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let invariants = cache
            .get_or_load_invariants(&root)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let friendly_violations = translate_shacl_violations(&snap, &snap.shacl_violations);
        let plan =
            build_reconciliation_report_from_snapshot(&snap, invariants.as_ref().clone(), false);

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

        Ok::<PlanMutateResponse, (StatusCode, String)>(PlanMutateResponse {
            outcome,
            plan,
            friendly_violations,
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_plan_draft(
    State(state): State<ServerState>,
    Query(params): Query<GetPlanQueryParams>,
) -> Response {
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        let include_heuristic = params.include_heuristic;

        let (draft_status, ontology, vocab, semantic, actual, draft_triples) = handle
            .with_store_typed(false, VerifyError::Index, |store| {
                let backend = PlanBackend::Store {
                    store,
                    indexer: indexer.as_ref(),
                };
                let status = read_plan_draft_with_backend(&root, &backend, include_heuristic)?;
                if !status.has_draft {
                    return Ok((
                        status,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    ));
                }
                let (_, _, draft_triples) = read_plan_draft_triples(&root)?;
                let ontology = backend.fetch_graph_triples(grafr_core::iri::GraphKind::Ontology)?;
                let vocab = backend.fetch_graph_triples(grafr_core::iri::GraphKind::Vocabulary)?;
                let semantic = backend.fetch_graph_triples(grafr_core::iri::GraphKind::Semantic)?;
                let actual = backend.fetch_graph_triples(grafr_core::iri::GraphKind::Actual)?;
                Ok((status, ontology, vocab, semantic, actual, draft_triples))
            })?;

        let (simulation, friendly_violations) = if draft_status.has_draft {
            let sim = simulate_change_plan(
                &root,
                &ontology,
                &vocab,
                &semantic,
                &actual,
                &draft_triples,
                include_heuristic,
            )?;
            let snap = cache
                .get_or_load(&handle, include_heuristic)
                .map_err(VerifyError::Index)?;
            let friendly = translate_shacl_violations(&snap, &sim.new_violations);
            (Some(sim), friendly)
        } else {
            (None, Vec::new())
        };

        Ok::<PlanDraftResponse, VerifyError>(PlanDraftResponse {
            has_draft: draft_status.has_draft,
            agent_id: draft_status.agent_id,
            draft_quad_count: draft_status.draft_quad_count,
            plan: draft_status.plan,
            simulation,
            friendly_violations,
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn approve_draft(
    State(state): State<ServerState>,
    body: Option<Json<ApprovePlanDraftRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        handle.with_store_typed(true, VerifyError::Index, |store| {
            let backend = PlanBackend::Store {
                store,
                indexer: indexer.as_ref(),
            };
            approve_plan_draft(&root, &backend, PlanActor::HumanLocal, req.replace_active)
        })?;

        let snap = cache
            .get_or_load(&handle, false)
            .map_err(VerifyError::Index)?;
        let invariants = cache
            .get_or_load_invariants(&root)
            .map_err(VerifyError::Index)?;
        let friendly_violations = translate_shacl_violations(&snap, &snap.shacl_violations);
        let plan =
            build_reconciliation_report_from_snapshot(&snap, invariants.as_ref().clone(), false);

        handle.broadcast_event(
            "plan_updated",
            serde_json::json!({
                "action": "approve_draft",
                "active": plan.active,
                "all_satisfied": plan.all_satisfied,
                "total_operations": plan.total_operations,
                "unsatisfied_count": plan.unsatisfied_count,
            }),
        );
        handle.broadcast_event(
            "plan_draft_updated",
            serde_json::json!({
                "has_draft": false,
                "approved": true,
            }),
        );

        Ok::<ApprovePlanDraftResponse, VerifyError>(ApprovePlanDraftResponse {
            approved: true,
            plan,
            friendly_violations,
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn discard_draft(State(state): State<ServerState>) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let discarded = discard_plan_draft(&root, PlanActor::HumanLocal)?;
        handle.broadcast_event(
            "plan_draft_updated",
            serde_json::json!({
                "has_draft": false,
                "discarded": discarded,
            }),
        );
        Ok::<DiscardPlanDraftResponse, VerifyError>(DiscardPlanDraftResponse { discarded })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn simulate_plan(
    State(state): State<ServerState>,
    body: Option<Json<SimulatePlanRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        let use_draft = match req
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => {
                let (has_draft, _, _) = read_plan_draft_triples(&root)?;
                has_draft
            }
            Some(s) if s.eq_ignore_ascii_case("draft") => true,
            Some(s) if s.eq_ignore_ascii_case("active") => false,
            Some(other) => {
                return Err(VerifyError::InvalidPlan(format!(
                    "invalid simulate source '{other}'; expected \"draft\" or \"active\""
                )));
            }
        };

        let simulation = handle.with_store_typed(false, VerifyError::Index, |store| {
            let backend = PlanBackend::Store {
                store,
                indexer: indexer.as_ref(),
            };
            simulate_change_plan_with_backend(&root, &backend, use_draft, req.include_heuristic)
        })?;

        let snap = cache
            .get_or_load(&handle, req.include_heuristic)
            .map_err(VerifyError::Index)?;
        let friendly_violations = translate_shacl_violations(&snap, &simulation.new_violations);

        Ok::<PlanSimulateResponse, VerifyError>(PlanSimulateResponse {
            simulation,
            friendly_violations,
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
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
    #[serde(default)]
    pub refresh_curated: bool,
    #[serde(default)]
    pub unmapped_only: bool,
    #[serde(default)]
    pub include_tests: bool,
    #[serde(default)]
    pub batch_size: Option<usize>,
    #[serde(default)]
    pub async_job: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnrichJobStatus {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub phase: String,
    pub current_batch: usize,
    pub total_batches: usize,
    pub entities_count: usize,
    pub bindings_written_so_far: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<EnrichReport>,
}

static ENRICH_JOBS: OnceLock<Mutex<BTreeMap<PathBuf, EnrichJobStatus>>> = OnceLock::new();
static ENRICH_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

fn enrich_jobs_map() -> &'static Mutex<BTreeMap<PathBuf, EnrichJobStatus>> {
    ENRICH_JOBS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn canonical_worktree_key(root: &std::path::Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

pub async fn get_enrich_status(State(state): State<ServerState>) -> Response {
    let key = canonical_worktree_key(state.handle.worktree_root());
    let status = {
        let guard = enrich_jobs_map().lock().unwrap_or_else(|p| p.into_inner());
        guard.get(&key).cloned().unwrap_or_else(|| EnrichJobStatus {
            running: false,
            phase: "idle".to_string(),
            ..EnrichJobStatus::default()
        })
    };
    (StatusCode::OK, Json(status)).into_response()
}

pub async fn enrich_semantics(
    State(state): State<ServerState>,
    body: Option<Json<SemanticEnrichRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let async_job = req.async_job && !req.dry_run;
    let options = EnrichOptions {
        provider_override: req.provider,
        model_override: req.model,
        endpoint_override: req.endpoint,
        cli_command: None,
        surface: EnrichmentSurface::HttpApi,
        module_prefix: req.module_prefix,
        drifted_only: req.drifted_only,
        refresh_curated: req.refresh_curated,
        unmapped_only: req.unmapped_only,
        include_tests: req.include_tests,
        two_pass: None,
        batch_size: req.batch_size,
        dry_run: req.dry_run,
    };

    let root = state.handle.worktree_root().to_path_buf();
    let injected = state.adapters.llm_provider.clone();
    let secret_store = state.adapters.secret_store.clone();

    if async_job {
        let preflight_opts = EnrichOptions {
            dry_run: true,
            ..options.clone()
        };
        let backend = SemanticBackend::DaemonHandle(&state.handle);
        let preflight = match run_enrichment(
            &root,
            &backend,
            &preflight_opts,
            secret_store.as_ref(),
            injected.as_deref(),
        )
        .await
        {
            Ok(p) => p,
            Err(err) => return semantic_error_to_response(err),
        };
        if !preflight.credential_configured {
            return semantic_error_to_response(
                LlmProviderError::MissingCredentials {
                    provider: preflight.provider,
                }
                .into(),
            );
        }

        let key = canonical_worktree_key(&root);
        let job_id = format!("enrich-{}", ENRICH_JOB_SEQ.fetch_add(1, Ordering::Relaxed));
        let initial_status = EnrichJobStatus {
            running: true,
            job_id: Some(job_id.clone()),
            provider: Some(preflight.provider),
            model: Some(preflight.model),
            phase: "starting".to_string(),
            current_batch: 0,
            total_batches: preflight.batches_count,
            entities_count: preflight.entities_count,
            bindings_written_so_far: 0,
            error: None,
            report: None,
        };
        {
            let mut guard = enrich_jobs_map().lock().unwrap_or_else(|p| p.into_inner());
            if guard.get(&key).is_some_and(|s| s.running) {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "an enrichment job is already running for this worktree"
                    })),
                )
                    .into_response();
            }
            guard.insert(key.clone(), initial_status.clone());
        }

        let handle = state.handle.clone();
        let cb_handle = handle.clone();
        let cb_key = key.clone();
        let cb_job_id = job_id.clone();
        let progress_cb: EnrichProgressCallback = Arc::new(move |ev| {
            let snapshot = {
                let mut guard = enrich_jobs_map().lock().unwrap_or_else(|p| p.into_inner());
                let entry = guard.entry(cb_key.clone()).or_default();
                entry.running = true;
                entry.job_id = Some(cb_job_id.clone());
                entry.phase = ev.phase.clone();
                entry.current_batch = ev.current_batch;
                entry.total_batches = ev.total_batches;
                entry.bindings_written_so_far = ev.bindings_written_so_far;
                entry.clone()
            };
            cb_handle.broadcast_event(
                "enrichment_progress",
                serde_json::to_value(&snapshot).unwrap_or_default(),
            );
        });

        tokio::spawn(async move {
            let job_backend = SemanticBackend::DaemonHandle(&handle);
            match run_enrichment_with_progress(
                &root,
                &job_backend,
                &options,
                secret_store.as_ref(),
                injected.as_deref(),
                Some(progress_cb),
            )
            .await
            {
                Ok(report) => {
                    {
                        let mut guard = enrich_jobs_map().lock().unwrap_or_else(|p| p.into_inner());
                        let entry = guard.entry(key).or_default();
                        entry.running = false;
                        entry.job_id = Some(job_id);
                        entry.phase = "completed".to_string();
                        entry.current_batch = report.batches_count;
                        entry.total_batches = report.batches_count;
                        entry.bindings_written_so_far = report.proposed_bindings_written;
                        entry.error = None;
                        entry.report = Some(report.clone());
                    }
                    handle.broadcast_event(
                        "semantic_updated",
                        serde_json::json!({
                            "action": "enrich",
                            "proposed_concepts_written": report.proposed_concepts_written,
                            "proposed_bindings_written": report.proposed_bindings_written,
                        }),
                    );
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    {
                        let mut guard = enrich_jobs_map().lock().unwrap_or_else(|p| p.into_inner());
                        let entry = guard.entry(key).or_default();
                        entry.running = false;
                        entry.job_id = Some(job_id);
                        entry.phase = "failed".to_string();
                        entry.error = Some(err_msg.clone());
                    }
                    handle.broadcast_event(
                        "enrichment_failed",
                        serde_json::json!({ "error": err_msg }),
                    );
                }
            }
        });

        return (StatusCode::ACCEPTED, Json(initial_status)).into_response();
    }

    let backend = SemanticBackend::DaemonHandle(&state.handle);
    match run_enrichment(
        &root,
        &backend,
        &options,
        secret_store.as_ref(),
        injected.as_deref(),
    )
    .await
    {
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
        SemanticError::Llm(LlmProviderError::Forbidden { .. }) => StatusCode::FORBIDDEN,
        SemanticError::InvalidInput(_)
        | SemanticError::Rdf(_)
        | SemanticError::Config(_)
        | SemanticError::Llm(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": err.to_string() })),
    )
        .into_response()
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
                .ok_or_else(|| {
                    "`forbid-dependency` template requires non-empty `from`".to_string()
                })?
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

#[derive(Debug, Default, Deserialize)]
pub struct VerifyRunRequest {
    #[serde(default = "default_baseline")]
    pub baseline: String,
    #[serde(default)]
    pub allow_governance_edits: bool,
    #[serde(default)]
    pub include_heuristic: bool,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub ci: bool,
}

#[derive(Debug, Serialize)]
pub struct VerifyRunHttpResponse {
    #[serde(flatten)]
    pub report: VerificationReport,
    pub friendly_violations: Vec<FriendlyViolation>,
}

fn parse_verify_mode(raw: Option<&str>) -> Result<VerificationMode, VerifyError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(VerificationMode::Full);
    };
    match s.to_ascii_lowercase().as_str() {
        "fast" => Ok(VerificationMode::Fast),
        "affected" => Ok(VerificationMode::Affected),
        "full" => Ok(VerificationMode::Full),
        other => Err(VerifyError::InvalidMode(format!(
            "unknown verification mode '{other}'; expected 'fast', 'affected', or 'full'"
        ))),
    }
}

pub async fn run_verify(
    State(state): State<ServerState>,
    body: Option<Json<VerifyRunRequest>>,
) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_else(|| VerifyRunRequest {
        baseline: default_baseline(),
        allow_governance_edits: false,
        include_heuristic: false,
        mode: None,
        ci: false,
    });
    let mode = match parse_verify_mode(req.mode.as_deref()) {
        Ok(m) => m,
        Err(err) => return verify_error_to_response(err),
    };
    if req.ci && mode == VerificationMode::Fast {
        return verify_error_to_response(VerifyError::InvalidMode(
            "--ci cannot be combined with fast verification mode".to_string(),
        ));
    }

    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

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
            ci: req.ci,
            extra_actual_ttl: None,
            mode,
            require_bindings: false,
        };

        let indexer = Arc::clone(handle.indexer());
        let report = handle.with_store_typed(false, VerifyError::Index, |store| {
            let backend = VerifyBackend::Store {
                store,
                indexer: indexer.as_ref(),
            };
            verify_worktree_with_backend(&root, &backend, &options)
        })?;

        cache_and_broadcast_verification(&handle, &report);

        let friendly_violations = match cache.get_or_load(&handle, options.include_heuristic) {
            Ok(snap) => translate_shacl_violations(&snap, &report.semantic_gate.violations),
            Err(_) => Vec::new(),
        };

        Ok::<VerifyRunHttpResponse, VerifyError>(VerifyRunHttpResponse {
            report,
            friendly_violations,
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(err)) => verify_error_to_response(err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn verify_error_to_response(err: VerifyError) -> Response {
    let status = match &err {
        VerifyError::InvalidTemplate(_)
        | VerifyError::InvalidPlan(_)
        | VerifyError::InvalidMode(_)
        | VerifyError::PlanUnsatisfied(_)
        | VerifyError::Rdf(_)
        | VerifyError::Config(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": err.to_string() })),
    )
        .into_response()
}

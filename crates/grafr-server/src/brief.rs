//! Stakeholder Markdown specification and copy-paste-ready MCP coding-agent handoff brief
//! (`GET /api/v1/plan/brief` and `grafr plan brief`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::GraphKind;
use grafr_mcp::context::{
    AffectedCallerSummary, ArchitecturalInvariantSummary, DomainConceptDetail,
    ReconciliationPlanReport,
};
use grafr_verify::plan::{EvaluatedPlanOperation, PlanBackend, PlanOperationKind};
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::explore::load_worktree_invariants;
use crate::graph::{WorkspaceGraphSnapshot, bad_request, internal_error};
use crate::mutations::GetPlanQueryParams;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanBriefResponse {
    pub active: bool,
    pub total_operations: usize,
    pub satisfied_count: usize,
    pub unsatisfied_count: usize,
    pub scope_summary: String,
    pub affected_capabilities: Vec<String>,
    pub affected_modules: Vec<String>,
    pub agent_prompt: String,
    pub markdown_spec: String,
}

pub async fn get_plan_brief(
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
        let plan = build_reconciliation_report_from_snapshot(
            &snap,
            invariants.as_ref().clone(),
            params.include_heuristic,
        );
        Ok::<PlanBriefResponse, String>(build_plan_brief_with_snapshot(&plan, Some(&snap)))
    })
    .await;

    match res {
        Ok(Ok(brief)) => (StatusCode::OK, Json(brief)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub fn build_plan_brief_from_report(plan: &ReconciliationPlanReport) -> PlanBriefResponse {
    build_plan_brief_with_snapshot(plan, None)
}

pub fn build_plan_brief_for_backend(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    include_heuristic: bool,
) -> Result<PlanBriefResponse, String> {
    backend
        .sync_worktree(worktree_root)
        .map_err(|e| e.to_string())?;
    let vocab_triples = backend
        .fetch_graph_triples(GraphKind::Vocabulary)
        .map_err(|e| e.to_string())?;
    let semantic_triples = backend
        .fetch_graph_triples(GraphKind::Semantic)
        .map_err(|e| e.to_string())?;
    let actual_triples = backend
        .fetch_graph_triples(GraphKind::Actual)
        .map_err(|e| e.to_string())?;
    let desired_triples = backend
        .fetch_graph_triples(GraphKind::Desired)
        .map_err(|e| e.to_string())?;

    let empty_failed = BTreeSet::new();
    let snap = WorkspaceGraphSnapshot::from_triples(
        worktree_root,
        &vocab_triples,
        &semantic_triples,
        &actual_triples,
        &desired_triples,
        include_heuristic,
        Vec::new(),
        &empty_failed,
        false,
    );

    let architectural_invariants = load_worktree_invariants(worktree_root)?;
    let report = build_reconciliation_report_from_snapshot(
        &snap,
        architectural_invariants,
        include_heuristic,
    );
    Ok(build_plan_brief_with_snapshot(&report, Some(&snap)))
}

pub(crate) fn build_reconciliation_report_from_snapshot(
    snap: &WorkspaceGraphSnapshot,
    architectural_invariants: Vec<ArchitecturalInvariantSummary>,
    include_heuristic: bool,
) -> ReconciliationPlanReport {
    if !snap.plan_status.active {
        return ReconciliationPlanReport {
            active: false,
            all_satisfied: true,
            include_heuristic,
            total_operations: 0,
            satisfied_count: 0,
            unsatisfied_count: 0,
            unsatisfied_operations: Vec::new(),
            satisfied_operations: Vec::new(),
            intent_specs: Vec::new(),
            affected_callers: Vec::new(),
            domain_concepts: Vec::new(),
            architectural_invariants,
        };
    }

    let mut unsatisfied_operations = Vec::new();
    let mut satisfied_operations = Vec::new();
    let mut intent_specs = Vec::new();
    let mut referenced_concepts = BTreeSet::new();
    let mut focal_entities = BTreeSet::new();

    let insert_matching_pattern = |ep: &str, out: &mut BTreeSet<String>| {
        if snap.entities.contains_key(ep) {
            out.insert(ep.to_string());
        } else if !ep.contains('#') && ep.starts_with("urn:grafr:entity:") {
            let slash = format!("{ep}/");
            for (ent_iri, _) in snap.entities.range(slash.clone()..) {
                if !ent_iri.starts_with(&slash) {
                    break;
                }
                out.insert(ent_iri.clone());
            }
            let hash = format!("{ep}#");
            for (ent_iri, _) in snap.entities.range(hash.clone()..) {
                if !ent_iri.starts_with(&hash) {
                    break;
                }
                out.insert(ent_iri.clone());
            }
        }
    };

    for op in &snap.plan_status.operations {
        if op.kind == PlanOperationKind::IntentSpec {
            intent_specs.push(op.clone());
        }
        if op.satisfied {
            satisfied_operations.push(op.clone());
        } else {
            unsatisfied_operations.push(op.clone());
        }
        if let Some(ref c) = op.bound_concept {
            referenced_concepts.insert(c.clone());
        }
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
            if ep.starts_with("urn:grafr:entity:") {
                insert_matching_pattern(ep, &mut focal_entities);
            }
        }
        for v in &op.violating_relations {
            insert_matching_pattern(&v.source_iri, &mut focal_entities);
            insert_matching_pattern(&v.target_iri, &mut focal_entities);
        }
    }

    let mut callers_set: BTreeSet<AffectedCallerSummary> = BTreeSet::new();
    for dst in &focal_entities {
        if let Some(idxs) = snap.inbound_struct_adj.get(dst) {
            for &i in idxs {
                let edge = &snap.structural_edges[i];
                if edge.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&edge.source_iri)
                {
                    callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: edge.kind.clone(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(dst) {
            for &i in idxs {
                let ce = &snap.contract_edges[i];
                if ce.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&ce.source_iri)
                {
                    callers_set.insert(AffectedCallerSummary {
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

    // Also include direct relation_source entities participating in RequireRelation / ForbidRelation
    // even when their target RequireEntity does not yet exist in `graph:actual`.
    for op in &snap.plan_status.operations {
        let src_candidate = op
            .resolved_source_iri
            .as_deref()
            .or(op.relation_source.as_deref());
        let dst_candidate = op
            .resolved_target_iri
            .as_deref()
            .or(op.relation_target.as_deref())
            .unwrap_or("");
        if let Some(src_pat) = src_candidate {
            let mut matched_sources = BTreeSet::new();
            insert_matching_pattern(src_pat, &mut matched_sources);
            for ent_iri in matched_sources {
                if let Some(ent) = snap.entities.get(&ent_iri)
                    && ent.entity_kind != "Module"
                {
                    callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: op
                            .relation_kind
                            .clone()
                            .unwrap_or_else(|| "dependsOn".to_string()),
                        target_iri: dst_candidate.to_string(),
                    });
                }
            }
        }
    }

    let affected_callers: Vec<AffectedCallerSummary> = callers_set.into_iter().collect();

    for ent_iri in &focal_entities {
        if let Some(bl) = snap.bindings_by_entity.get(ent_iri) {
            for b in bl {
                referenced_concepts.insert(b.concept_iri.clone());
            }
        }
    }
    for caller in &affected_callers {
        if let Some(bl) = snap.bindings_by_entity.get(&caller.entity_iri) {
            for b in bl {
                referenced_concepts.insert(b.concept_iri.clone());
            }
        }
    }

    let domain_concepts: Vec<DomainConceptDetail> = referenced_concepts
        .into_iter()
        .filter_map(|c_iri| {
            let rec = snap.concepts.get(&c_iri)?;
            let bound_entities: Vec<String> = snap
                .entities_by_concept
                .get(&c_iri)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            Some(DomainConceptDetail {
                concept_iri: c_iri,
                pref_label: rec.pref_label.clone(),
                alt_labels: rec.alt_labels.clone(),
                definition: rec.definition.clone(),
                broader_iris: rec.broader_iris.clone(),
                curation_state: rec.curation_state.clone(),
                bound_entity_count: bound_entities.len(),
                bound_entities,
            })
        })
        .collect();

    ReconciliationPlanReport {
        active: snap.plan_status.active,
        all_satisfied: snap.plan_status.all_satisfied,
        include_heuristic,
        total_operations: snap.plan_status.total_operations,
        satisfied_count: snap.plan_status.satisfied_count,
        unsatisfied_count: snap.plan_status.unsatisfied_count,
        unsatisfied_operations,
        satisfied_operations,
        intent_specs,
        affected_callers,
        domain_concepts,
        architectural_invariants,
    }
}

pub(crate) fn build_plan_brief_with_snapshot(
    plan: &ReconciliationPlanReport,
    snap: Option<&WorkspaceGraphSnapshot>,
) -> PlanBriefResponse {
    let mut cap_labels: BTreeSet<String> = BTreeSet::new();
    for c in &plan.domain_concepts {
        cap_labels.insert(c.pref_label.clone());
    }
    if let Some(s) = snap {
        for op in plan
            .unsatisfied_operations
            .iter()
            .chain(plan.satisfied_operations.iter())
        {
            if let Some(ref c_iri) = op.bound_concept
                && let Some(rec) = s.concepts.get(c_iri)
            {
                cap_labels.insert(rec.pref_label.clone());
            }
        }
    }

    let mut module_paths: BTreeSet<String> = BTreeSet::new();
    for op in plan
        .unsatisfied_operations
        .iter()
        .chain(plan.satisfied_operations.iter())
    {
        if let Some(ref rp) = op.repo_path {
            module_paths.insert(rp.clone());
        }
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
            if let Some(path) = extract_module_path_from_iri(ep) {
                module_paths.insert(path);
            }
        }
    }
    for caller in &plan.affected_callers {
        if !caller.repo_path.is_empty() {
            module_paths.insert(caller.repo_path.clone());
        }
    }

    let affected_capabilities: Vec<String> = cap_labels.into_iter().collect();
    let affected_modules: Vec<String> = module_paths.into_iter().collect();

    let scope_summary = if !plan.active {
        "No active Change Plan operations (`.grafr/desired.trig` is empty at rest).".to_string()
    } else {
        format!(
            "{} active change {} ({} satisfied, {} pending) affecting {} {} and {} {}.",
            plan.total_operations,
            if plan.total_operations == 1 {
                "operation"
            } else {
                "operations"
            },
            plan.satisfied_count,
            plan.unsatisfied_count,
            affected_capabilities.len(),
            if affected_capabilities.len() == 1 {
                "capability"
            } else {
                "capabilities"
            },
            affected_modules.len(),
            if affected_modules.len() == 1 {
                "component"
            } else {
                "components"
            },
        )
    };

    let agent_prompt = format_agent_prompt(
        plan,
        &scope_summary,
        &affected_capabilities,
        &affected_modules,
    );
    let markdown_spec = format_markdown_spec(
        plan,
        &scope_summary,
        &affected_capabilities,
        &affected_modules,
    );

    PlanBriefResponse {
        active: plan.active,
        total_operations: plan.total_operations,
        satisfied_count: plan.satisfied_count,
        unsatisfied_count: plan.unsatisfied_count,
        scope_summary,
        affected_capabilities,
        affected_modules,
        agent_prompt,
        markdown_spec,
    }
}

fn extract_module_path_from_iri(iri: &str) -> Option<String> {
    let rest = iri.strip_prefix("urn:grafr:entity:")?;
    let path = rest.split('#').next().unwrap_or(rest).trim();
    (!path.is_empty()).then(|| path.to_string())
}

fn op_kind_label(kind: PlanOperationKind) -> &'static str {
    match kind {
        PlanOperationKind::RequireEntity => "RequireEntity",
        PlanOperationKind::RequireRelation => "RequireRelation",
        PlanOperationKind::ForbidRelation => "ForbidRelation",
        PlanOperationKind::IntentSpec => "IntentSpec",
        PlanOperationKind::ScopeFence => "ScopeFence",
        PlanOperationKind::RequireContract => "RequireContract",
        PlanOperationKind::ForbidEntity => "ForbidEntity",
        PlanOperationKind::FreezeInterface => "FreezeInterface",
        PlanOperationKind::AcceptanceCriterion => "AcceptanceCriterion",
        PlanOperationKind::RequireTest => "RequireTest",
    }
}

fn format_op_detail(op: &EvaluatedPlanOperation) -> String {
    let mut parts = vec![format!("[{}] {}", op_kind_label(op.kind), op.message)];
    if let Some(ref rp) = op.repo_path {
        parts.push(format!("path={rp}"));
    }
    if let Some(ref qn) = op.qualified_name {
        parts.push(format!("symbol={qn}"));
    }
    if let Some(ref prompt) = op.intent_prompt
        && !prompt.trim().is_empty()
        && !op.message.contains(prompt.trim())
    {
        parts.push(format!("intent=\"{}\"", prompt.trim()));
    }
    parts.join(" | ")
}

fn format_agent_prompt(
    plan: &ReconciliationPlanReport,
    scope_summary: &str,
    capabilities: &[String],
    modules: &[String],
) -> String {
    let mut out = String::new();
    out.push_str("# Grafr Change Plan — Agent Reconciliation Prompt\n\n");
    out.push_str(&format!("{scope_summary}\n\n"));

    out.push_str("Follow the Grafr MCP reconciliation workflow:\n");
    out.push_str(
        "1. Call `get_reconciliation_plan` to confirm the live list of pending operations.\n",
    );
    out.push_str("2. Call `get_semantic_context` on each affected entity/module before editing.\n");
    out.push_str("3. Implement the minimal repository edits satisfying every requirement below.\n");
    out.push_str(
        "4. Call `bind_change_operation` for each new `RequireEntity` once implemented.\n",
    );
    out.push_str("5. Run `verify_changes` (or `grafr verify`) until all governance, SHACL, and behavioral gates pass.\n\n");

    if !capabilities.is_empty() {
        out.push_str(&format!(
            "## Affected Capabilities\n- {}\n\n",
            capabilities.join("\n- ")
        ));
    }
    if !modules.is_empty() {
        out.push_str(&format!(
            "## Affected Components\n- {}\n\n",
            modules.join("\n- ")
        ));
    }

    out.push_str("## Unsatisfied Requirements\n");
    if plan.unsatisfied_operations.is_empty() {
        out.push_str("- None (all active requirements are currently satisfied).\n");
    } else {
        for op in &plan.unsatisfied_operations {
            out.push_str(&format!(
                "- `{}` — {}\n",
                op.operation_iri,
                format_op_detail(op)
            ));
        }
    }
    out.push('\n');

    if !plan.intent_specs.is_empty() {
        out.push_str("## Behavioral Intent Specs\n");
        for spec in &plan.intent_specs {
            let text = spec.intent_prompt.as_deref().unwrap_or(&spec.message);
            out.push_str(&format!("- `{}` — {}\n", spec.operation_iri, text.trim()));
        }
        out.push('\n');
    }

    if !plan.architectural_invariants.is_empty() {
        out.push_str("## Standing Architectural Invariants (SHACL)\n");
        for inv in &plan.architectural_invariants {
            let msg = if inv.messages.is_empty() {
                inv.shape_iri.as_str()
            } else {
                &inv.messages.join(" ")
            };
            out.push_str(&format!("- {} ({})\n", msg, inv.relative_file));
        }
        out.push('\n');
    }

    out.trim_end().to_string()
}

fn format_markdown_spec(
    plan: &ReconciliationPlanReport,
    scope_summary: &str,
    capabilities: &[String],
    modules: &[String],
) -> String {
    let mut out = String::new();
    out.push_str("# Change Specification\n\n");
    out.push_str("## Overview\n");
    out.push_str(&format!("{scope_summary}\n\n"));

    out.push_str("## Scope\n");
    if capabilities.is_empty() && modules.is_empty() {
        out.push_str("No specific capabilities or components targeted yet.\n\n");
    } else {
        if !capabilities.is_empty() {
            out.push_str(&format!(
                "- **Capabilities:** {}\n",
                capabilities.join(", ")
            ));
        }
        if !modules.is_empty() {
            out.push_str(&format!("- **Components:** {}\n", modules.join(", ")));
        }
        out.push('\n');
    }

    out.push_str("## Goals\n");
    if plan.intent_specs.is_empty() {
        out.push_str("- Satisfy all active structural requirements.\n\n");
    } else {
        for spec in &plan.intent_specs {
            let text = spec.intent_prompt.as_deref().unwrap_or(&spec.message);
            out.push_str(&format!("- {}\n", text.trim()));
        }
        out.push('\n');
    }

    out.push_str("## Structural Changes\n");
    let structural_ops: Vec<&EvaluatedPlanOperation> = plan
        .unsatisfied_operations
        .iter()
        .chain(plan.satisfied_operations.iter())
        .filter(|op| op.kind != PlanOperationKind::IntentSpec)
        .collect();
    if structural_ops.is_empty() {
        out.push_str("- None specified.\n\n");
    } else {
        for op in structural_ops {
            let check = if op.satisfied { "x" } else { " " };
            out.push_str(&format!("- [{check}] {}\n", format_op_detail(op)));
        }
        out.push('\n');
    }

    out.push_str("## Impacted Areas\n");
    if plan.affected_callers.is_empty() {
        out.push_str("- No downstream/inbound callers detected in the current index.\n\n");
    } else {
        for caller in &plan.affected_callers {
            out.push_str(&format!(
                "- `{}` (`{}` in `{}`)\n",
                caller.qualified_name, caller.relation_kind, caller.repo_path
            ));
        }
        out.push('\n');
    }

    out.push_str("## Standing Guardrails\n");
    if plan.architectural_invariants.is_empty() {
        out.push_str("- No custom SHACL guardrails installed in `.grafr/shapes/`.\n\n");
    } else {
        for inv in &plan.architectural_invariants {
            let msg = if inv.messages.is_empty() {
                inv.shape_iri.as_str()
            } else {
                &inv.messages.join(" ")
            };
            out.push_str(&format!("- {} (`{}`)\n", msg, inv.relative_file));
        }
        out.push('\n');
    }

    out.push_str("## Verification Checklist\n");
    out.push_str(
        "- [ ] All pending Change Plan requirements implemented and bound (`gr:realizedBy`)\n",
    );
    out.push_str("- [ ] Zero SHACL architectural violations (`grafr verify`)\n");
    out.push_str("- [ ] Behavioral checks pass (`grafr verify`)\n");
    out.push_str("- [ ] Complete plan back to empty at rest (`grafr plan complete`)\n");

    out.trim_end().to_string()
}

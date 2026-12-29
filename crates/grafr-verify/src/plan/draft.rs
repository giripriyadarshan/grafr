//! Change Plan draft staging lifecycle (`.grafr/plan-draft.trig`) with
//! `grafr-kernel::plan_draft` authorization and W3C PROV-O attribution.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use grafr_core::iri::{GraphKind, PROV_NAMESPACE, canonical_prefixes};
use grafr_core::rdf::{
    atomic_write_str, cmp_triples, parse_canonical_trig, serialize_canonical_trig,
    triples_to_named_graph_quads, validate_triple_no_blank_nodes,
};
use grafr_core::scaffold::plan_draft_path;
pub use grafr_kernel::plan_draft::PlanActor;
use grafr_kernel::plan_draft::{
    PlanDraftDecision, PlanSurface, PlanTransition, evaluate_plan_transition,
};
use oxrdf::{NamedNode, NamedNodeRef, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::plan::evaluate::{
    PlanEvalContext, evaluate_change_plan_with_context, parse_desired_operations,
};
use crate::plan::model::{PlanBackend, PlanStatusReport, ensure_worktree_initialized};
use crate::report::VerifyError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDraftStatus {
    pub has_draft: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub draft_quad_count: usize,
    pub plan: PlanStatusReport,
}

/// Validates and atomically writes a proposed Change Plan draft to `.grafr/plan-draft.trig`
/// (zero blank nodes, W3C PROV-O `prov:wasAttributedTo`, `PlanSurface::PlanDraft` only).
pub fn write_plan_draft(
    worktree_root: &Path,
    actor: PlanActor,
    draft_triples: &[Triple],
    agent_iri: Option<&NamedNode>,
) -> Result<usize, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

    for t in draft_triples {
        validate_triple_no_blank_nodes(t, "plan-draft.trig")?;
    }

    let parsed_ops = parse_desired_operations(draft_triples);
    let draft_has_ops = !parsed_ops.is_empty();

    match evaluate_plan_transition(
        actor,
        PlanSurface::PlanDraft,
        PlanTransition::ProposeDraft,
        draft_has_ops,
        false,
        false,
    ) {
        PlanDraftDecision::Allow => {}
        PlanDraftDecision::DenyEmptyDraft => {
            return Err(VerifyError::InvalidPlan(
                "cannot propose an empty Change Plan draft; at least one ChangeOperation is required"
                    .to_string(),
            ));
        }
        PlanDraftDecision::DenyUnauthorizedActor | PlanDraftDecision::DenyActivePlanExists => {
            return Err(VerifyError::InvalidPlan(
                "actor is not authorized to propose a Change Plan draft".to_string(),
            ));
        }
    }

    let p_was_attributed = NamedNode::new(format!("{PROV_NAMESPACE}wasAttributedTo"))
        .expect("valid prov:wasAttributedTo IRI");
    let mut attributed_triples = draft_triples.to_vec();

    if let Some(agent) = agent_iri {
        let mut already_attributed = BTreeSet::new();
        for t in &attributed_triples {
            if t.predicate == p_was_attributed
                && let NamedOrBlankNode::NamedNode(ref s) = t.subject
            {
                already_attributed.insert(s.as_str().to_string());
            }
        }
        for op_iri in parsed_ops.keys() {
            if !already_attributed.contains(op_iri)
                && let Ok(op_node) = NamedNode::new(op_iri)
            {
                attributed_triples.push(Triple::new(
                    op_node,
                    p_was_attributed.clone(),
                    agent.clone(),
                ));
            }
        }
    }

    attributed_triples.sort_by(cmp_triples);
    attributed_triples.dedup();
    for t in &attributed_triples {
        validate_triple_no_blank_nodes(t, "plan-draft.trig")?;
    }

    let quads = triples_to_named_graph_quads(
        &attributed_triples,
        NamedNodeRef::new_unchecked(GraphKind::Desired.iri()),
    );
    let rendered = serialize_canonical_trig(&quads, &canonical_prefixes())?;
    let draft_path = plan_draft_path(worktree_root);
    atomic_write_str(&draft_path, &rendered)?;

    Ok(quads.len())
}

/// Reads and parses `.grafr/plan-draft.trig` if present, returning `(has_draft, agent_id, triples)`.
pub fn read_plan_draft_triples(
    worktree_root: &Path,
) -> Result<(bool, Option<String>, Vec<Triple>), VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let draft_path = plan_draft_path(worktree_root);
    if !draft_path.is_file() {
        return Ok((false, None, Vec::new()));
    }
    let raw = fs::read_to_string(&draft_path)?;
    if raw.trim().is_empty() {
        return Ok((false, None, Vec::new()));
    }
    let quads = parse_canonical_trig(&raw, ".grafr/plan-draft.trig")?;
    if quads.is_empty() {
        return Ok((false, None, Vec::new()));
    }

    let p_was_attributed = format!("{PROV_NAMESPACE}wasAttributedTo");
    let mut agent_id = None;
    let mut triples = Vec::with_capacity(quads.len());
    for q in quads {
        if agent_id.is_none()
            && q.predicate.as_str() == p_was_attributed
            && let Term::NamedNode(ref o) = q.object
        {
            agent_id = Some(o.as_str().to_string());
        }
        triples.push(Triple::new(q.subject, q.predicate, q.object));
    }
    triples.sort_by(cmp_triples);
    triples.dedup();

    let has_ops = !parse_desired_operations(&triples).is_empty();
    Ok((has_ops, agent_id, triples))
}

/// Evaluates `.grafr/plan-draft.trig` against pre-fetched `actual_triples`.
pub fn read_plan_draft(
    worktree_root: &Path,
    actual_triples: &[Triple],
    include_heuristic: bool,
) -> Result<PlanDraftStatus, VerifyError> {
    read_plan_draft_with_semantic(worktree_root, actual_triples, &[], include_heuristic)
}

fn read_plan_draft_with_semantic(
    worktree_root: &Path,
    actual_triples: &[Triple],
    semantic_triples: &[Triple],
    include_heuristic: bool,
) -> Result<PlanDraftStatus, VerifyError> {
    let (has_draft, agent_id, draft_triples) = read_plan_draft_triples(worktree_root)?;
    let draft_quad_count = draft_triples.len();
    let desired_slice: &[Triple] = if has_draft { &draft_triples } else { &[] };
    let plan = evaluate_change_plan_with_context(
        desired_slice,
        actual_triples,
        semantic_triples,
        include_heuristic,
        &PlanEvalContext::default(),
    );

    Ok(PlanDraftStatus {
        has_draft,
        agent_id,
        draft_quad_count,
        plan,
    })
}

/// Syncs `actual_triples` and `semantic_triples` via `backend` and evaluates `.grafr/plan-draft.trig`.
pub fn read_plan_draft_with_backend(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    include_heuristic: bool,
) -> Result<PlanDraftStatus, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    backend.sync_worktree(worktree_root)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    read_plan_draft_with_semantic(
        worktree_root,
        &actual_triples,
        &semantic_triples,
        include_heuristic,
    )
}

/// Promotes `.grafr/plan-draft.trig` -> `.grafr/desired.trig` and clears `.grafr/plan-draft.trig`.
///
/// Strictly requires `PlanActor::HumanLocal`; external coding/MCP agents are denied fail-closed.
pub fn approve_plan_draft(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    actor: PlanActor,
    replace_active: bool,
) -> Result<PlanStatusReport, VerifyError> {
    if matches!(
        evaluate_plan_transition(
            actor,
            PlanSurface::PlanDraft,
            PlanTransition::ApproveDraftToActive,
            true,
            false,
            replace_active,
        ),
        PlanDraftDecision::DenyUnauthorizedActor
    ) {
        return Err(VerifyError::InvalidPlan(
            "only local human operators may approve a Change Plan draft into .grafr/desired.trig"
                .to_string(),
        ));
    }

    ensure_worktree_initialized(worktree_root)?;

    let (draft_has_ops, _agent_id, draft_triples) = read_plan_draft_triples(worktree_root)?;
    let active_triples = backend.fetch_graph_triples(GraphKind::Desired)?;
    let active_has_ops = !parse_desired_operations(&active_triples).is_empty();

    match evaluate_plan_transition(
        actor,
        PlanSurface::PlanDraft,
        PlanTransition::ApproveDraftToActive,
        draft_has_ops,
        active_has_ops,
        replace_active,
    ) {
        PlanDraftDecision::Allow => {}
        PlanDraftDecision::DenyUnauthorizedActor => {
            return Err(VerifyError::InvalidPlan(
                "only local human operators may approve a Change Plan draft into .grafr/desired.trig"
                    .to_string(),
            ));
        }
        PlanDraftDecision::DenyEmptyDraft => {
            return Err(VerifyError::InvalidPlan(
                "no active Change Plan draft found in .grafr/plan-draft.trig".to_string(),
            ));
        }
        PlanDraftDecision::DenyActivePlanExists => {
            return Err(VerifyError::InvalidPlan(
                "an active Change Plan already exists in .grafr/desired.trig; pass --replace-active (or replace_active: true) to overwrite it"
                    .to_string(),
            ));
        }
    }

    backend.commit_desired_triples(&draft_triples)?;
    let draft_path = plan_draft_path(worktree_root);
    if draft_path.is_file() {
        fs::remove_file(&draft_path)?;
    }

    backend.sync_worktree(worktree_root)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    Ok(evaluate_change_plan_with_context(
        &draft_triples,
        &actual_triples,
        &semantic_triples,
        false,
        &PlanEvalContext::default(),
    ))
}

/// Discards `.grafr/plan-draft.trig`. Strictly requires `PlanActor::HumanLocal`.
pub fn discard_plan_draft(worktree_root: &Path, actor: PlanActor) -> Result<bool, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

    match evaluate_plan_transition(
        actor,
        PlanSurface::PlanDraft,
        PlanTransition::DiscardDraft,
        false,
        false,
        false,
    ) {
        PlanDraftDecision::Allow => {}
        _ => {
            return Err(VerifyError::InvalidPlan(
                "only local human operators may discard a Change Plan draft".to_string(),
            ));
        }
    }

    let draft_path = plan_draft_path(worktree_root);
    if draft_path.is_file() {
        fs::remove_file(&draft_path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

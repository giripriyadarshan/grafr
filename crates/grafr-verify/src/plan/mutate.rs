//! Change Plan write-through mutations (`add_*`, `bind_change_operation`, `remove_change_operation`,
//! and `complete_change_plan`).

use std::collections::BTreeSet;
use std::path::Path;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, change_operation_iri, gr_node, normalize_repo_path,
};
use grafr_core::rdf::cmp_triples;
use grafr_kernel::curation::can_complete_change_plan;
use grafr_kernel::iri::is_concrete_code_entity_iri;
use grafr_kernel::scope_fence::normalize_fence_path;
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};

use crate::plan::evaluate::{
    ActualGraphIndex, evaluate_change_plan, evaluate_change_plan_from_triples,
};
use crate::plan::model::{
    AcceptanceCriterionSpec, AddedPlanOperationReport, BindOperationReport, CompletePlanReport,
    ForbidEntitySpec, ForbidRelationSpec, FreezeInterfaceSpec, IntentSpecInput, PlanBackend,
    PlanMutation, PlanMutationOutcome, PlanOperationKind, RequireContractSpec, RequireEntitySpec,
    RequireRelationSpec, RequireTestSpec, ScopeFenceSpec, ensure_worktree_initialized,
    normalize_concept_iri, normalize_contract_polarity, normalize_entity_kind,
    normalize_entity_or_endpoint_ref, normalize_relation_kind, normalize_role_iri,
    parse_non_blank_iri,
};
use crate::report::VerifyError;

/// Applies any `PlanMutation` variant and writes through atomically to `.grafr/desired.trig`.
pub fn apply_plan_mutation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    mutation: PlanMutation,
) -> Result<PlanMutationOutcome, VerifyError> {
    match mutation {
        PlanMutation::AddRequireEntity(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_require_entity(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddRequireRelation(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_require_relation(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddForbidRelation(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_forbid_relation(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddIntentSpec(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_intent_spec(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddScopeFence(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_scope_fence(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddRequireContract(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_require_contract(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddForbidEntity(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_forbid_entity(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddFreezeInterface(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_freeze_interface(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddRequireTest(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_require_test(worktree_root, backend, &spec)?,
        )),
        PlanMutation::AddAcceptanceCriterion(spec) => Ok(PlanMutationOutcome::OperationAdded(
            add_acceptance_criterion(worktree_root, backend, &spec)?,
        )),
        PlanMutation::BindOperation {
            operation_iri,
            realized_entity_iri,
        } => Ok(PlanMutationOutcome::OperationBound(bind_change_operation(
            worktree_root,
            backend,
            &operation_iri,
            &realized_entity_iri,
        )?)),
        PlanMutation::RemoveOperation { operation_iri } => {
            let removed = remove_change_operation(worktree_root, backend, &operation_iri)?;
            Ok(PlanMutationOutcome::OperationRemoved {
                operation_iri,
                removed,
            })
        }
        PlanMutation::CompletePlan {
            force,
            include_heuristic,
        } => Ok(PlanMutationOutcome::PlanCompleted(complete_change_plan(
            worktree_root,
            backend,
            force,
            include_heuristic,
        )?)),
    }
}

pub fn build_require_entity_triples(
    spec: &RequireEntitySpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let entity_kind = match spec.entity_kind.as_deref().map(str::trim) {
        Some(k) if !k.is_empty() => Some(normalize_entity_kind(k)?),
        _ => None,
    };
    let repo_path = spec
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_repo_path);
    let qualified_name = spec
        .qualified_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let target_entity = match spec.target_entity.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => Some(normalize_entity_or_endpoint_ref(t)?),
        _ => None,
    };
    let bound_concept = match spec.bound_concept.as_deref().map(str::trim) {
        Some(c) if !c.is_empty() => Some(normalize_concept_iri(c)?),
        _ => None,
    };
    let mut roles = Vec::new();
    for r in &spec.required_roles {
        let trimmed = r.trim();
        if !trimmed.is_empty() {
            roles.push(normalize_role_iri(trimmed)?);
        }
    }
    roles.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    roles.dedup();

    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if entity_kind.is_none()
        && repo_path.is_none()
        && qualified_name.is_none()
        && target_entity.is_none()
        && intent_prompt.is_none()
    {
        return Err(VerifyError::InvalidPlan(
            "RequireEntity must specify at least one of entity_kind, target_entity, repo_path, qualified_name, or intent_prompt"
                .to_string(),
        ));
    }

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "target={}|kind={}|path={}|qname={}|concept={}|intent={}",
                target_entity.as_ref().map(NamedNode::as_str).unwrap_or(""),
                entity_kind.unwrap_or(""),
                repo_path.as_deref().unwrap_or(""),
                qualified_name.as_deref().unwrap_or(""),
                bound_concept.as_ref().map(NamedNode::as_str).unwrap_or(""),
                intent_prompt.as_deref().unwrap_or(""),
            );
            change_operation_iri(PlanOperationKind::RequireEntity.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![Triple::new(
        op_node.clone(),
        rdf_type,
        gr_node("RequireEntity"),
    )];

    if let Some(target) = target_entity {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("targetEntity"),
            target,
        ));
    }
    if let Some(kind) = entity_kind {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("entityKind"),
            Literal::new_simple_literal(kind),
        ));
    }
    if let Some(ref rp) = repo_path {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("repoPath"),
            Literal::new_simple_literal(rp),
        ));
    }
    if let Some(ref qn) = qualified_name {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("qualifiedName"),
            Literal::new_simple_literal(qn),
        ));
    }
    if let Some(concept) = bound_concept {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("boundConcept"),
            concept,
        ));
    }
    for role in roles {
        op_triples.push(Triple::new(op_node.clone(), gr_node("hasRole"), role));
    }
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }
    if let Some(req_binding) = spec.require_semantic_binding {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requireSemanticBinding"),
            Literal::from(req_binding),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_require_entity(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &RequireEntitySpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_require_entity_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::RequireEntity,
        desired_quads,
    })
}

pub fn add_require_relation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &RequireRelationSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_relation_operation_triples(
        PlanOperationKind::RequireRelation,
        spec.operation_iri.as_deref(),
        &spec.source,
        &spec.target,
        spec.relation_kind.as_deref(),
        spec.intent_prompt.as_deref(),
    )?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::RequireRelation,
        desired_quads,
    })
}

pub fn add_forbid_relation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &ForbidRelationSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_relation_operation_triples(
        PlanOperationKind::ForbidRelation,
        spec.operation_iri.as_deref(),
        &spec.source,
        &spec.target,
        spec.relation_kind.as_deref(),
        spec.intent_prompt.as_deref(),
    )?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::ForbidRelation,
        desired_quads,
    })
}

pub fn build_relation_operation_triples(
    kind: PlanOperationKind,
    explicit_iri: Option<&str>,
    raw_source: &str,
    raw_target: &str,
    raw_rel_kind: Option<&str>,
    raw_intent: Option<&str>,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let source_node = normalize_entity_or_endpoint_ref(raw_source)?;
    let target_node = normalize_entity_or_endpoint_ref(raw_target)?;
    let rel_kind = match raw_rel_kind.map(str::trim) {
        Some(rk) if !rk.is_empty() => Some(normalize_relation_kind(rk)?),
        _ => None,
    };
    let intent_prompt = raw_intent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let op_node = match explicit_iri.map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "src={}|kind={}|dst={}",
                source_node.as_str(),
                rel_kind.unwrap_or("*"),
                target_node.as_str()
            );
            change_operation_iri(kind.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node(kind.as_ontology_local())),
        Triple::new(op_node.clone(), gr_node("relationSource"), source_node),
        Triple::new(op_node.clone(), gr_node("relationTarget"), target_node),
    ];

    if let Some(rk) = rel_kind {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("relationKind"),
            Literal::new_simple_literal(rk),
        ));
    }
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn build_intent_spec_triples(
    spec: &IntentSpecInput,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let prompt = spec.intent_prompt.trim();
    if prompt.is_empty() {
        return Err(VerifyError::InvalidPlan(
            "IntentSpec requires a non-empty `intent_prompt`".to_string(),
        ));
    }

    let target_entity = match spec.target_entity.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => Some(normalize_entity_or_endpoint_ref(t)?),
        _ => None,
    };
    let bound_concept = match spec.bound_concept.as_deref().map(str::trim) {
        Some(c) if !c.is_empty() => Some(normalize_concept_iri(c)?),
        _ => None,
    };

    if target_entity.is_none() && bound_concept.is_none() {
        return Err(VerifyError::InvalidPlan(
            "IntentSpec requires a target scope (`target_entity` and/or `bound_concept`)"
                .to_string(),
        ));
    }

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "target={}|concept={}|prompt={}",
                target_entity.as_ref().map(NamedNode::as_str).unwrap_or(""),
                bound_concept.as_ref().map(NamedNode::as_str).unwrap_or(""),
                prompt,
            );
            change_operation_iri(PlanOperationKind::IntentSpec.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node("IntentSpec")),
        Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ),
    ];

    if let Some(target) = target_entity {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("targetEntity"),
            target,
        ));
    }
    if let Some(concept) = bound_concept {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("boundConcept"),
            concept,
        ));
    }
    if let Some(test_target) = spec
        .required_test_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = normalize_entity_or_endpoint_ref(test_target)?;
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestTarget"),
            Literal::new_simple_literal(normalized.as_str()),
        ));
    }
    if let Some(cmd) = spec
        .required_test_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestCommand"),
            Literal::new_simple_literal(cmd),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_intent_spec(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &IntentSpecInput,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_intent_spec_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::IntentSpec,
        desired_quads,
    })
}

pub fn build_scope_fence_triples(
    spec: &ScopeFenceSpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let mut allowed = BTreeSet::new();
    for raw in &spec.allowed_prefixes {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_fence_path(trimmed).ok_or_else(|| {
            VerifyError::InvalidPlan(format!(
                "invalid ScopeFence allowedPathPrefix '{trimmed}': path must be repository-relative with no '..' escapes or control bytes"
            ))
        })?;
        allowed.insert(norm);
    }

    let mut frozen = BTreeSet::new();
    for raw in &spec.frozen_prefixes {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_fence_path(trimmed).ok_or_else(|| {
            VerifyError::InvalidPlan(format!(
                "invalid ScopeFence frozenPathPrefix '{trimmed}': path must be repository-relative with no '..' escapes or control bytes"
            ))
        })?;
        frozen.insert(norm);
    }

    if allowed.is_empty() && frozen.is_empty() {
        return Err(VerifyError::InvalidPlan(
            "ScopeFence requires at least one non-empty allowedPathPrefix or frozenPathPrefix"
                .to_string(),
        ));
    }

    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let allowed_key: Vec<&str> = allowed.iter().map(String::as_str).collect();
            let frozen_key: Vec<&str> = frozen.iter().map(String::as_str).collect();
            let key = format!(
                "allow={}|freeze={}",
                allowed_key.join(","),
                frozen_key.join(",")
            );
            change_operation_iri(PlanOperationKind::ScopeFence.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![Triple::new(
        op_node.clone(),
        rdf_type,
        gr_node("ScopeFence"),
    )];
    for prefix in allowed {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("allowedPathPrefix"),
            Literal::new_simple_literal(&prefix),
        ));
    }
    for prefix in frozen {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("frozenPathPrefix"),
            Literal::new_simple_literal(&prefix),
        ));
    }
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_scope_fence(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &ScopeFenceSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_scope_fence_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::ScopeFence,
        desired_quads,
    })
}

pub fn build_require_contract_triples(
    spec: &RequireContractSpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let key_trimmed = spec.contract_key.trim();
    if key_trimmed.is_empty() {
        return Err(VerifyError::InvalidPlan(
            "RequireContract requires a non-empty `contract_key`".to_string(),
        ));
    }
    let target_entity = match spec.target_entity.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => Some(normalize_entity_or_endpoint_ref(t)?),
        _ => None,
    };
    let polarity = match spec.polarity.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => Some(normalize_contract_polarity(p)?),
        _ => None,
    };
    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "target={}|contract={}|polarity={}",
                target_entity.as_ref().map(NamedNode::as_str).unwrap_or(""),
                key_trimmed,
                polarity.unwrap_or("*"),
            );
            change_operation_iri(PlanOperationKind::RequireContract.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node("RequireContract")),
        Triple::new(
            op_node.clone(),
            gr_node("requiredContractKey"),
            Literal::new_simple_literal(key_trimmed),
        ),
    ];
    if let Some(target) = target_entity {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("targetEntity"),
            target,
        ));
    }
    if let Some(pol) = polarity {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("contractPolarity"),
            Literal::new_simple_literal(pol),
        ));
    }
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_require_contract(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &RequireContractSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_require_contract_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::RequireContract,
        desired_quads,
    })
}

pub fn build_forbid_entity_triples(
    spec: &ForbidEntitySpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let target_node = normalize_entity_or_endpoint_ref(&spec.target)?;
    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => change_operation_iri(
            PlanOperationKind::ForbidEntity.as_slug(),
            target_node.as_str(),
        ),
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node("ForbidEntity")),
        Triple::new(op_node.clone(), gr_node("targetEntity"), target_node),
    ];
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_forbid_entity(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &ForbidEntitySpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_forbid_entity_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::ForbidEntity,
        desired_quads,
    })
}

pub fn build_freeze_interface_triples(
    spec: &FreezeInterfaceSpec,
    actual_triples_for_lookup: Option<&[Triple]>,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let target_node = normalize_entity_or_endpoint_ref(&spec.target_entity)?;
    let expected_fp = match spec
        .expected_fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(fp) => fp.to_string(),
        None => {
            let actual = actual_triples_for_lookup.ok_or_else(|| {
                VerifyError::InvalidPlan(format!(
                    "FreezeInterface requires `expected_fingerprint` or live graph:actual lookup for '{}'",
                    target_node.as_str()
                ))
            })?;
            let index = ActualGraphIndex::build(actual, false);
            index
                .entities
                .get(target_node.as_str())
                .and_then(|e| e.interface_fingerprint.clone())
                .ok_or_else(|| {
                    VerifyError::InvalidPlan(format!(
                        "unable to auto-populate gr:expectedFingerprint: entity '{}' was not found with an interfaceFingerprint in urn:grafr:graph:actual (provide --fingerprint explicitly or ensure the entity is indexed)",
                        target_node.as_str()
                    ))
                })?
        }
    };

    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => change_operation_iri(
            PlanOperationKind::FreezeInterface.as_slug(),
            target_node.as_str(),
        ),
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node("FreezeInterface")),
        Triple::new(op_node.clone(), gr_node("targetEntity"), target_node),
        Triple::new(
            op_node.clone(),
            gr_node("expectedFingerprint"),
            Literal::new_simple_literal(&expected_fp),
        ),
    ];
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_freeze_interface(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &FreezeInterfaceSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let needs_lookup = spec
        .expected_fingerprint
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty);
    let actual_triples = if needs_lookup {
        backend.sync_worktree(worktree_root)?;
        Some(backend.fetch_graph_triples(GraphKind::Actual)?)
    } else {
        None
    };

    let (op_node, op_triples) = build_freeze_interface_triples(spec, actual_triples.as_deref())?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::FreezeInterface,
        desired_quads,
    })
}

pub fn build_require_test_triples(
    spec: &RequireTestSpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let target = match spec
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(t) => Some(normalize_entity_or_endpoint_ref(t)?.as_str().to_string()),
        None => None,
    };
    let command = spec
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let linked_intent = match spec
        .linked_intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(i) => Some(parse_non_blank_iri(i, "linked_intent")?),
        None => None,
    };
    let intent_prompt = spec
        .intent_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if target.is_none() && command.is_none() {
        return Err(VerifyError::InvalidPlan(
            "RequireTest must specify at least one of `target` or `command`".to_string(),
        ));
    }

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "target={}|cmd={}|intent={}",
                target.as_deref().unwrap_or(""),
                command.as_deref().unwrap_or(""),
                linked_intent.as_ref().map(NamedNode::as_str).unwrap_or(""),
            );
            change_operation_iri(PlanOperationKind::RequireTest.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![Triple::new(
        op_node.clone(),
        rdf_type,
        gr_node("RequireTest"),
    )];
    if let Some(ref t) = target {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestTarget"),
            Literal::new_simple_literal(t),
        ));
    }
    if let Some(ref c) = command {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestCommand"),
            Literal::new_simple_literal(c),
        ));
    }
    if let Some(intent_node) = linked_intent {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("linkedIntent"),
            intent_node,
        ));
    }
    if let Some(ref prompt) = intent_prompt {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_require_test(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &RequireTestSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_require_test_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::RequireTest,
        desired_quads,
    })
}

pub fn build_acceptance_criterion_triples(
    spec: &AcceptanceCriterionSpec,
) -> Result<(NamedNode, Vec<Triple>), VerifyError> {
    let prompt = spec.intent_prompt.trim();
    if prompt.is_empty() {
        return Err(VerifyError::InvalidPlan(
            "AcceptanceCriterion requires a non-empty `intent_prompt`".to_string(),
        ));
    }
    let target = match spec
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(t) => Some(normalize_entity_or_endpoint_ref(t)?.as_str().to_string()),
        None => None,
    };
    let command = spec
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let linked_intent = match spec
        .linked_intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(i) => Some(parse_non_blank_iri(i, "linked_intent")?),
        None => None,
    };

    if target.is_none() && command.is_none() && linked_intent.is_none() {
        return Err(VerifyError::InvalidPlan(
            "AcceptanceCriterion requires at least one of `target`, `command`, or `linked_intent`"
                .to_string(),
        ));
    }

    let op_node = match spec.operation_iri.as_deref().map(str::trim) {
        Some(explicit) if !explicit.is_empty() => parse_non_blank_iri(explicit, "operation_iri")?,
        _ => {
            let key = format!(
                "target={}|cmd={}|intent={}|prompt={}",
                target.as_deref().unwrap_or(""),
                command.as_deref().unwrap_or(""),
                linked_intent.as_ref().map(NamedNode::as_str).unwrap_or(""),
                prompt,
            );
            change_operation_iri(PlanOperationKind::AcceptanceCriterion.as_slug(), &key)
        }
    };

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let mut op_triples = vec![
        Triple::new(op_node.clone(), rdf_type, gr_node("AcceptanceCriterion")),
        Triple::new(
            op_node.clone(),
            gr_node("intentPrompt"),
            Literal::new_simple_literal(prompt),
        ),
    ];
    if let Some(ref t) = target {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestTarget"),
            Literal::new_simple_literal(t),
        ));
    }
    if let Some(ref c) = command {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("requiredTestCommand"),
            Literal::new_simple_literal(c),
        ));
    }
    if let Some(intent_node) = linked_intent {
        op_triples.push(Triple::new(
            op_node.clone(),
            gr_node("linkedIntent"),
            intent_node,
        ));
    }

    Ok((op_node, op_triples))
}

pub fn add_acceptance_criterion(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &AcceptanceCriterionSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let (op_node, op_triples) = build_acceptance_criterion_triples(spec)?;
    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::AcceptanceCriterion,
        desired_quads,
    })
}

/// Records `gr:realizedBy` linking an existing `gr:RequireEntity` operation IRI in
/// `urn:grafr:graph:desired` to a concrete `CodeEntity` IRI without modifying any
/// baseline Change Plan requirement triples.
pub fn bind_change_operation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    operation_iri: &str,
    realized_entity_iri: &str,
) -> Result<BindOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

    let op_node = parse_non_blank_iri(operation_iri, "operation_iri")?;
    let entity_node = parse_non_blank_iri(realized_entity_iri, "realized_entity_iri")?;
    if !is_concrete_code_entity_iri(entity_node.as_str()) {
        return Err(VerifyError::InvalidPlan(format!(
            "realized_entity_iri '{}' must be a concrete CodeEntity IRI starting with '{}'",
            entity_node.as_str(),
            grafr_kernel::ENTITY_IRI_PREFIX
        )));
    }
    if op_node == entity_node {
        return Err(VerifyError::InvalidPlan(
            "operation_iri and realized_entity_iri must be distinct IRIs".to_string(),
        ));
    }

    backend.sync_worktree(worktree_root)?;
    let desired_triples = backend.fetch_graph_triples(GraphKind::Desired)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;

    let require_entity_cls = format!("{GR_NAMESPACE}RequireEntity");
    let mut subject_exists = false;
    let mut is_require_entity = false;

    for t in &desired_triples {
        if let NamedOrBlankNode::NamedNode(ref subj) = t.subject
            && subj == &op_node
        {
            subject_exists = true;
            if t.predicate.as_str() == RDF_TYPE_IRI
                && let Term::NamedNode(ref obj) = t.object
                && obj.as_str() == require_entity_cls
            {
                is_require_entity = true;
            }
        }
    }

    if !subject_exists {
        return Err(VerifyError::InvalidPlan(format!(
            "ChangeOperation '{}' does not exist in urn:grafr:graph:desired",
            op_node.as_str()
        )));
    }
    if !is_require_entity {
        return Err(VerifyError::InvalidPlan(format!(
            "ChangeOperation '{}' is not a gr:RequireEntity; only gr:RequireEntity operations accept gr:realizedBy bindings",
            op_node.as_str()
        )));
    }

    let realized_by_pred = format!("{GR_NAMESPACE}realizedBy");
    let mut updated: Vec<Triple> = desired_triples
        .into_iter()
        .filter(|t| {
            !(matches!(&t.subject, NamedOrBlankNode::NamedNode(s) if s == &op_node)
                && t.predicate.as_str() == realized_by_pred)
        })
        .collect();

    updated.push(Triple::new(
        op_node.clone(),
        gr_node("realizedBy"),
        entity_node.clone(),
    ));

    backend.commit_desired_triples(&updated)?;

    let status = evaluate_change_plan_from_triples(&updated, &actual_triples, false);
    let actual_index = ActualGraphIndex::build(&actual_triples, false);
    let entity_exists_in_actual = actual_index.entities.contains_key(entity_node.as_str());
    let op_eval = status
        .operations
        .iter()
        .find(|op| op.operation_iri == op_node.as_str());
    let satisfied = op_eval.is_some_and(|op| op.satisfied);
    let message = op_eval
        .map(|op| op.message.clone())
        .unwrap_or_else(|| "Recorded gr:realizedBy binding".to_string());

    Ok(BindOperationReport {
        operation_iri: op_node.as_str().to_string(),
        realized_entity_iri: entity_node.as_str().to_string(),
        entity_exists_in_actual,
        satisfied,
        message,
    })
}

pub fn remove_change_operation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    operation_iri: &str,
) -> Result<bool, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    let op_node = parse_non_blank_iri(operation_iri, "operation_iri")?;
    let existing = backend.fetch_graph_triples(GraphKind::Desired)?;
    let before_len = existing.len();
    let remaining: Vec<Triple> = existing
        .into_iter()
        .filter(|t| !matches!(&t.subject, NamedOrBlankNode::NamedNode(s) if s == &op_node))
        .collect();
    let removed = remaining.len() != before_len;
    if removed {
        backend.commit_desired_triples(&remaining)?;
    }
    Ok(removed)
}

/// Verifies active Change Operations are satisfied (unless `force == true`) and clears
/// `.grafr/desired.trig` back to empty canonical TriG at rest.
pub fn complete_change_plan(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    force: bool,
    include_heuristic: bool,
) -> Result<CompletePlanReport, VerifyError> {
    let status = evaluate_change_plan(worktree_root, backend, include_heuristic)?;
    if !can_complete_change_plan(status.all_satisfied, force) {
        let mut reasons = Vec::new();
        for op in &status.operations {
            if !op.satisfied {
                reasons.push(format!(
                    "{} ({:?}): {}",
                    op.operation_iri, op.kind, op.message
                ));
            }
        }
        return Err(VerifyError::PlanUnsatisfied(format!(
            "{} unsatisfied Change Operation(s): {}",
            status.unsatisfied_count,
            reasons.join("; ")
        )));
    }

    let cleared_operations = status.total_operations;
    backend.commit_desired_triples(&[])?;

    Ok(CompletePlanReport {
        cleared_operations,
        forced: force,
    })
}

fn upsert_operation_triples(
    backend: &PlanBackend<'_>,
    op_node: &NamedNode,
    op_triples: &[Triple],
) -> Result<usize, VerifyError> {
    let mut all = backend.fetch_graph_triples(GraphKind::Desired)?;
    all.retain(|t| !matches!(&t.subject, NamedOrBlankNode::NamedNode(s) if s == op_node));
    all.extend_from_slice(op_triples);
    all.sort_by(cmp_triples);
    all.dedup();
    backend.commit_desired_triples(&all)?;
    Ok(all.len())
}

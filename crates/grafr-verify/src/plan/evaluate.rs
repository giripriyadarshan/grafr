//! Deterministic Change Plan evaluation over `urn:grafr:graph:desired` and `urn:grafr:graph:actual`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, RDFS_NAMESPACE, code_entity_iri, module_iri,
    normalize_repo_path,
};
use grafr_kernel::scope_fence::{ScopeFenceDecision, ScopeFencePolicy, evaluate_scope_fence_path};
use oxrdf::{NamedOrBlankNode, Term, Triple};

use crate::plan::model::{
    EvaluatedPlanOperation, PlanBackend, PlanOperationKind, PlanStatusReport, ViolatingRelation,
    ensure_worktree_initialized, normalize_contract_polarity, normalize_entity_kind,
    normalize_entity_or_endpoint_ref, normalize_relation_kind, normalize_role_iri, term_as_str,
};
use crate::report::{EdgeConfidenceSummary, TestEvidenceSummary, VerifyError};
use crate::shacl_gate::filter_and_normalize_actual_relations;

/// Optional runtime & repository context for diff-aware and behavioral-command-aware evaluation.
#[derive(Debug, Clone, Default)]
pub struct PlanEvalContext {
    /// Enforce Zero Undocumented Additions even if `gr:requireSemanticBinding` is absent from `.grafr/desired.trig`.
    pub require_bindings_override: bool,
    /// Concrete newly added public entity IRIs relative to baseline (e.g. `HEAD`).
    pub newly_added_public_entities: BTreeSet<String>,
    /// Changed working-tree repository-relative paths for `ScopeFence` evaluation.
    pub changed_repo_paths: Option<Vec<String>>,
    /// Explicit human override waiving Scope Fence enforcement.
    pub allow_governance_edits: bool,
    /// When `true`, `RequireTest` / `AcceptanceCriterion` / `IntentSpec` ops declaring `gr:requiredTestCommand`
    /// require an entry in `command_results` with `Ok(true)`.
    pub check_test_commands: bool,
    /// Results of Stage 3 `gr:requiredTestCommand` executions: `Ok(passed)` or `Err(reason)`.
    pub command_results: BTreeMap<String, Result<bool, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveScopeFence {
    pub operation_iri: String,
    pub allowed_prefixes: Vec<String>,
    pub frozen_prefixes: Vec<String>,
}

/// Extracts all active `gr:ScopeFence` operations from parsed `desired_triples`.
pub fn extract_scope_fences_from_triples(desired_triples: &[Triple]) -> Vec<ActiveScopeFence> {
    let parsed = parse_desired_operations(desired_triples);
    parsed
        .into_iter()
        .filter_map(|(op_iri, raw)| {
            if raw.kind == Some(PlanOperationKind::ScopeFence) {
                Some(ActiveScopeFence {
                    operation_iri: op_iri,
                    allowed_prefixes: raw.allowed_prefixes.into_iter().collect(),
                    frozen_prefixes: raw.frozen_prefixes.into_iter().collect(),
                })
            } else {
                None
            }
        })
        .collect()
}

/// Extracts all distinct `gr:requiredTestCommand` strings declared on active plan operations.
pub fn extract_required_test_commands(desired_triples: &[Triple]) -> Vec<String> {
    let parsed = parse_desired_operations(desired_triples);
    let mut cmds = BTreeSet::new();
    for raw in parsed.into_values() {
        if let Some(cmd) = raw.required_test_command {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                cmds.insert(trimmed.to_string());
            }
        }
    }
    cmds.into_iter().collect()
}

/// Evaluates `urn:grafr:graph:desired` against live `urn:grafr:graph:actual` and
/// `urn:grafr:graph:semantic`.
pub fn evaluate_change_plan(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    include_heuristic: bool,
) -> Result<PlanStatusReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    backend.sync_worktree(worktree_root)?;
    let desired_triples = backend.fetch_graph_triples(GraphKind::Desired)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    Ok(evaluate_change_plan_with_context(
        &desired_triples,
        &actual_triples,
        &semantic_triples,
        include_heuristic,
        &PlanEvalContext::default(),
    ))
}

/// Pure deterministic evaluation of `urn:grafr:graph:desired` triples against
/// `urn:grafr:graph:actual` triples.
pub fn evaluate_change_plan_from_triples(
    desired_triples: &[Triple],
    actual_triples: &[Triple],
    include_heuristic: bool,
) -> PlanStatusReport {
    evaluate_change_plan_with_context(
        desired_triples,
        actual_triples,
        &[],
        include_heuristic,
        &PlanEvalContext::default(),
    )
}

/// Context-aware Change Plan evaluation supporting `gr:requireSemanticBinding`, `ScopeFence`
/// diffs, `gr:verifies` test traceability, and Stage 3 `gr:requiredTestCommand` outcomes.
pub fn evaluate_change_plan_with_context(
    desired_triples: &[Triple],
    actual_triples: &[Triple],
    semantic_triples: &[Triple],
    include_heuristic: bool,
    ctx: &PlanEvalContext,
) -> PlanStatusReport {
    let parsed_ops = parse_desired_operations(desired_triples);
    let plan_require_binding =
        ctx.require_bindings_override || desired_has_require_semantic_binding(desired_triples);

    if parsed_ops.is_empty() && !plan_require_binding {
        return PlanStatusReport {
            active: false,
            all_satisfied: true,
            structural_satisfied: true,
            include_heuristic,
            total_operations: 0,
            satisfied_count: 0,
            unsatisfied_count: 0,
            operations: Vec::new(),
        };
    }

    let actual_index = ActualGraphIndex::build(actual_triples, include_heuristic);
    let semantic_index = SemanticBindingsIndex::build(semantic_triples);

    // Pass 1: Evaluate `RequireEntity` operations first and build placeholder resolution maps.
    let mut require_entity_resolution: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut placeholder_alias_map: BTreeMap<String, String> = BTreeMap::new();
    let mut evaluated_by_iri: BTreeMap<String, EvaluatedPlanOperation> = BTreeMap::new();

    for (op_iri, raw) in &parsed_ops {
        if raw.kind != Some(PlanOperationKind::RequireEntity) {
            continue;
        }
        let enforce_binding = plan_require_binding || raw.require_semantic_binding == Some(true);
        let eval =
            evaluate_require_entity(op_iri, raw, &actual_index, &semantic_index, enforce_binding);
        require_entity_resolution.insert(op_iri.clone(), eval.resolved_entity_iri.clone());
        if let Some(ref resolved) = eval.resolved_entity_iri
            && let Some(ref placeholder_target) = raw.target_entity
            && placeholder_target != resolved
        {
            placeholder_alias_map.insert(placeholder_target.clone(), resolved.clone());
        }
        evaluated_by_iri.insert(op_iri.clone(), eval);
    }

    // Pass 2: Evaluate structural, contract, freeze, scope, and test-evidence operations.
    for (op_iri, raw) in &parsed_ops {
        let Some(kind) = raw.kind else {
            continue;
        };
        if matches!(
            kind,
            PlanOperationKind::RequireEntity | PlanOperationKind::IntentSpec
        ) {
            continue;
        }
        let eval = match kind {
            PlanOperationKind::RequireEntity | PlanOperationKind::IntentSpec => unreachable!(),
            PlanOperationKind::RequireRelation => evaluate_require_relation(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
            PlanOperationKind::ForbidRelation => evaluate_forbid_relation(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
            PlanOperationKind::ScopeFence => evaluate_scope_fence_op(op_iri, raw, ctx),
            PlanOperationKind::RequireContract => evaluate_require_contract(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
            PlanOperationKind::ForbidEntity => evaluate_forbid_entity(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
            PlanOperationKind::FreezeInterface => evaluate_freeze_interface(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
            PlanOperationKind::RequireTest | PlanOperationKind::AcceptanceCriterion => {
                evaluate_test_criterion_op(
                    op_iri,
                    kind,
                    raw,
                    &actual_index,
                    &require_entity_resolution,
                    &placeholder_alias_map,
                    ctx,
                )
            }
        };
        evaluated_by_iri.insert(op_iri.clone(), eval);
    }

    // Pass 3: Evaluate `IntentSpec` operations with visibility into Pass 2 `RequireTest`,
    // `AcceptanceCriterion`, and `RequireContract` evaluations so linked intents are non-vacuous.
    let pass2_snapshot: Vec<EvaluatedPlanOperation> = evaluated_by_iri.values().cloned().collect();
    for (op_iri, raw) in &parsed_ops {
        if raw.kind != Some(PlanOperationKind::IntentSpec) {
            continue;
        }
        let eval = evaluate_intent_spec(
            op_iri,
            raw,
            &actual_index,
            &require_entity_resolution,
            &placeholder_alias_map,
            &pass2_snapshot,
            ctx,
        );
        evaluated_by_iri.insert(op_iri.clone(), eval);
    }

    // Zero Undocumented Additions: enforce documented `gr:SemanticBinding` on newly added public
    // entities when `gr:requireSemanticBinding true` or `--require-bindings` is enabled.
    if plan_require_binding && !ctx.newly_added_public_entities.is_empty() {
        let already_checked: BTreeSet<String> = evaluated_by_iri
            .values()
            .filter_map(|op| op.resolved_entity_iri.clone())
            .collect();

        for new_ent_iri in &ctx.newly_added_public_entities {
            if already_checked.contains(new_ent_iri) {
                continue;
            }
            if !semantic_index.has_documented_binding(new_ent_iri) {
                let mut h = blake3::Hasher::new();
                h.update(b"grafr:undocumented-addition:v1\0");
                h.update(new_ent_iri.as_bytes());
                let synthetic_op_iri = format!(
                    "urn:grafr:plan:require-binding:{}",
                    &h.finalize().to_hex()[..24]
                );
                let mut op = EvaluatedPlanOperation::base(
                    synthetic_op_iri.clone(),
                    PlanOperationKind::RequireEntity,
                    false,
                    format!(
                        "Newly added public CodeEntity <{new_ent_iri}> lacks a gr:SemanticBinding with a non-empty rdfs:comment rationale"
                    ),
                );
                op.target_entity = Some(new_ent_iri.clone());
                op.resolved_entity_iri = Some(new_ent_iri.clone());
                op.require_semantic_binding = Some(true);
                evaluated_by_iri.insert(synthetic_op_iri, op);
            }
        }
    }

    let operations: Vec<EvaluatedPlanOperation> = evaluated_by_iri.into_values().collect();
    let total_operations = operations.len();
    let satisfied_count = operations.iter().filter(|op| op.satisfied).count();
    let unsatisfied_count = total_operations.saturating_sub(satisfied_count);
    let all_satisfied = unsatisfied_count == 0;
    let structural_satisfied = operations
        .iter()
        .filter(|op| !matches!(op.kind, PlanOperationKind::IntentSpec))
        .all(|op| op.satisfied)
        && operations
            .iter()
            .filter(|op| op.kind == PlanOperationKind::IntentSpec)
            .all(|op| op.satisfied);

    PlanStatusReport {
        active: !operations.is_empty(),
        all_satisfied,
        structural_satisfied,
        include_heuristic,
        total_operations,
        satisfied_count,
        unsatisfied_count,
        operations,
    }
}

/// Summarizes test & contract verification evidence across a `PlanStatusReport`.
pub fn summarize_test_evidence(status: &PlanStatusReport) -> TestEvidenceSummary {
    let mut summary = TestEvidenceSummary::default();
    for op in &status.operations {
        match op.kind {
            PlanOperationKind::IntentSpec => match op.intent_verification_quality.as_deref() {
                Some("verified_with_test") => summary.verified_with_test += 1,
                Some("verified_with_contract") => summary.verified_with_contract += 1,
                _ => summary.advisory_no_evidence += 1,
            },
            PlanOperationKind::RequireTest | PlanOperationKind::AcceptanceCriterion => {
                summary.require_test_total += 1;
                if op.satisfied {
                    summary.require_test_satisfied += 1;
                }
            }
            _ => {}
        }
    }
    summary
}

/// Summarizes `Resolved` vs `Heuristic` `gr:StructuralRelation` counts across `actual_triples`
/// (or restricted to `focus_entities` when non-empty).
pub fn summarize_edge_confidence(
    actual_triples: &[Triple],
    focus_entities: &BTreeSet<String>,
) -> EdgeConfidenceSummary {
    let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");
    let p_rel_source = format!("{GR_NAMESPACE}relationSource");
    let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
    let p_rel_kind = format!("{GR_NAMESPACE}relationKind");
    let p_res_conf = format!("{GR_NAMESPACE}resolutionConfidence");

    let mut rel_iris = BTreeSet::new();
    for t in actual_triples {
        if t.predicate.as_str() == RDF_TYPE_IRI
            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
            && o.as_str() == cls_struct_rel
        {
            rel_iris.insert(s.as_str().to_string());
        }
    }

    #[derive(Default)]
    struct RelMeta {
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
        conf: Option<String>,
    }
    let mut map: BTreeMap<String, RelMeta> = BTreeMap::new();
    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        if !rel_iris.contains(s.as_str()) {
            continue;
        }
        let entry = map.entry(s.as_str().to_string()).or_default();
        let p = t.predicate.as_str();
        if p == p_rel_source {
            if let Term::NamedNode(o) = &t.object {
                entry.src = Some(o.as_str().to_string());
            }
        } else if p == p_rel_target {
            if let Term::NamedNode(o) = &t.object {
                entry.dst = Some(o.as_str().to_string());
            }
        } else if p == p_rel_kind {
            if let Some(v) = term_as_str(&t.object) {
                entry.kind = Some(v.to_string());
            }
        } else if p == p_res_conf
            && let Some(v) = term_as_str(&t.object)
        {
            entry.conf = Some(v.to_string());
        }
    }

    let mut resolved = 0usize;
    let mut heuristic = 0usize;
    for r in map.into_values() {
        if r.kind
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("defines"))
        {
            continue;
        }
        if !focus_entities.is_empty() {
            let touches = r.src.as_ref().is_some_and(|s| focus_entities.contains(s))
                || r.dst.as_ref().is_some_and(|d| focus_entities.contains(d));
            if !touches {
                continue;
            }
        }
        if r.conf
            .as_deref()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("heuristic"))
        {
            heuristic += 1;
        } else {
            resolved += 1;
        }
    }

    EdgeConfidenceSummary::from_counts(resolved, heuristic)
}

/// Identifies newly added public non-test `CodeEntity` / `Endpoint` / `Module` IRIs relative to
/// `baseline` (`HEAD` when `baseline` is `blake3:...` or a Git revision) using only `git` CLI and
/// `actual_triples` (preserving zero dependency on `grafr-extract`).
pub fn collect_newly_added_public_entities(
    worktree_root: &Path,
    baseline: &str,
    actual_triples: &[Triple],
) -> BTreeSet<String> {
    let actual_index = ActualGraphIndex::build(actual_triples, false);
    let rev = if baseline.starts_with("blake3:") {
        "HEAD"
    } else {
        baseline
    };
    let resolved_rev = Command::new("git")
        .current_dir(worktree_root)
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let mut changed_paths = BTreeSet::new();
    if let Some(ref commit_sha) = resolved_rev
        && let Ok(out) = Command::new("git")
            .current_dir(worktree_root)
            .args(["diff", "--name-only", commit_sha])
            .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                changed_paths.insert(normalize_repo_path(trimmed));
            }
        }
    }
    if let Ok(out) = Command::new("git")
        .current_dir(worktree_root)
        .args(["ls-files", "--others", "--exclude-standard"])
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                changed_paths.insert(normalize_repo_path(trimmed));
            }
        }
    }

    let mut new_public_entities = BTreeSet::new();
    for path in changed_paths {
        if path.starts_with(".grafr/") || path == ".gitattributes" || path.starts_with("fixtures/")
        {
            continue;
        }
        let baseline_blob = resolved_rev.as_deref().and_then(|sha| {
            let out = Command::new("git")
                .current_dir(worktree_root)
                .args(["show", &format!("{sha}:{path}")])
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        });

        let mut public_non_modules_in_file = Vec::new();
        let mut public_module_iri: Option<String> = None;

        for ent in actual_index.entities.values() {
            if ent.repo_path.as_deref() != Some(path.as_str()) || ent.is_test_entity {
                continue;
            }
            if !ent.is_public() {
                continue;
            }
            if ent.is_only_module() {
                public_module_iri = Some(ent.iri.clone());
            } else {
                public_non_modules_in_file.push(ent);
            }
        }

        match baseline_blob {
            None => {
                // Entire file is newly added relative to baseline.
                if !public_non_modules_in_file.is_empty() {
                    for ent in public_non_modules_in_file {
                        new_public_entities.insert(ent.iri.clone());
                    }
                } else if let Some(mod_iri) = public_module_iri {
                    new_public_entities.insert(mod_iri);
                }
            }
            Some(ref old_text) => {
                // Existing file modified: detect newly introduced public symbols absent from baseline text.
                for ent in public_non_modules_in_file {
                    if let Some(ref qname) = ent.qualified_name {
                        let short = short_symbol_name(qname);
                        if !short.is_empty() && !old_text.contains(short) {
                            new_public_entities.insert(ent.iri.clone());
                        }
                    }
                }
            }
        }
    }

    new_public_entities
}

fn short_symbol_name(qname: &str) -> &str {
    let base = qname.split('(').next().unwrap_or(qname);
    base.rsplit("::")
        .next()
        .unwrap_or(base)
        .rsplit('.')
        .next()
        .unwrap_or(base)
        .trim()
}

#[derive(Default)]
pub(crate) struct RawDesiredOperation {
    pub kind: Option<PlanOperationKind>,
    pub target_entity: Option<String>,
    pub subject_entity: Option<String>,
    pub entity_kind: Option<String>,
    pub repo_path: Option<String>,
    pub qualified_name: Option<String>,
    pub bound_concept: Option<String>,
    pub required_roles: BTreeSet<String>,
    pub realized_by: Option<String>,
    pub relation_source: Option<String>,
    pub relation_target: Option<String>,
    pub relation_kind: Option<String>,
    pub intent_prompt: Option<String>,
    pub allowed_prefixes: BTreeSet<String>,
    pub frozen_prefixes: BTreeSet<String>,
    pub required_contract_key: Option<String>,
    pub contract_polarity: Option<String>,
    pub expected_fingerprint: Option<String>,
    pub required_test_target: Option<String>,
    pub required_test_command: Option<String>,
    pub linked_intent: Option<String>,
    pub require_semantic_binding: Option<bool>,
}

fn desired_has_require_semantic_binding(desired_triples: &[Triple]) -> bool {
    let p_req_binding = format!("{GR_NAMESPACE}requireSemanticBinding");
    desired_triples.iter().any(|t| {
        t.predicate.as_str() == p_req_binding
            && term_as_str(&t.object).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    })
}

pub(crate) fn parse_desired_operations(
    desired_triples: &[Triple],
) -> BTreeMap<String, RawDesiredOperation> {
    let cls_req_ent = format!("{GR_NAMESPACE}RequireEntity");
    let cls_req_rel = format!("{GR_NAMESPACE}RequireRelation");
    let cls_forbid_rel = format!("{GR_NAMESPACE}ForbidRelation");
    let cls_intent = format!("{GR_NAMESPACE}IntentSpec");
    let cls_scope_fence = format!("{GR_NAMESPACE}ScopeFence");
    let cls_req_contract = format!("{GR_NAMESPACE}RequireContract");
    let cls_forbid_ent = format!("{GR_NAMESPACE}ForbidEntity");
    let cls_freeze_iface = format!("{GR_NAMESPACE}FreezeInterface");
    let cls_accept_crit = format!("{GR_NAMESPACE}AcceptanceCriterion");
    let cls_req_test = format!("{GR_NAMESPACE}RequireTest");

    let p_target_entity = format!("{GR_NAMESPACE}targetEntity");
    let p_subject_entity = format!("{GR_NAMESPACE}subjectEntity");
    let p_entity_kind = format!("{GR_NAMESPACE}entityKind");
    let p_repo_path = format!("{GR_NAMESPACE}repoPath");
    let p_qualified_name = format!("{GR_NAMESPACE}qualifiedName");
    let p_bound_concept = format!("{GR_NAMESPACE}boundConcept");
    let p_has_role = format!("{GR_NAMESPACE}hasRole");
    let p_realized_by = format!("{GR_NAMESPACE}realizedBy");
    let p_rel_source = format!("{GR_NAMESPACE}relationSource");
    let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
    let p_rel_kind = format!("{GR_NAMESPACE}relationKind");
    let p_source_entity = format!("{GR_NAMESPACE}sourceEntity");
    let p_rel_predicate = format!("{GR_NAMESPACE}relationPredicate");
    let p_intent_prompt = format!("{GR_NAMESPACE}intentPrompt");
    let p_allowed_prefix = format!("{GR_NAMESPACE}allowedPathPrefix");
    let p_frozen_prefix = format!("{GR_NAMESPACE}frozenPathPrefix");
    let p_req_contract_key = format!("{GR_NAMESPACE}requiredContractKey");
    let p_contract_polarity = format!("{GR_NAMESPACE}contractPolarity");
    let p_expected_fp = format!("{GR_NAMESPACE}expectedFingerprint");
    let p_req_test_target = format!("{GR_NAMESPACE}requiredTestTarget");
    let p_req_test_cmd = format!("{GR_NAMESPACE}requiredTestCommand");
    let p_linked_intent = format!("{GR_NAMESPACE}linkedIntent");
    let p_req_sem_binding = format!("{GR_NAMESPACE}requireSemanticBinding");

    let mut ops: BTreeMap<String, RawDesiredOperation> = BTreeMap::new();

    for t in desired_triples {
        let NamedOrBlankNode::NamedNode(ref subj) = t.subject else {
            continue;
        };
        let s = subj.as_str().to_string();
        let p = t.predicate.as_str();

        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref obj) = t.object {
                let kind = match obj.as_str() {
                    o if o == cls_req_ent => Some(PlanOperationKind::RequireEntity),
                    o if o == cls_req_rel => Some(PlanOperationKind::RequireRelation),
                    o if o == cls_forbid_rel => Some(PlanOperationKind::ForbidRelation),
                    o if o == cls_intent => Some(PlanOperationKind::IntentSpec),
                    o if o == cls_scope_fence => Some(PlanOperationKind::ScopeFence),
                    o if o == cls_req_contract => Some(PlanOperationKind::RequireContract),
                    o if o == cls_forbid_ent => Some(PlanOperationKind::ForbidEntity),
                    o if o == cls_freeze_iface => Some(PlanOperationKind::FreezeInterface),
                    o if o == cls_accept_crit => Some(PlanOperationKind::AcceptanceCriterion),
                    o if o == cls_req_test => Some(PlanOperationKind::RequireTest),
                    _ => None,
                };
                if let Some(k) = kind {
                    ops.entry(s).or_default().kind = Some(k);
                }
            }
        } else if p == p_target_entity {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().target_entity = Some(obj.as_str().to_string());
            }
        } else if p == p_subject_entity {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().subject_entity = Some(obj.as_str().to_string());
            }
        } else if p == p_entity_kind {
            if let Some(val) = term_as_str(&t.object) {
                ops.entry(s).or_default().entity_kind = Some(val.to_string());
            }
        } else if p == p_repo_path {
            if let Term::Literal(ref lit) = t.object {
                ops.entry(s).or_default().repo_path = Some(normalize_repo_path(lit.value()));
            }
        } else if p == p_qualified_name {
            if let Term::Literal(ref lit) = t.object {
                ops.entry(s).or_default().qualified_name = Some(lit.value().to_string());
            }
        } else if p == p_bound_concept {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().bound_concept = Some(obj.as_str().to_string());
            }
        } else if p == p_has_role {
            if let Some(val) = term_as_str(&t.object)
                && let Ok(role_node) = normalize_role_iri(val)
            {
                ops.entry(s)
                    .or_default()
                    .required_roles
                    .insert(role_node.as_str().to_string());
            }
        } else if p == p_realized_by {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().realized_by = Some(obj.as_str().to_string());
            }
        } else if p == p_rel_source || p == p_source_entity {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().relation_source = Some(obj.as_str().to_string());
            }
        } else if p == p_rel_target {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().relation_target = Some(obj.as_str().to_string());
            }
        } else if p == p_rel_kind || p == p_rel_predicate {
            if let Some(val) = term_as_str(&t.object) {
                let normalized = normalize_relation_kind(val)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|_| val.to_string());
                ops.entry(s).or_default().relation_kind = Some(normalized);
            }
        } else if p == p_intent_prompt {
            if let Term::Literal(ref lit) = t.object {
                ops.entry(s).or_default().intent_prompt = Some(lit.value().to_string());
            }
        } else if p == p_allowed_prefix {
            if let Some(val) = term_as_str(&t.object) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    ops.entry(s)
                        .or_default()
                        .allowed_prefixes
                        .insert(trimmed.to_string());
                }
            }
        } else if p == p_frozen_prefix {
            if let Some(val) = term_as_str(&t.object) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    ops.entry(s)
                        .or_default()
                        .frozen_prefixes
                        .insert(trimmed.to_string());
                }
            }
        } else if p == p_req_contract_key {
            if let Some(val) = term_as_str(&t.object) {
                ops.entry(s).or_default().required_contract_key = Some(val.trim().to_string());
            }
        } else if p == p_contract_polarity {
            if let Some(val) = term_as_str(&t.object) {
                let normalized = normalize_contract_polarity(val)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|_| val.trim().to_ascii_lowercase());
                ops.entry(s).or_default().contract_polarity = Some(normalized);
            }
        } else if p == p_expected_fp {
            if let Some(val) = term_as_str(&t.object) {
                ops.entry(s).or_default().expected_fingerprint = Some(val.trim().to_string());
            }
        } else if p == p_req_test_target {
            if let Some(val) = term_as_str(&t.object) {
                ops.entry(s).or_default().required_test_target = Some(val.trim().to_string());
            }
        } else if p == p_req_test_cmd {
            if let Some(val) = term_as_str(&t.object) {
                ops.entry(s).or_default().required_test_command = Some(val.trim().to_string());
            }
        } else if p == p_linked_intent {
            if let Term::NamedNode(ref obj) = t.object {
                ops.entry(s).or_default().linked_intent = Some(obj.as_str().to_string());
            }
        } else if p == p_req_sem_binding
            && let Some(val) = term_as_str(&t.object)
        {
            ops.entry(s).or_default().require_semantic_binding =
                Some(val.trim().eq_ignore_ascii_case("true"));
        }
    }

    ops.retain(|_, v| v.kind.is_some());
    ops
}

struct SemanticBindingsIndex {
    /// Subject CodeEntity IRI -> whether it has at least one `gr:SemanticBinding` with non-empty `rdfs:comment`.
    documented_entities: BTreeSet<String>,
}

impl SemanticBindingsIndex {
    fn build(semantic_triples: &[Triple]) -> Self {
        let cls_binding = format!("{GR_NAMESPACE}SemanticBinding");
        let p_subject = format!("{GR_NAMESPACE}subjectEntity");
        let p_comment = format!("{RDFS_NAMESPACE}comment");

        let mut is_binding = BTreeSet::new();
        let mut subject_by_binding: BTreeMap<String, String> = BTreeMap::new();
        let mut has_comment = BTreeSet::new();

        for t in semantic_triples {
            let NamedOrBlankNode::NamedNode(ref subj) = t.subject else {
                continue;
            };
            let s = subj.as_str();
            let p = t.predicate.as_str();
            if p == RDF_TYPE_IRI {
                if let Term::NamedNode(ref obj) = t.object
                    && obj.as_str() == cls_binding
                {
                    is_binding.insert(s.to_string());
                }
            } else if p == p_subject {
                if let Term::NamedNode(ref obj) = t.object {
                    subject_by_binding.insert(s.to_string(), obj.as_str().to_string());
                }
            } else if p == p_comment
                && let Term::Literal(ref lit) = t.object
                && !lit.value().trim().is_empty()
            {
                has_comment.insert(s.to_string());
            }
        }

        let mut documented_entities = BTreeSet::new();
        for b_iri in is_binding {
            if has_comment.contains(&b_iri)
                && let Some(ent) = subject_by_binding.get(&b_iri)
            {
                documented_entities.insert(ent.clone());
            }
        }

        Self {
            documented_entities,
        }
    }

    fn has_documented_binding(&self, entity_iri: &str) -> bool {
        self.documented_entities.contains(entity_iri)
    }
}

#[derive(Default)]
pub(crate) struct ActualEntityRecord {
    pub iri: String,
    pub types: BTreeSet<String>,
    pub roles: BTreeSet<String>,
    pub repo_path: Option<String>,
    pub qualified_name: Option<String>,
    pub visibility: Option<String>,
    pub interface_fingerprint: Option<String>,
    pub contract_keys: BTreeSet<String>,
    pub is_test_entity: bool,
}

impl ActualEntityRecord {
    fn is_public(&self) -> bool {
        match self.visibility.as_deref() {
            None => true,
            Some(v) => v.trim().eq_ignore_ascii_case("public"),
        }
    }

    fn is_only_module(&self) -> bool {
        let mod_cls = format!("{GR_NAMESPACE}Module");
        let code_cls = format!("{GR_NAMESPACE}CodeEntity");
        self.types.contains(&mod_cls) && self.types.iter().all(|t| t == &mod_cls || t == &code_cls)
    }

    fn matches_kind(&self, expected_raw: &str) -> bool {
        let Ok(expected) = normalize_entity_kind(expected_raw) else {
            return false;
        };
        let expected_cls = format!("{GR_NAMESPACE}{expected}");
        if self.types.contains(&expected_cls) {
            return true;
        }
        if expected == "Callable" && self.types.contains(&format!("{GR_NAMESPACE}Endpoint")) {
            return true;
        }
        if expected == "CodeEntity" {
            return self.types.iter().any(|t| {
                matches!(
                    t.strip_prefix(GR_NAMESPACE),
                    Some(
                        "CodeEntity"
                            | "Module"
                            | "TypeDefinition"
                            | "Callable"
                            | "Endpoint"
                            | "DataStore"
                    )
                )
            });
        }
        false
    }

    fn has_all_roles(&self, required_roles: &BTreeSet<String>) -> bool {
        required_roles.iter().all(|r| self.roles.contains(r))
    }

    fn matches_polarity(
        &self,
        polarity: &str,
        outbound_preds: &BTreeSet<&str>,
        inbound_preds: &BTreeSet<&str>,
    ) -> bool {
        let endpoint_cls = format!("{GR_NAMESPACE}Endpoint");
        let datastore_cls = format!("{GR_NAMESPACE}DataStore");
        let role_http = format!("{GR_NAMESPACE}HttpHandler");
        let role_pub = format!("{GR_NAMESPACE}EventPublisher");
        let role_sub = format!("{GR_NAMESPACE}EventConsumer");

        match polarity {
            "provider" => {
                self.types.contains(&endpoint_cls)
                    || self.types.contains(&datastore_cls)
                    || self.roles.contains(&role_http)
                    || inbound_preds.contains("callsEndpoint")
                    || inbound_preds.contains("readsFrom")
                    || inbound_preds.contains("writesTo")
                    || inbound_preds.contains("communicatesVia")
            }
            "consumer" => {
                self.roles.contains(&role_sub)
                    || outbound_preds.contains("callsEndpoint")
                    || outbound_preds.contains("readsFrom")
                    || outbound_preds.contains("subscribesTo")
                    || outbound_preds.contains("communicatesVia")
                    || (!self.types.contains(&endpoint_cls)
                        && !self.types.contains(&datastore_cls)
                        && !self.roles.contains(&role_http))
            }
            "producer" => {
                self.roles.contains(&role_pub)
                    || outbound_preds.contains("publishesTo")
                    || outbound_preds.contains("writesTo")
                    || (!self.types.contains(&endpoint_cls) && !self.types.contains(&datastore_cls))
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ActualRelationEdge {
    source_iri: String,
    kind: &'static str,
    target_iri: String,
}

pub(crate) struct ActualGraphIndex {
    pub entities: BTreeMap<String, ActualEntityRecord>,
    pub external_symbols: BTreeSet<String>,
    edges: BTreeSet<ActualRelationEdge>,
    verifies_by_target: BTreeMap<String, BTreeSet<String>>,
    outbound_preds: BTreeMap<String, BTreeSet<&'static str>>,
    inbound_preds: BTreeMap<String, BTreeSet<&'static str>>,
}

impl ActualGraphIndex {
    pub(crate) fn build(actual_triples: &[Triple], include_heuristic: bool) -> Self {
        let (normalized_triples, _) =
            filter_and_normalize_actual_relations(actual_triples, include_heuristic);

        let cls_ext_sym = format!("{GR_NAMESPACE}ExternalSymbol");
        let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");
        let p_repo_path = format!("{GR_NAMESPACE}repoPath");
        let p_qualified_name = format!("{GR_NAMESPACE}qualifiedName");
        let p_visibility = format!("{GR_NAMESPACE}visibility");
        let p_interface_fp = format!("{GR_NAMESPACE}interfaceFingerprint");
        let p_contract_key = format!("{GR_NAMESPACE}contractKey");
        let p_is_test_entity = format!("{GR_NAMESPACE}isTestEntity");
        let p_has_role = format!("{GR_NAMESPACE}hasRole");
        let p_calls = format!("{GR_NAMESPACE}calls");
        let p_depends_on = format!("{GR_NAMESPACE}dependsOn");
        let p_communicates_via = format!("{GR_NAMESPACE}communicatesVia");
        let p_implements = format!("{GR_NAMESPACE}implements");
        let p_extends = format!("{GR_NAMESPACE}extends");
        let p_reads_from = format!("{GR_NAMESPACE}readsFrom");
        let p_writes_to = format!("{GR_NAMESPACE}writesTo");
        let p_calls_endpoint = format!("{GR_NAMESPACE}callsEndpoint");
        let p_publishes_to = format!("{GR_NAMESPACE}publishesTo");
        let p_subscribes_to = format!("{GR_NAMESPACE}subscribesTo");
        let p_verifies = format!("{GR_NAMESPACE}verifies");
        let p_rel_source = format!("{GR_NAMESPACE}relationSource");
        let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
        let p_rel_kind = format!("{GR_NAMESPACE}relationKind");

        let mut entities: BTreeMap<String, ActualEntityRecord> = BTreeMap::new();
        let mut external_symbols: BTreeSet<String> = BTreeSet::new();
        let mut reified_iris: BTreeSet<String> = BTreeSet::new();
        let mut edges: BTreeSet<ActualRelationEdge> = BTreeSet::new();
        let mut verifies_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut outbound_preds: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
        let mut inbound_preds: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();

        for t in &normalized_triples {
            if t.predicate.as_str() == RDF_TYPE_IRI
                && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) =
                    (&t.subject, &t.object)
            {
                if o.as_str() == cls_struct_rel {
                    reified_iris.insert(s.as_str().to_string());
                } else if o.as_str() == cls_ext_sym {
                    external_symbols.insert(s.as_str().to_string());
                }
            }
        }

        #[derive(Default)]
        struct ReifiedTmp {
            src: Option<String>,
            dst: Option<String>,
            kind: Option<String>,
        }
        let mut reified_map: BTreeMap<String, ReifiedTmp> = BTreeMap::new();

        fn ensure_ent<'a>(
            map: &'a mut BTreeMap<String, ActualEntityRecord>,
            iri: &str,
        ) -> &'a mut ActualEntityRecord {
            map.entry(iri.to_string())
                .or_insert_with(|| ActualEntityRecord {
                    iri: iri.to_string(),
                    ..ActualEntityRecord::default()
                })
        }

        for t in &normalized_triples {
            let NamedOrBlankNode::NamedNode(ref subj) = t.subject else {
                continue;
            };
            let s = subj.as_str();
            let p = t.predicate.as_str();

            if reified_iris.contains(s) {
                let entry = reified_map.entry(s.to_string()).or_default();
                if p == p_rel_source {
                    if let Term::NamedNode(ref o) = t.object {
                        entry.src = Some(o.as_str().to_string());
                    }
                } else if p == p_rel_target {
                    if let Term::NamedNode(ref o) = t.object {
                        entry.dst = Some(o.as_str().to_string());
                    }
                } else if p == p_rel_kind
                    && let Some(val) = term_as_str(&t.object)
                {
                    entry.kind = Some(val.to_string());
                }
                continue;
            }

            if s.starts_with("urn:grafr:ext:") {
                external_symbols.insert(s.to_string());
            }
            if let Term::NamedNode(ref o) = t.object
                && o.as_str().starts_with("urn:grafr:ext:")
            {
                external_symbols.insert(o.as_str().to_string());
            }

            if p == RDF_TYPE_IRI {
                if let Term::NamedNode(ref o) = t.object
                    && matches!(
                        o.as_str().strip_prefix(GR_NAMESPACE),
                        Some(
                            "CodeEntity"
                                | "Module"
                                | "TypeDefinition"
                                | "Callable"
                                | "Endpoint"
                                | "DataStore"
                        )
                    )
                {
                    ensure_ent(&mut entities, s)
                        .types
                        .insert(o.as_str().to_string());
                }
            } else if p == p_repo_path {
                if let Term::Literal(ref lit) = t.object {
                    ensure_ent(&mut entities, s).repo_path = Some(normalize_repo_path(lit.value()));
                }
            } else if p == p_qualified_name {
                if let Term::Literal(ref lit) = t.object
                    && !s.starts_with("urn:grafr:ext:")
                {
                    ensure_ent(&mut entities, s).qualified_name = Some(lit.value().to_string());
                }
            } else if p == p_visibility {
                if let Term::Literal(ref lit) = t.object {
                    ensure_ent(&mut entities, s).visibility = Some(lit.value().to_string());
                }
            } else if p == p_interface_fp {
                if let Term::Literal(ref lit) = t.object {
                    ensure_ent(&mut entities, s).interface_fingerprint =
                        Some(lit.value().to_string());
                }
            } else if p == p_contract_key {
                if let Term::Literal(ref lit) = t.object {
                    ensure_ent(&mut entities, s)
                        .contract_keys
                        .insert(lit.value().to_string());
                }
            } else if p == p_is_test_entity {
                if let Some(val) = term_as_str(&t.object)
                    && val.trim().eq_ignore_ascii_case("true")
                {
                    ensure_ent(&mut entities, s).is_test_entity = true;
                }
            } else if p == p_has_role {
                if let Term::NamedNode(ref o) = t.object {
                    ensure_ent(&mut entities, s)
                        .roles
                        .insert(o.as_str().to_string());
                }
            } else if let Term::NamedNode(ref o) = t.object {
                let target_str = o.as_str();
                let direct_kind = if p == p_calls {
                    Some("calls")
                } else if p == p_depends_on {
                    Some("dependsOn")
                } else if p == p_communicates_via {
                    Some("communicatesVia")
                } else if p == p_implements {
                    Some("implements")
                } else if p == p_extends {
                    Some("extends")
                } else if p == p_reads_from {
                    Some("readsFrom")
                } else if p == p_writes_to {
                    Some("writesTo")
                } else if p == p_calls_endpoint {
                    Some("callsEndpoint")
                } else if p == p_publishes_to {
                    Some("publishesTo")
                } else if p == p_subscribes_to {
                    Some("subscribesTo")
                } else if p == p_verifies {
                    Some("verifies")
                } else {
                    None
                };
                if let Some(kind) = direct_kind {
                    edges.insert(ActualRelationEdge {
                        source_iri: s.to_string(),
                        kind,
                        target_iri: target_str.to_string(),
                    });
                    outbound_preds
                        .entry(s.to_string())
                        .or_default()
                        .insert(kind);
                    inbound_preds
                        .entry(target_str.to_string())
                        .or_default()
                        .insert(kind);
                    if kind == "calls" {
                        edges.insert(ActualRelationEdge {
                            source_iri: s.to_string(),
                            kind: "dependsOn",
                            target_iri: target_str.to_string(),
                        });
                    }
                    if kind == "verifies" {
                        verifies_by_target
                            .entry(target_str.to_string())
                            .or_default()
                            .insert(s.to_string());
                    }
                }
            }
        }

        for r in reified_map.into_values() {
            let (Some(src), Some(dst)) = (r.src, r.dst) else {
                continue;
            };
            if let Some(ref raw_k) = r.kind
                && let Ok(norm_k) = normalize_relation_kind(raw_k)
            {
                edges.insert(ActualRelationEdge {
                    source_iri: src.clone(),
                    kind: norm_k,
                    target_iri: dst.clone(),
                });
                outbound_preds
                    .entry(src.clone())
                    .or_default()
                    .insert(norm_k);
                inbound_preds.entry(dst.clone()).or_default().insert(norm_k);
                if norm_k == "calls" {
                    edges.insert(ActualRelationEdge {
                        source_iri: src.clone(),
                        kind: "dependsOn",
                        target_iri: dst.clone(),
                    });
                }
                if norm_k == "verifies" {
                    verifies_by_target.entry(dst).or_default().insert(src);
                }
            }
        }

        entities.retain(|_, rec| !rec.types.is_empty());

        Self {
            entities,
            external_symbols,
            edges,
            verifies_by_target,
            outbound_preds,
            inbound_preds,
        }
    }

    fn collect_verifying_tests_for_target(&self, target_pattern: &str) -> Vec<String> {
        let mut tests = BTreeSet::new();
        for (verified_target, callers) in &self.verifies_by_target {
            if endpoint_matches(verified_target, target_pattern) {
                tests.extend(callers.iter().cloned());
            }
        }
        // Also match when `target_pattern` directly names a test entity present in `graph:actual`.
        for (ent_iri, rec) in &self.entities {
            if rec.is_test_entity && endpoint_matches(ent_iri, target_pattern) {
                tests.insert(ent_iri.clone());
            }
        }
        tests.into_iter().collect()
    }
}

fn evaluate_require_entity(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    semantic_index: &SemanticBindingsIndex,
    enforce_binding: bool,
) -> EvaluatedPlanOperation {
    let required_roles_vec: Vec<String> = raw.required_roles.iter().cloned().collect();

    if let Some(ref realized_iri) = raw.realized_by {
        let Some(ent) = actual.entities.get(realized_iri) else {
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                false,
                None,
                None,
                enforce_binding.then_some(true),
                format!(
                    "gr:realizedBy target '{realized_iri}' is not present in urn:grafr:graph:actual"
                ),
            );
        };
        if let Some(ref expected_kind) = raw.entity_kind
            && !ent.matches_kind(expected_kind)
        {
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                false,
                None,
                None,
                enforce_binding.then_some(true),
                format!(
                    "realized CodeEntity '{realized_iri}' does not match required gr:entityKind '{expected_kind}'"
                ),
            );
        }
        if !ent.has_all_roles(&raw.required_roles) {
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                false,
                None,
                None,
                enforce_binding.then_some(true),
                format!(
                    "realized CodeEntity '{realized_iri}' is missing required ArchitecturalRole(s)"
                ),
            );
        }
        if enforce_binding && !semantic_index.has_documented_binding(realized_iri) {
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                false,
                Some(realized_iri.clone()),
                Some("realized_by".to_string()),
                Some(true),
                format!(
                    "Realized entity <{realized_iri}> lacks a gr:SemanticBinding with a non-empty rdfs:comment rationale"
                ),
            );
        }
        return build_require_entity_eval(
            op_iri,
            raw,
            required_roles_vec,
            true,
            Some(realized_iri.clone()),
            Some("realized_by".to_string()),
            enforce_binding.then_some(true),
            format!("Satisfied via gr:realizedBy <{realized_iri}>"),
        );
    }

    let derived_candidate = match (
        &raw.repo_path,
        &raw.qualified_name,
        raw.entity_kind.as_deref(),
    ) {
        (Some(rp), Some(qn), _) => Some(code_entity_iri(rp, qn).as_str().to_string()),
        (Some(rp), None, Some(k)) if k.eq_ignore_ascii_case("Module") => {
            Some(module_iri(rp).as_str().to_string())
        }
        _ => None,
    };

    for candidate in [
        raw.target_entity.as_deref(),
        op_iri.starts_with("urn:grafr:entity:").then_some(op_iri),
        derived_candidate.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(ent) = actual.entities.get(candidate) {
            let kind_ok = raw
                .entity_kind
                .as_deref()
                .is_none_or(|k| ent.matches_kind(k));
            let roles_ok = ent.has_all_roles(&raw.required_roles);
            if kind_ok && roles_ok {
                if enforce_binding && !semantic_index.has_documented_binding(&ent.iri) {
                    return build_require_entity_eval(
                        op_iri,
                        raw,
                        required_roles_vec,
                        false,
                        Some(ent.iri.clone()),
                        Some("direct_iri".to_string()),
                        Some(true),
                        format!(
                            "Entity <{}> lacks a gr:SemanticBinding with a non-empty rdfs:comment rationale",
                            ent.iri
                        ),
                    );
                }
                return build_require_entity_eval(
                    op_iri,
                    raw,
                    required_roles_vec,
                    true,
                    Some(ent.iri.clone()),
                    Some("direct_iri".to_string()),
                    enforce_binding.then_some(true),
                    format!("Satisfied by concrete CodeEntity <{}>", ent.iri),
                );
            }
        }
    }

    let can_match_by_attrs = (raw.repo_path.is_some() && raw.qualified_name.is_some())
        || (raw.repo_path.is_some()
            && raw
                .entity_kind
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case("Module")))
        || (raw.repo_path.is_none() && raw.qualified_name.is_some());

    if can_match_by_attrs {
        let matches: Vec<&ActualEntityRecord> = actual
            .entities
            .values()
            .filter(|ent| {
                let path_ok = raw
                    .repo_path
                    .as_deref()
                    .is_none_or(|rp| ent.repo_path.as_deref() == Some(rp));
                let qname_ok = raw
                    .qualified_name
                    .as_deref()
                    .is_none_or(|qn| ent.qualified_name.as_deref() == Some(qn));
                let kind_ok = raw
                    .entity_kind
                    .as_deref()
                    .is_none_or(|k| ent.matches_kind(k));
                let roles_ok = ent.has_all_roles(&raw.required_roles);
                path_ok && qname_ok && kind_ok && roles_ok
            })
            .collect();

        if matches.len() == 1 {
            let matched = matches[0];
            if enforce_binding && !semantic_index.has_documented_binding(&matched.iri) {
                return build_require_entity_eval(
                    op_iri,
                    raw,
                    required_roles_vec,
                    false,
                    Some(matched.iri.clone()),
                    Some("attributes".to_string()),
                    Some(true),
                    format!(
                        "Entity <{}> lacks a gr:SemanticBinding with a non-empty rdfs:comment rationale",
                        matched.iri
                    ),
                );
            }
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                true,
                Some(matched.iri.clone()),
                Some("attributes".to_string()),
                enforce_binding.then_some(true),
                format!("Satisfied by matching CodeEntity <{}>", matched.iri),
            );
        }
    }

    let desc = describe_require_entity_expectation(op_iri, raw);
    build_require_entity_eval(
        op_iri,
        raw,
        required_roles_vec,
        false,
        None,
        None,
        enforce_binding.then_some(true),
        format!(
            "Required CodeEntity {desc} not found in urn:grafr:graph:actual (create it directly or bind a concrete entity via `bind_change_operation`)"
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_require_entity_eval(
    op_iri: &str,
    raw: &RawDesiredOperation,
    required_roles: Vec<String>,
    satisfied: bool,
    resolved_entity_iri: Option<String>,
    matched_via: Option<String>,
    require_semantic_binding: Option<bool>,
    message: String,
) -> EvaluatedPlanOperation {
    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::RequireEntity,
        satisfied,
        message,
    );
    op.target_entity = raw.target_entity.clone();
    op.entity_kind = raw.entity_kind.clone();
    op.repo_path = raw.repo_path.clone();
    op.qualified_name = raw.qualified_name.clone();
    op.bound_concept = raw.bound_concept.clone();
    op.required_roles = required_roles;
    op.realized_by = raw.realized_by.clone();
    op.resolved_entity_iri = resolved_entity_iri;
    op.matched_via = matched_via;
    op.intent_prompt = raw.intent_prompt.clone();
    op.require_semantic_binding = require_semantic_binding;
    op
}

fn describe_require_entity_expectation(op_iri: &str, raw: &RawDesiredOperation) -> String {
    let mut parts = Vec::new();
    if let Some(ref k) = raw.entity_kind {
        parts.push(format!("kind={k}"));
    }
    if let Some(ref t) = raw.target_entity {
        parts.push(format!("target=<{t}>"));
    }
    if let Some(ref rp) = raw.repo_path {
        parts.push(format!("repoPath=\"{rp}\""));
    }
    if let Some(ref qn) = raw.qualified_name {
        parts.push(format!("qualifiedName=\"{qn}\""));
    }
    if parts.is_empty() {
        format!("<{op_iri}>")
    } else {
        format!("({})", parts.join(", "))
    }
}

enum EndpointResolution {
    Resolved(String),
    UnsatisfiedRequireEntity(String),
}

fn resolve_plan_endpoint(
    raw_iri: &str,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EndpointResolution {
    if let Some(res) = require_entity_resolution.get(raw_iri) {
        return match res {
            Some(concrete) => EndpointResolution::Resolved(concrete.clone()),
            None => EndpointResolution::UnsatisfiedRequireEntity(raw_iri.to_string()),
        };
    }
    if let Some(concrete) = placeholder_alias_map.get(raw_iri) {
        return EndpointResolution::Resolved(concrete.clone());
    }
    EndpointResolution::Resolved(raw_iri.to_string())
}

fn evaluate_require_relation(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let (Some(raw_src), Some(raw_dst)) = (&raw.relation_source, &raw.relation_target) else {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::RequireRelation,
            false,
            "RequireRelation is missing gr:relationSource or gr:relationTarget".to_string(),
        );
        op.bound_concept = raw.bound_concept.clone();
        op.relation_source = raw.relation_source.clone();
        op.relation_target = raw.relation_target.clone();
        op.relation_kind = raw.relation_kind.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    };

    let src_res = resolve_plan_endpoint(raw_src, require_entity_resolution, placeholder_alias_map);
    let dst_res = resolve_plan_endpoint(raw_dst, require_entity_resolution, placeholder_alias_map);

    let resolved_src_opt = match &src_res {
        EndpointResolution::Resolved(s) => Some(s.clone()),
        EndpointResolution::UnsatisfiedRequireEntity(_) => None,
    };
    let resolved_dst_opt = match &dst_res {
        EndpointResolution::Resolved(d) => Some(d.clone()),
        EndpointResolution::UnsatisfiedRequireEntity(_) => None,
    };

    if let EndpointResolution::UnsatisfiedRequireEntity(missing_op) = src_res {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::RequireRelation,
            false,
            format!("gr:relationSource references unsatisfied RequireEntity <{missing_op}>"),
        );
        op.bound_concept = raw.bound_concept.clone();
        op.relation_source = Some(raw_src.clone());
        op.relation_target = Some(raw_dst.clone());
        op.resolved_target_iri = resolved_dst_opt;
        op.relation_kind = raw.relation_kind.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    }

    if let EndpointResolution::UnsatisfiedRequireEntity(missing_op) = dst_res {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::RequireRelation,
            false,
            format!("gr:relationTarget references unsatisfied RequireEntity <{missing_op}>"),
        );
        op.bound_concept = raw.bound_concept.clone();
        op.relation_source = Some(raw_src.clone());
        op.resolved_source_iri = resolved_src_opt;
        op.relation_target = Some(raw_dst.clone());
        op.relation_kind = raw.relation_kind.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    }

    let src = resolved_src_opt.expect("resolved src");
    let dst = resolved_dst_opt.expect("resolved dst");
    let expected_kind = raw.relation_kind.as_deref();

    let matched = actual.edges.iter().find(|edge| {
        endpoint_matches(&edge.source_iri, &src)
            && endpoint_matches(&edge.target_iri, &dst)
            && relation_kind_matches(edge.kind, expected_kind)
    });

    let kind_label = expected_kind.unwrap_or("any");
    let (satisfied, message) = match matched {
        Some(edge) => (
            true,
            format!(
                "Satisfied by Resolved '{}' relation <{}> -> <{}>",
                edge.kind, edge.source_iri, edge.target_iri
            ),
        ),
        None => (
            false,
            format!(
                "Required Resolved relation ({kind_label}) from <{src}> to <{dst}> not found in urn:grafr:graph:actual"
            ),
        ),
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::RequireRelation,
        satisfied,
        message,
    );
    op.bound_concept = raw.bound_concept.clone();
    op.relation_source = Some(raw_src.clone());
    op.resolved_source_iri = Some(src);
    op.relation_target = Some(raw_dst.clone());
    op.resolved_target_iri = Some(dst);
    op.relation_kind = raw.relation_kind.clone();
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn evaluate_forbid_relation(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let (Some(raw_src), Some(raw_dst)) = (&raw.relation_source, &raw.relation_target) else {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::ForbidRelation,
            false,
            "ForbidRelation is missing gr:relationSource or gr:relationTarget".to_string(),
        );
        op.bound_concept = raw.bound_concept.clone();
        op.relation_source = raw.relation_source.clone();
        op.relation_target = raw.relation_target.clone();
        op.relation_kind = raw.relation_kind.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    };

    let src = match resolve_plan_endpoint(raw_src, require_entity_resolution, placeholder_alias_map)
    {
        EndpointResolution::Resolved(s) => s,
        EndpointResolution::UnsatisfiedRequireEntity(s) => s,
    };
    let dst = match resolve_plan_endpoint(raw_dst, require_entity_resolution, placeholder_alias_map)
    {
        EndpointResolution::Resolved(d) => d,
        EndpointResolution::UnsatisfiedRequireEntity(d) => d,
    };

    let expected_kind = raw.relation_kind.as_deref();
    let mut violations = Vec::new();
    for edge in &actual.edges {
        if endpoint_matches(&edge.source_iri, &src)
            && endpoint_matches(&edge.target_iri, &dst)
            && relation_kind_matches(edge.kind, expected_kind)
        {
            violations.push(ViolatingRelation {
                source_iri: edge.source_iri.clone(),
                relation_kind: edge.kind.to_string(),
                target_iri: edge.target_iri.clone(),
            });
        }
    }

    let satisfied = violations.is_empty();
    let kind_label = expected_kind.unwrap_or("any");
    let message = if satisfied {
        format!("Satisfied: zero Resolved ({kind_label}) relations from <{src}> to <{dst}>")
    } else {
        format!(
            "Violated ForbidRelation: found {} Resolved ({kind_label}) relation(s) from <{src}> to <{dst}> (first: <{}> --{}--> <{}>)",
            violations.len(),
            violations[0].source_iri,
            violations[0].relation_kind,
            violations[0].target_iri,
        )
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::ForbidRelation,
        satisfied,
        message,
    );
    op.bound_concept = raw.bound_concept.clone();
    op.relation_source = Some(raw_src.clone());
    op.resolved_source_iri = Some(src);
    op.relation_target = Some(raw_dst.clone());
    op.resolved_target_iri = Some(dst);
    op.relation_kind = raw.relation_kind.clone();
    op.intent_prompt = raw.intent_prompt.clone();
    op.violating_relations = violations;
    op
}

fn evaluate_scope_fence_op(
    op_iri: &str,
    raw: &RawDesiredOperation,
    ctx: &PlanEvalContext,
) -> EvaluatedPlanOperation {
    let allowed: Vec<String> = raw.allowed_prefixes.iter().cloned().collect();
    let frozen: Vec<String> = raw.frozen_prefixes.iter().cloned().collect();

    if allowed.is_empty() && frozen.is_empty() {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::ScopeFence,
            false,
            "ScopeFence declares neither gr:allowedPathPrefix nor gr:frozenPathPrefix".to_string(),
        );
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    }

    let (satisfied, message) = if ctx.allow_governance_edits {
        (
            true,
            format!(
                "ScopeFence active (allow={:?}, freeze={:?}); waived by --allow-governance-edits",
                allowed, frozen
            ),
        )
    } else if let Some(ref changed_paths) = ctx.changed_repo_paths {
        let policy = ScopeFencePolicy {
            allowed_prefixes: allowed.clone(),
            frozen_prefixes: frozen.clone(),
        };
        let mut bad = Vec::new();
        for p in changed_paths {
            match evaluate_scope_fence_path(&policy, p) {
                ScopeFenceDecision::Allowed => {}
                ScopeFenceDecision::TouchesFrozenPath => {
                    bad.push(format!("{p} (frozen)"));
                }
                ScopeFenceDecision::OutsideAllowedScope => {
                    bad.push(format!("{p} (outside allowed scope)"));
                }
            }
        }
        if bad.is_empty() {
            (
                true,
                format!(
                    "Satisfied: all {} changed file(s) fall within ScopeFence boundaries",
                    changed_paths.len()
                ),
            )
        } else {
            (false, format!("ScopeFence violated by: {}", bad.join(", ")))
        }
    } else {
        (
            true,
            format!(
                "ScopeFence declared (allow={:?}, freeze={:?}); enforced against Git diffs in Stage 1 Governance",
                allowed, frozen
            ),
        )
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::ScopeFence,
        satisfied,
        message,
    );
    op.allowed_prefixes = allowed;
    op.frozen_prefixes = frozen;
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn contract_keys_match(actual_key: &str, required_key: &str) -> bool {
    if actual_key.eq_ignore_ascii_case(required_key) {
        return true;
    }
    if let (Some((am, ap)), Some((rm, rp))) =
        (split_http_key(actual_key), split_http_key(required_key))
    {
        if ap != rp {
            return false;
        }
        match (am, rm) {
            (Some(a), Some(r)) => a.eq_ignore_ascii_case(r),
            (None, _) | (_, None) => true,
        }
    } else {
        false
    }
}

fn split_http_key(key: &str) -> Option<(Option<&str>, &str)> {
    let rest = key.strip_prefix("http:")?;
    if rest.starts_with('/') {
        return Some((None, rest));
    }
    let (method, path) = rest.split_once(':')?;
    Some((Some(method), path))
}

fn evaluate_require_contract(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let Some(ref required_key) = raw.required_contract_key else {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::RequireContract,
            false,
            "RequireContract is missing gr:requiredContractKey".to_string(),
        );
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    };

    let polarity = raw.contract_polarity.as_deref();
    let entity_matches_contract = |ent: &ActualEntityRecord| -> bool {
        let has_key = ent
            .contract_keys
            .iter()
            .any(|k| contract_keys_match(k, required_key));
        if !has_key {
            return false;
        }
        if let Some(pol) = polarity {
            let out = actual
                .outbound_preds
                .get(&ent.iri)
                .cloned()
                .unwrap_or_default();
            let inb = actual
                .inbound_preds
                .get(&ent.iri)
                .cloned()
                .unwrap_or_default();
            ent.matches_polarity(pol, &out, &inb)
        } else {
            true
        }
    };

    if let Some(ref raw_target) = raw.target_entity {
        match resolve_plan_endpoint(raw_target, require_entity_resolution, placeholder_alias_map) {
            EndpointResolution::UnsatisfiedRequireEntity(missing_op) => {
                let mut op = EvaluatedPlanOperation::base(
                    op_iri.to_string(),
                    PlanOperationKind::RequireContract,
                    false,
                    format!(
                        "RequireContract target references unsatisfied RequireEntity <{missing_op}>"
                    ),
                );
                op.target_entity = Some(raw_target.clone());
                op.required_contract_key = Some(required_key.clone());
                op.contract_polarity = raw.contract_polarity.clone();
                op.intent_prompt = raw.intent_prompt.clone();
                return op;
            }
            EndpointResolution::Resolved(concrete) => {
                let matched_ent = actual.entities.values().find(|ent| {
                    endpoint_matches(&ent.iri, &concrete) && entity_matches_contract(ent)
                });
                let (satisfied, resolved_iri, message) = match matched_ent {
                    Some(ent) => (
                        true,
                        Some(ent.iri.clone()),
                        format!(
                            "Satisfied: <{}> exposes contract '{}'",
                            ent.iri, required_key
                        ),
                    ),
                    None => (
                        false,
                        None,
                        format!(
                            "Required contract '{}' (polarity={}) not found on <{}> in urn:grafr:graph:actual",
                            required_key,
                            polarity.unwrap_or("any"),
                            concrete
                        ),
                    ),
                };
                let mut op = EvaluatedPlanOperation::base(
                    op_iri.to_string(),
                    PlanOperationKind::RequireContract,
                    satisfied,
                    message,
                );
                op.target_entity = Some(raw_target.clone());
                op.resolved_entity_iri = resolved_iri;
                op.required_contract_key = Some(required_key.clone());
                op.contract_polarity = raw.contract_polarity.clone();
                op.intent_prompt = raw.intent_prompt.clone();
                return op;
            }
        }
    }

    let matched_ent = actual
        .entities
        .values()
        .find(|ent| entity_matches_contract(ent));
    let (satisfied, resolved_iri, message) = match matched_ent {
        Some(ent) => (
            true,
            Some(ent.iri.clone()),
            format!(
                "Satisfied: <{}> exposes contract '{}'",
                ent.iri, required_key
            ),
        ),
        None => (
            false,
            None,
            format!(
                "Required contract '{}' (polarity={}) not found on any entity in urn:grafr:graph:actual",
                required_key,
                polarity.unwrap_or("any")
            ),
        ),
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::RequireContract,
        satisfied,
        message,
    );
    op.resolved_entity_iri = resolved_iri;
    op.required_contract_key = Some(required_key.clone());
    op.contract_polarity = raw.contract_polarity.clone();
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn evaluate_forbid_entity(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let Some(ref raw_target) = raw.target_entity else {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::ForbidEntity,
            false,
            "ForbidEntity is missing gr:targetEntity".to_string(),
        );
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    };

    let resolved =
        match resolve_plan_endpoint(raw_target, require_entity_resolution, placeholder_alias_map) {
            EndpointResolution::Resolved(s) => s,
            EndpointResolution::UnsatisfiedRequireEntity(s) => s,
        };

    let remaining: Vec<String> = actual
        .entities
        .keys()
        .filter(|iri| endpoint_matches(iri, &resolved))
        .cloned()
        .collect();

    let (satisfied, message) = if remaining.is_empty() {
        (
            true,
            format!(
                "Satisfied: forbidden entity <{resolved}> is absent from urn:grafr:graph:actual"
            ),
        )
    } else {
        (
            false,
            format!(
                "Violated ForbidEntity: {} matching entity(ies) still exist in urn:grafr:graph:actual (first: <{}>)",
                remaining.len(),
                remaining[0]
            ),
        )
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::ForbidEntity,
        satisfied,
        message,
    );
    op.target_entity = Some(raw_target.clone());
    op.resolved_entity_iri = remaining.into_iter().next();
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn evaluate_freeze_interface(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let (Some(raw_target), Some(expected_fp)) = (&raw.target_entity, &raw.expected_fingerprint)
    else {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            PlanOperationKind::FreezeInterface,
            false,
            "FreezeInterface requires both gr:targetEntity and gr:expectedFingerprint".to_string(),
        );
        op.target_entity = raw.target_entity.clone();
        op.expected_fingerprint = raw.expected_fingerprint.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    };

    let resolved =
        match resolve_plan_endpoint(raw_target, require_entity_resolution, placeholder_alias_map) {
            EndpointResolution::Resolved(s) => s,
            EndpointResolution::UnsatisfiedRequireEntity(missing) => {
                let mut op = EvaluatedPlanOperation::base(
                    op_iri.to_string(),
                    PlanOperationKind::FreezeInterface,
                    false,
                    format!(
                        "FreezeInterface target references unsatisfied RequireEntity <{missing}>"
                    ),
                );
                op.target_entity = Some(raw_target.clone());
                op.expected_fingerprint = Some(expected_fp.clone());
                op.intent_prompt = raw.intent_prompt.clone();
                return op;
            }
        };

    let observed_fp = actual
        .entities
        .get(&resolved)
        .and_then(|e| e.interface_fingerprint.clone());

    let (satisfied, message) = match &observed_fp {
        None => (
            false,
            format!(
                "Frozen entity <{resolved}> is missing or has no gr:interfaceFingerprint in urn:grafr:graph:actual"
            ),
        ),
        Some(obs) if obs == expected_fp => (
            true,
            format!(
                "Satisfied: interface fingerprint of <{resolved}> matches frozen {expected_fp}"
            ),
        ),
        Some(obs) => (
            false,
            format!(
                "Violated FreezeInterface: <{resolved}> interfaceFingerprint changed from {expected_fp} to {obs}"
            ),
        ),
    };

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::FreezeInterface,
        satisfied,
        message,
    );
    op.target_entity = Some(raw_target.clone());
    op.resolved_entity_iri = Some(resolved);
    op.expected_fingerprint = Some(expected_fp.clone());
    op.observed_fingerprint = observed_fp;
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn evaluate_test_criterion_op(
    op_iri: &str,
    kind: PlanOperationKind,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
    ctx: &PlanEvalContext,
) -> EvaluatedPlanOperation {
    let raw_target = raw
        .required_test_target
        .as_deref()
        .or(raw.target_entity.as_deref());
    let command = raw
        .required_test_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if raw_target.is_none() && command.is_none() {
        let mut op = EvaluatedPlanOperation::base(
            op_iri.to_string(),
            kind,
            false,
            format!(
                "{} must specify gr:requiredTestTarget and/or gr:requiredTestCommand",
                kind.as_ontology_local()
            ),
        );
        op.linked_intent = raw.linked_intent.clone();
        op.intent_prompt = raw.intent_prompt.clone();
        return op;
    }

    let mut resolved_target_opt = None;
    let mut verifying_tests = Vec::new();
    let mut target_ok = true;
    let mut target_msg = None;

    if let Some(t) = raw_target {
        let normalized_t = normalize_entity_or_endpoint_ref(t)
            .map(|n| n.as_str().to_string())
            .unwrap_or_else(|_| t.to_string());
        match resolve_plan_endpoint(
            &normalized_t,
            require_entity_resolution,
            placeholder_alias_map,
        ) {
            EndpointResolution::UnsatisfiedRequireEntity(missing) => {
                target_ok = false;
                target_msg = Some(format!(
                    "waiting for target RequireEntity <{missing}> to be realized"
                ));
            }
            EndpointResolution::Resolved(concrete) => {
                resolved_target_opt = Some(concrete.clone());
                verifying_tests = actual.collect_verifying_tests_for_target(&concrete);
                if verifying_tests.is_empty() {
                    target_ok = false;
                    target_msg = Some(format!(
                        "no test entity in urn:grafr:graph:actual verifies <{concrete}> via gr:verifies"
                    ));
                }
            }
        }
    }

    let mut cmd_ok = true;
    let mut cmd_msg = None;
    if let Some(ref cmd_str) = command {
        match ctx.command_results.get(cmd_str) {
            Some(Ok(true)) => {
                cmd_msg = Some(format!("trusted command `{cmd_str}` passed"));
            }
            Some(Ok(false)) => {
                cmd_ok = false;
                cmd_msg = Some(format!("trusted command `{cmd_str}` failed"));
            }
            Some(Err(reason)) => {
                cmd_ok = false;
                cmd_msg = Some(format!(
                    "required test command `{cmd_str}` blocked: {reason}"
                ));
            }
            None if ctx.check_test_commands => {
                cmd_ok = false;
                cmd_msg = Some(format!(
                    "required test command `{cmd_str}` was not executed in Stage 3 Behavioral Gate"
                ));
            }
            None => {
                cmd_msg = Some(format!(
                    "required test command `{cmd_str}` pending Stage 3 verification"
                ));
            }
        }
    }

    let satisfied = target_ok && cmd_ok;
    let message = if satisfied {
        match (verifying_tests.len(), &cmd_msg) {
            (n, Some(cm)) if n > 0 => {
                format!("Satisfied: {n} verifying test(s) linked via gr:verifies and {cm}")
            }
            (n, None) if n > 0 => format!(
                "Satisfied: {n} verifying test entity(ies) linked via gr:verifies (first: <{}>)",
                verifying_tests[0]
            ),
            (_, Some(cm)) => format!("Satisfied: {cm}"),
            _ => "Satisfied".to_string(),
        }
    } else {
        [target_msg, cmd_msg]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("; ")
    };

    let mut op = EvaluatedPlanOperation::base(op_iri.to_string(), kind, satisfied, message);
    op.required_test_target = raw_target.map(ToOwned::to_owned);
    op.resolved_entity_iri = resolved_target_opt;
    op.required_test_command = command;
    op.linked_intent = raw.linked_intent.clone();
    op.verifying_test_iris = verifying_tests;
    op.intent_prompt = raw.intent_prompt.clone();
    op
}

fn evaluate_intent_spec(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
    pass2_ops: &[EvaluatedPlanOperation],
    ctx: &PlanEvalContext,
) -> EvaluatedPlanOperation {
    let target_ref = raw.target_entity.as_ref().or(raw.subject_entity.as_ref());

    let (mut base_satisfied, mut resolved_entity_iri, mut message) = match target_ref {
        None => (
            true,
            None,
            "IntentSpec attached to DomainConcept scope".to_string(),
        ),
        Some(raw_target) => {
            match resolve_plan_endpoint(
                raw_target,
                require_entity_resolution,
                placeholder_alias_map,
            ) {
                EndpointResolution::UnsatisfiedRequireEntity(missing_op) => (
                    false,
                    None,
                    format!(
                        "IntentSpec is waiting for target RequireEntity <{missing_op}> to be realized in urn:grafr:graph:actual"
                    ),
                ),
                EndpointResolution::Resolved(concrete) => {
                    let exists = actual.entities.contains_key(&concrete)
                        || actual.external_symbols.contains(&concrete)
                        || (!concrete.contains('#')
                            && actual
                                .entities
                                .keys()
                                .any(|iri| endpoint_matches(iri, &concrete)));
                    if exists {
                        (
                            true,
                            Some(concrete.clone()),
                            format!(
                                "IntentSpec target <{concrete}> exists in urn:grafr:graph:actual"
                            ),
                        )
                    } else {
                        (
                            false,
                            None,
                            format!(
                                "IntentSpec target <{concrete}> does not yet exist in urn:grafr:graph:actual"
                            ),
                        )
                    }
                }
            }
        }
    };

    // Collect direct or linked test & contract evidence for non-vacuous evaluation.
    let mut verifying_tests: BTreeSet<String> = BTreeSet::new();
    let mut linked_test_ops: Vec<&EvaluatedPlanOperation> = Vec::new();
    let mut linked_contract_ops: Vec<&EvaluatedPlanOperation> = Vec::new();

    for other in pass2_ops {
        if matches!(
            other.kind,
            PlanOperationKind::RequireTest | PlanOperationKind::AcceptanceCriterion
        ) {
            let linked_explicitly = other.linked_intent.as_deref() == Some(op_iri);
            let same_target = resolved_entity_iri.as_ref().is_some_and(|t| {
                other
                    .resolved_entity_iri
                    .as_ref()
                    .is_some_and(|ot| endpoint_matches(ot, t) || endpoint_matches(t, ot))
            });
            if linked_explicitly || same_target {
                linked_test_ops.push(other);
                verifying_tests.extend(other.verifying_test_iris.iter().cloned());
            }
        } else if other.kind == PlanOperationKind::RequireContract {
            let same_target = resolved_entity_iri.as_ref().is_some_and(|t| {
                other
                    .resolved_entity_iri
                    .as_ref()
                    .is_some_and(|ot| endpoint_matches(ot, t) || endpoint_matches(t, ot))
            });
            if same_target {
                linked_contract_ops.push(other);
            }
        }
    }

    if let Some(ref resolved) = resolved_entity_iri {
        for vt in actual.collect_verifying_tests_for_target(resolved) {
            verifying_tests.insert(vt);
        }
    }

    // Also evaluate `gr:requiredTestTarget` / `gr:requiredTestCommand` directly on IntentSpec if present.
    if raw.required_test_target.is_some() || raw.required_test_command.is_some() {
        let direct_test_eval = evaluate_test_criterion_op(
            op_iri,
            PlanOperationKind::RequireTest,
            raw,
            actual,
            require_entity_resolution,
            placeholder_alias_map,
            ctx,
        );
        verifying_tests.extend(direct_test_eval.verifying_test_iris.iter().cloned());
        if !direct_test_eval.satisfied {
            base_satisfied = false;
            message = direct_test_eval.message;
        }
        if resolved_entity_iri.is_none() {
            resolved_entity_iri = direct_test_eval.resolved_entity_iri;
        }
    }

    // If linked RequireTest / AcceptanceCriterion operations exist and any fail, IntentSpec fails too!
    if let Some(failed_linked) = linked_test_ops.iter().find(|o| !o.satisfied) {
        base_satisfied = false;
        message = format!(
            "IntentSpec test/acceptance evidence unsatisfied ({}): {}",
            failed_linked.operation_iri, failed_linked.message
        );
    }

    let has_test_evidence = !verifying_tests.is_empty()
        || !linked_test_ops.is_empty()
        || raw.required_test_target.is_some()
        || raw.required_test_command.is_some();

    let has_contract_evidence = !linked_contract_ops.is_empty()
        || resolved_entity_iri.as_ref().is_some_and(|iri| {
            actual
                .entities
                .get(iri)
                .is_some_and(|ent| !ent.contract_keys.is_empty())
        });

    let quality = if has_test_evidence {
        "verified_with_test"
    } else if has_contract_evidence {
        "verified_with_contract"
    } else {
        "advisory_no_evidence"
    };

    if base_satisfied && quality == "advisory_no_evidence" && !message.contains("advisory") {
        message = format!(
            "{message} (advisory_no_evidence: no linked RequireTest or gr:verifies test coverage)"
        );
    }

    let mut op = EvaluatedPlanOperation::base(
        op_iri.to_string(),
        PlanOperationKind::IntentSpec,
        base_satisfied,
        message,
    );
    op.target_entity = target_ref.cloned();
    op.bound_concept = raw.bound_concept.clone();
    op.resolved_entity_iri = resolved_entity_iri;
    op.intent_prompt = raw.intent_prompt.clone();
    op.required_test_target = raw.required_test_target.clone();
    op.required_test_command = raw.required_test_command.clone();
    op.intent_verification_quality = Some(quality.to_string());
    op.verifying_test_iris = verifying_tests.into_iter().collect();
    op
}

pub(crate) fn endpoint_matches(actual_iri: &str, pattern_iri: &str) -> bool {
    if actual_iri == pattern_iri {
        return true;
    }
    if pattern_iri.contains('#') {
        return false;
    }
    let slash_prefix = format!("{pattern_iri}/");
    let hash_prefix = format!("{pattern_iri}#");
    actual_iri.starts_with(&slash_prefix) || actual_iri.starts_with(&hash_prefix)
}

fn relation_kind_matches(actual_kind: &str, expected_kind: Option<&str>) -> bool {
    let Some(exp_raw) = expected_kind else {
        return true;
    };
    let exp = normalize_relation_kind(exp_raw).unwrap_or(exp_raw);
    actual_kind.eq_ignore_ascii_case(exp)
}

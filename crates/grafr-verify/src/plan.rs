//! Ephemeral Change Plan (`urn:grafr:graph:desired` -> `.grafr/desired.trig`) modeling,
//! write-through mutation, placeholder binding (`gr:realizedBy`), convergence evaluation,
//! and completion back to empty canonical TriG at rest.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, change_operation_iri, code_entity_iri,
    domain_concept_iri, external_symbol_iri, gr_node, module_iri, normalize_repo_path,
};
use grafr_core::rdf::{
    cmp_triples, parse_canonical_turtle, triples_to_named_graph_quads,
    validate_triple_no_blank_nodes,
};
use grafr_core::store::{GrafrStore, SparqlOutputFormat};
use grafr_kernel::curation::can_complete_change_plan;
use grafr_kernel::iri::is_concrete_code_entity_iri;
use oxrdf::{Literal, NamedNode, NamedNodeRef, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::report::VerifyError;
use crate::shacl_gate::filter_and_normalize_actual_relations;

/// Unified execution target allowing Change Plan mutations and convergence checks to run
/// either in-process against `&GrafrStore` (MCP & HTTP `/api/v1/plan/mutate` daemon handlers)
/// or out-of-process over `.grafr/daemon.sock` (`grafr plan` CLI commands).
pub enum PlanBackend<'a> {
    Store {
        store: &'a GrafrStore,
        indexer: &'a dyn WorktreeIndexer,
    },
    Daemon {
        client: &'a DaemonClient,
        daemon_exe: &'a Path,
    },
}

impl<'a> PlanBackend<'a> {
    pub fn sync_worktree(&self, worktree_root: &Path) -> Result<(), VerifyError> {
        match self {
            Self::Store { store, indexer } => {
                store.reload_canonical_graphs()?;
                indexer
                    .index_worktree(worktree_root, store)
                    .map_err(VerifyError::Index)?;
                Ok(())
            }
            Self::Daemon { client, daemon_exe } => {
                match client.send_or_spawn(daemon_exe, IpcRequest::IndexWorktree)? {
                    IpcPayload::WorktreeIndexed(_) => Ok(()),
                    _ => Err(VerifyError::InvalidPlan(
                        "unexpected IPC payload synchronizing worktree index".to_string(),
                    )),
                }
            }
        }
    }

    pub fn fetch_graph_triples(&self, kind: GraphKind) -> Result<Vec<Triple>, VerifyError> {
        match self {
            Self::Store { store, .. } => {
                let quads = store.collect_graph_quads(kind)?;
                Ok(quads
                    .into_iter()
                    .map(|q| Triple::new(q.subject, q.predicate, q.object))
                    .collect())
            }
            Self::Daemon { client, daemon_exe } => {
                let query = format!(
                    "CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{}> {{ ?s ?p ?o }} }}",
                    kind.iri()
                );
                match client.send_or_spawn(
                    daemon_exe,
                    IpcRequest::QuerySparql {
                        query,
                        format: SparqlOutputFormat::Turtle,
                    },
                )? {
                    IpcPayload::QueryOutput { output } => {
                        Ok(parse_canonical_turtle(&output, kind.iri())?)
                    }
                    _ => Err(VerifyError::InvalidPlan(format!(
                        "unexpected IPC payload querying {}",
                        kind.iri()
                    ))),
                }
            }
        }
    }

    pub fn commit_desired_triples(&self, desired_triples: &[Triple]) -> Result<(), VerifyError> {
        for t in desired_triples {
            validate_triple_no_blank_nodes(t, GraphKind::Desired.iri())?;
        }

        let mut sorted = desired_triples.to_vec();
        sorted.sort_by(cmp_triples);
        sorted.dedup();

        match self {
            Self::Store { store, .. } => {
                let quads = triples_to_named_graph_quads(
                    &sorted,
                    NamedNodeRef::new_unchecked(GraphKind::Desired.iri()),
                );
                store.replace_named_graph(GraphKind::Desired, &quads)?;
                store.write_through_desired(&quads)?;
                Ok(())
            }
            Self::Daemon { client, daemon_exe } => {
                let mut update = String::from("CLEAR SILENT GRAPH <urn:grafr:graph:desired> ;\n");
                if !sorted.is_empty() {
                    update.push_str("INSERT DATA {\n  GRAPH <urn:grafr:graph:desired> {\n");
                    for t in &sorted {
                        update.push_str("    ");
                        update.push_str(&t.to_string());
                        update.push_str(" .\n");
                    }
                    update.push_str("  }\n}\n");
                }
                match client.send_or_spawn(daemon_exe, IpcRequest::UpdateSparql { update })? {
                    IpcPayload::UpdateApplied { .. } => Ok(()),
                    _ => Err(VerifyError::InvalidPlan(
                        "unexpected IPC payload writing desired.trig".to_string(),
                    )),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOperationKind {
    RequireEntity,
    RequireRelation,
    ForbidRelation,
    IntentSpec,
}

impl PlanOperationKind {
    pub const fn as_ontology_local(self) -> &'static str {
        match self {
            Self::RequireEntity => "RequireEntity",
            Self::RequireRelation => "RequireRelation",
            Self::ForbidRelation => "ForbidRelation",
            Self::IntentSpec => "IntentSpec",
        }
    }

    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::RequireEntity => "require-entity",
            Self::RequireRelation => "require-relation",
            Self::ForbidRelation => "forbid-relation",
            Self::IntentSpec => "intent-spec",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequireEntitySpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target_entity: Option<String>,
    #[serde(default)]
    pub entity_kind: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub qualified_name: Option<String>,
    #[serde(default)]
    pub bound_concept: Option<String>,
    #[serde(default)]
    pub required_roles: Vec<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequireRelationSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub relation_kind: Option<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForbidRelationSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub relation_kind: Option<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentSpecInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target_entity: Option<String>,
    #[serde(default)]
    pub bound_concept: Option<String>,
    pub intent_prompt: String,
}

/// Unified mutation command reusable across `grafr plan` CLI and REST `POST /api/v1/plan/mutate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlanMutation {
    AddRequireEntity(RequireEntitySpec),
    AddRequireRelation(RequireRelationSpec),
    AddForbidRelation(ForbidRelationSpec),
    AddIntentSpec(IntentSpecInput),
    BindOperation {
        operation_iri: String,
        realized_entity_iri: String,
    },
    RemoveOperation {
        operation_iri: String,
    },
    CompletePlan {
        #[serde(default)]
        force: bool,
        #[serde(default)]
        include_heuristic: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PlanMutationOutcome {
    OperationAdded(AddedPlanOperationReport),
    OperationBound(BindOperationReport),
    OperationRemoved {
        operation_iri: String,
        removed: bool,
    },
    PlanCompleted(CompletePlanReport),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedPlanOperationReport {
    pub operation_iri: String,
    pub kind: PlanOperationKind,
    pub desired_quads: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindOperationReport {
    pub operation_iri: String,
    pub realized_entity_iri: String,
    pub entity_exists_in_actual: bool,
    pub satisfied: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePlanReport {
    pub cleared_operations: usize,
    pub forced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViolatingRelation {
    pub source_iri: String,
    pub relation_kind: String,
    pub target_iri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatedPlanOperation {
    pub operation_iri: String,
    pub kind: PlanOperationKind,
    pub satisfied: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_concept: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_roles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_entity_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_source_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_target_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violating_relations: Vec<ViolatingRelation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStatusReport {
    pub active: bool,
    pub all_satisfied: bool,
    pub structural_satisfied: bool,
    pub include_heuristic: bool,
    pub total_operations: usize,
    pub satisfied_count: usize,
    pub unsatisfied_count: usize,
    pub operations: Vec<EvaluatedPlanOperation>,
}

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

pub fn add_require_entity(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &RequireEntitySpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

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
    add_relation_operation(
        worktree_root,
        backend,
        PlanOperationKind::RequireRelation,
        spec.operation_iri.as_deref(),
        &spec.source,
        &spec.target,
        spec.relation_kind.as_deref(),
        spec.intent_prompt.as_deref(),
    )
}

pub fn add_forbid_relation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &ForbidRelationSpec,
) -> Result<AddedPlanOperationReport, VerifyError> {
    add_relation_operation(
        worktree_root,
        backend,
        PlanOperationKind::ForbidRelation,
        spec.operation_iri.as_deref(),
        &spec.source,
        &spec.target,
        spec.relation_kind.as_deref(),
        spec.intent_prompt.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn add_relation_operation(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    kind: PlanOperationKind,
    explicit_iri: Option<&str>,
    raw_source: &str,
    raw_target: &str,
    raw_rel_kind: Option<&str>,
    raw_intent: Option<&str>,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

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

    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind,
        desired_quads,
    })
}

pub fn add_intent_spec(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    spec: &IntentSpecInput,
) -> Result<AddedPlanOperationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;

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

    let desired_quads = upsert_operation_triples(backend, &op_node, &op_triples)?;
    Ok(AddedPlanOperationReport {
        operation_iri: op_node.as_str().to_string(),
        kind: PlanOperationKind::IntentSpec,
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

/// Evaluates `urn:grafr:graph:desired` against live `urn:grafr:graph:actual`.
pub fn evaluate_change_plan(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    include_heuristic: bool,
) -> Result<PlanStatusReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    backend.sync_worktree(worktree_root)?;
    let desired_triples = backend.fetch_graph_triples(GraphKind::Desired)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;
    Ok(evaluate_change_plan_from_triples(
        &desired_triples,
        &actual_triples,
        include_heuristic,
    ))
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

/// Pure deterministic evaluation of `urn:grafr:graph:desired` triples against
/// `urn:grafr:graph:actual` triples.
pub fn evaluate_change_plan_from_triples(
    desired_triples: &[Triple],
    actual_triples: &[Triple],
    include_heuristic: bool,
) -> PlanStatusReport {
    let parsed_ops = parse_desired_operations(desired_triples);
    if parsed_ops.is_empty() {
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

    // Pass 1: Evaluate all `RequireEntity` operations first and build placeholder resolution maps
    // (`operation_iri -> Option<realized_entity_iri>` and `placeholder_target_iri -> realized_entity_iri`).
    let mut require_entity_resolution: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut placeholder_alias_map: BTreeMap<String, String> = BTreeMap::new();
    let mut evaluated_by_iri: BTreeMap<String, EvaluatedPlanOperation> = BTreeMap::new();

    for (op_iri, raw) in &parsed_ops {
        if raw.kind != Some(PlanOperationKind::RequireEntity) {
            continue;
        }
        let eval = evaluate_require_entity(op_iri, raw, &actual_index);
        require_entity_resolution.insert(op_iri.clone(), eval.resolved_entity_iri.clone());
        if let Some(ref resolved) = eval.resolved_entity_iri
            && let Some(ref placeholder_target) = raw.target_entity
            && placeholder_target != resolved
        {
            placeholder_alias_map.insert(placeholder_target.clone(), resolved.clone());
        }
        evaluated_by_iri.insert(op_iri.clone(), eval);
    }

    // Pass 2: Evaluate `RequireRelation`, `ForbidRelation`, and `IntentSpec` using Pass 1 bindings.
    for (op_iri, raw) in &parsed_ops {
        let Some(kind) = raw.kind else {
            continue;
        };
        if kind == PlanOperationKind::RequireEntity {
            continue;
        }
        let eval = match kind {
            PlanOperationKind::RequireEntity => unreachable!(),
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
            PlanOperationKind::IntentSpec => evaluate_intent_spec(
                op_iri,
                raw,
                &actual_index,
                &require_entity_resolution,
                &placeholder_alias_map,
            ),
        };
        evaluated_by_iri.insert(op_iri.clone(), eval);
    }

    let operations: Vec<EvaluatedPlanOperation> = evaluated_by_iri.into_values().collect();
    let total_operations = operations.len();
    let satisfied_count = operations.iter().filter(|op| op.satisfied).count();
    let unsatisfied_count = total_operations.saturating_sub(satisfied_count);
    let all_satisfied = unsatisfied_count == 0;
    let structural_satisfied = operations
        .iter()
        .filter(|op| {
            matches!(
                op.kind,
                PlanOperationKind::RequireEntity
                    | PlanOperationKind::RequireRelation
                    | PlanOperationKind::ForbidRelation
            )
        })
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

#[derive(Default)]
struct RawDesiredOperation {
    kind: Option<PlanOperationKind>,
    target_entity: Option<String>,
    subject_entity: Option<String>,
    entity_kind: Option<String>,
    repo_path: Option<String>,
    qualified_name: Option<String>,
    bound_concept: Option<String>,
    required_roles: BTreeSet<String>,
    realized_by: Option<String>,
    relation_source: Option<String>,
    relation_target: Option<String>,
    relation_kind: Option<String>,
    intent_prompt: Option<String>,
}

fn parse_desired_operations(desired_triples: &[Triple]) -> BTreeMap<String, RawDesiredOperation> {
    let cls_req_ent = format!("{GR_NAMESPACE}RequireEntity");
    let cls_req_rel = format!("{GR_NAMESPACE}RequireRelation");
    let cls_forbid_rel = format!("{GR_NAMESPACE}ForbidRelation");
    let cls_intent = format!("{GR_NAMESPACE}IntentSpec");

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
        } else if p == p_intent_prompt
            && let Term::Literal(ref lit) = t.object
        {
            ops.entry(s).or_default().intent_prompt = Some(lit.value().to_string());
        }
    }

    ops.retain(|_, v| v.kind.is_some());
    ops
}

#[derive(Default)]
struct ActualEntityRecord {
    iri: String,
    types: BTreeSet<String>,
    roles: BTreeSet<String>,
    repo_path: Option<String>,
    qualified_name: Option<String>,
}

impl ActualEntityRecord {
    fn matches_kind(&self, expected_raw: &str) -> bool {
        let Ok(expected) = normalize_entity_kind(expected_raw) else {
            return false;
        };
        let expected_cls = format!("{GR_NAMESPACE}{expected}");
        if self.types.contains(&expected_cls) {
            return true;
        }
        // `Endpoint` is an `rdfs:subClassOf` `Callable`, and all concrete classes are subclasses of `CodeEntity`.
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
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ActualRelationEdge {
    source_iri: String,
    kind: &'static str,
    target_iri: String,
}

struct ActualGraphIndex {
    entities: BTreeMap<String, ActualEntityRecord>,
    external_symbols: BTreeSet<String>,
    edges: BTreeSet<ActualRelationEdge>,
}

impl ActualGraphIndex {
    fn build(actual_triples: &[Triple], include_heuristic: bool) -> Self {
        let (normalized_triples, _) =
            filter_and_normalize_actual_relations(actual_triples, include_heuristic);

        let cls_ext_sym = format!("{GR_NAMESPACE}ExternalSymbol");
        let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");
        let p_repo_path = format!("{GR_NAMESPACE}repoPath");
        let p_qualified_name = format!("{GR_NAMESPACE}qualifiedName");
        let p_has_role = format!("{GR_NAMESPACE}hasRole");
        let p_calls = format!("{GR_NAMESPACE}calls");
        let p_depends_on = format!("{GR_NAMESPACE}dependsOn");
        let p_communicates_via = format!("{GR_NAMESPACE}communicatesVia");
        let p_rel_source = format!("{GR_NAMESPACE}relationSource");
        let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
        let p_rel_kind = format!("{GR_NAMESPACE}relationKind");

        let mut entities: BTreeMap<String, ActualEntityRecord> = BTreeMap::new();
        let mut external_symbols: BTreeSet<String> = BTreeSet::new();
        let mut reified_iris: BTreeSet<String> = BTreeSet::new();
        let mut edges: BTreeSet<ActualRelationEdge> = BTreeSet::new();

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
                    let rec = entities
                        .entry(s.to_string())
                        .or_insert_with(|| ActualEntityRecord {
                            iri: s.to_string(),
                            ..ActualEntityRecord::default()
                        });
                    rec.types.insert(o.as_str().to_string());
                }
            } else if p == p_repo_path {
                if let Term::Literal(ref lit) = t.object {
                    let rec = entities
                        .entry(s.to_string())
                        .or_insert_with(|| ActualEntityRecord {
                            iri: s.to_string(),
                            ..ActualEntityRecord::default()
                        });
                    rec.repo_path = Some(normalize_repo_path(lit.value()));
                }
            } else if p == p_qualified_name {
                if let Term::Literal(ref lit) = t.object
                    && !s.starts_with("urn:grafr:ext:")
                {
                    let rec = entities
                        .entry(s.to_string())
                        .or_insert_with(|| ActualEntityRecord {
                            iri: s.to_string(),
                            ..ActualEntityRecord::default()
                        });
                    rec.qualified_name = Some(lit.value().to_string());
                }
            } else if p == p_has_role {
                if let Term::NamedNode(ref o) = t.object {
                    let rec = entities
                        .entry(s.to_string())
                        .or_insert_with(|| ActualEntityRecord {
                            iri: s.to_string(),
                            ..ActualEntityRecord::default()
                        });
                    rec.roles.insert(o.as_str().to_string());
                }
            } else if p == p_calls {
                if let Term::NamedNode(ref o) = t.object {
                    edges.insert(ActualRelationEdge {
                        source_iri: s.to_string(),
                        kind: "calls",
                        target_iri: o.as_str().to_string(),
                    });
                    edges.insert(ActualRelationEdge {
                        source_iri: s.to_string(),
                        kind: "dependsOn",
                        target_iri: o.as_str().to_string(),
                    });
                }
            } else if p == p_depends_on {
                if let Term::NamedNode(ref o) = t.object {
                    edges.insert(ActualRelationEdge {
                        source_iri: s.to_string(),
                        kind: "dependsOn",
                        target_iri: o.as_str().to_string(),
                    });
                }
            } else if p == p_communicates_via
                && let Term::NamedNode(ref o) = t.object
            {
                edges.insert(ActualRelationEdge {
                    source_iri: s.to_string(),
                    kind: "communicatesVia",
                    target_iri: o.as_str().to_string(),
                });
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
                if norm_k == "calls" {
                    edges.insert(ActualRelationEdge {
                        source_iri: src,
                        kind: "dependsOn",
                        target_iri: dst,
                    });
                }
            }
        }

        // Remove any non-entity entries that never received a `CodeEntity` subclass type.
        entities.retain(|_, rec| !rec.types.is_empty());

        Self {
            entities,
            external_symbols,
            edges,
        }
    }
}

fn evaluate_require_entity(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
) -> EvaluatedPlanOperation {
    let required_roles_vec: Vec<String> = raw.required_roles.iter().cloned().collect();

    // 1. Explicit `gr:realizedBy <concrete_entity_iri>` takes precedence (allows flexible symbol/file naming).
    if let Some(ref realized_iri) = raw.realized_by {
        let Some(ent) = actual.entities.get(realized_iri) else {
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                false,
                None,
                None,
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
                format!(
                    "realized CodeEntity '{realized_iri}' is missing required ArchitecturalRole(s)"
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
            format!("Satisfied via gr:realizedBy <{realized_iri}>"),
        );
    }

    // 2. Direct candidate IRI match (`targetEntity`, `urn:grafr:entity:*` subject IRI, or derived `(repoPath, qualifiedName)`).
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
                return build_require_entity_eval(
                    op_iri,
                    raw,
                    required_roles_vec,
                    true,
                    Some(ent.iri.clone()),
                    Some("direct_iri".to_string()),
                    format!("Satisfied by concrete CodeEntity <{}>", ent.iri),
                );
            }
        }
    }

    // 3. Attribute match when `(repoPath, qualifiedName)` or unique `qualifiedName` is given.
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
            return build_require_entity_eval(
                op_iri,
                raw,
                required_roles_vec,
                true,
                Some(matched.iri.clone()),
                Some("attributes".to_string()),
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
        format!(
            "Required CodeEntity {desc} not found in urn:grafr:graph:actual (create it directly or bind a concrete entity via `bind_change_operation`)"
        ),
    )
}

fn build_require_entity_eval(
    op_iri: &str,
    raw: &RawDesiredOperation,
    required_roles: Vec<String>,
    satisfied: bool,
    resolved_entity_iri: Option<String>,
    matched_via: Option<String>,
    message: String,
) -> EvaluatedPlanOperation {
    EvaluatedPlanOperation {
        operation_iri: op_iri.to_string(),
        kind: PlanOperationKind::RequireEntity,
        satisfied,
        message,
        target_entity: raw.target_entity.clone(),
        entity_kind: raw.entity_kind.clone(),
        repo_path: raw.repo_path.clone(),
        qualified_name: raw.qualified_name.clone(),
        bound_concept: raw.bound_concept.clone(),
        required_roles,
        realized_by: raw.realized_by.clone(),
        resolved_entity_iri,
        matched_via,
        relation_source: None,
        resolved_source_iri: None,
        relation_target: None,
        resolved_target_iri: None,
        relation_kind: None,
        intent_prompt: raw.intent_prompt.clone(),
        violating_relations: Vec::new(),
    }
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
        return EvaluatedPlanOperation {
            operation_iri: op_iri.to_string(),
            kind: PlanOperationKind::RequireRelation,
            satisfied: false,
            message: "RequireRelation is missing gr:relationSource or gr:relationTarget"
                .to_string(),
            target_entity: None,
            entity_kind: None,
            repo_path: None,
            qualified_name: None,
            bound_concept: raw.bound_concept.clone(),
            required_roles: Vec::new(),
            realized_by: None,
            resolved_entity_iri: None,
            matched_via: None,
            relation_source: raw.relation_source.clone(),
            resolved_source_iri: None,
            relation_target: raw.relation_target.clone(),
            resolved_target_iri: None,
            relation_kind: raw.relation_kind.clone(),
            intent_prompt: raw.intent_prompt.clone(),
            violating_relations: Vec::new(),
        };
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
        return EvaluatedPlanOperation {
            operation_iri: op_iri.to_string(),
            kind: PlanOperationKind::RequireRelation,
            satisfied: false,
            message: format!(
                "gr:relationSource references unsatisfied RequireEntity <{missing_op}>"
            ),
            target_entity: None,
            entity_kind: None,
            repo_path: None,
            qualified_name: None,
            bound_concept: raw.bound_concept.clone(),
            required_roles: Vec::new(),
            realized_by: None,
            resolved_entity_iri: None,
            matched_via: None,
            relation_source: Some(raw_src.clone()),
            resolved_source_iri: None,
            relation_target: Some(raw_dst.clone()),
            resolved_target_iri: resolved_dst_opt,
            relation_kind: raw.relation_kind.clone(),
            intent_prompt: raw.intent_prompt.clone(),
            violating_relations: Vec::new(),
        };
    }

    if let EndpointResolution::UnsatisfiedRequireEntity(missing_op) = dst_res {
        return EvaluatedPlanOperation {
            operation_iri: op_iri.to_string(),
            kind: PlanOperationKind::RequireRelation,
            satisfied: false,
            message: format!(
                "gr:relationTarget references unsatisfied RequireEntity <{missing_op}>"
            ),
            target_entity: None,
            entity_kind: None,
            repo_path: None,
            qualified_name: None,
            bound_concept: raw.bound_concept.clone(),
            required_roles: Vec::new(),
            realized_by: None,
            resolved_entity_iri: None,
            matched_via: None,
            relation_source: Some(raw_src.clone()),
            resolved_source_iri: resolved_src_opt,
            relation_target: Some(raw_dst.clone()),
            resolved_target_iri: None,
            relation_kind: raw.relation_kind.clone(),
            intent_prompt: raw.intent_prompt.clone(),
            violating_relations: Vec::new(),
        };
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

    EvaluatedPlanOperation {
        operation_iri: op_iri.to_string(),
        kind: PlanOperationKind::RequireRelation,
        satisfied,
        message,
        target_entity: None,
        entity_kind: None,
        repo_path: None,
        qualified_name: None,
        bound_concept: raw.bound_concept.clone(),
        required_roles: Vec::new(),
        realized_by: None,
        resolved_entity_iri: None,
        matched_via: None,
        relation_source: Some(raw_src.clone()),
        resolved_source_iri: Some(src),
        relation_target: Some(raw_dst.clone()),
        resolved_target_iri: Some(dst),
        relation_kind: raw.relation_kind.clone(),
        intent_prompt: raw.intent_prompt.clone(),
        violating_relations: Vec::new(),
    }
}

fn evaluate_forbid_relation(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let (Some(raw_src), Some(raw_dst)) = (&raw.relation_source, &raw.relation_target) else {
        return EvaluatedPlanOperation {
            operation_iri: op_iri.to_string(),
            kind: PlanOperationKind::ForbidRelation,
            satisfied: false,
            message: "ForbidRelation is missing gr:relationSource or gr:relationTarget".to_string(),
            target_entity: None,
            entity_kind: None,
            repo_path: None,
            qualified_name: None,
            bound_concept: raw.bound_concept.clone(),
            required_roles: Vec::new(),
            realized_by: None,
            resolved_entity_iri: None,
            matched_via: None,
            relation_source: raw.relation_source.clone(),
            resolved_source_iri: None,
            relation_target: raw.relation_target.clone(),
            resolved_target_iri: None,
            relation_kind: raw.relation_kind.clone(),
            intent_prompt: raw.intent_prompt.clone(),
            violating_relations: Vec::new(),
        };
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

    EvaluatedPlanOperation {
        operation_iri: op_iri.to_string(),
        kind: PlanOperationKind::ForbidRelation,
        satisfied,
        message,
        target_entity: None,
        entity_kind: None,
        repo_path: None,
        qualified_name: None,
        bound_concept: raw.bound_concept.clone(),
        required_roles: Vec::new(),
        realized_by: None,
        resolved_entity_iri: None,
        matched_via: None,
        relation_source: Some(raw_src.clone()),
        resolved_source_iri: Some(src),
        relation_target: Some(raw_dst.clone()),
        resolved_target_iri: Some(dst),
        relation_kind: raw.relation_kind.clone(),
        intent_prompt: raw.intent_prompt.clone(),
        violating_relations: violations,
    }
}

fn evaluate_intent_spec(
    op_iri: &str,
    raw: &RawDesiredOperation,
    actual: &ActualGraphIndex,
    require_entity_resolution: &BTreeMap<String, Option<String>>,
    placeholder_alias_map: &BTreeMap<String, String>,
) -> EvaluatedPlanOperation {
    let target_ref = raw.target_entity.as_ref().or(raw.subject_entity.as_ref());

    let (satisfied, resolved_entity_iri, message) = match target_ref {
        None => (
            true,
            None,
            "IntentSpec attached to DomainConcept scope; behavioral acceptance verified via Behavioral Gate"
                .to_string(),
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
                            && actual.entities.keys().any(|iri| endpoint_matches(iri, &concrete)));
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

    EvaluatedPlanOperation {
        operation_iri: op_iri.to_string(),
        kind: PlanOperationKind::IntentSpec,
        satisfied,
        message,
        target_entity: target_ref.cloned(),
        entity_kind: None,
        repo_path: None,
        qualified_name: None,
        bound_concept: raw.bound_concept.clone(),
        required_roles: Vec::new(),
        realized_by: None,
        resolved_entity_iri,
        matched_via: None,
        relation_source: None,
        resolved_source_iri: None,
        relation_target: None,
        resolved_target_iri: None,
        relation_kind: None,
        intent_prompt: raw.intent_prompt.clone(),
        violating_relations: Vec::new(),
    }
}

fn endpoint_matches(actual_iri: &str, pattern_iri: &str) -> bool {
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

fn ensure_worktree_initialized(worktree_root: &Path) -> Result<(), VerifyError> {
    let canonical = fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    if !canonical.join(".grafr/ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(canonical.display().to_string()));
    }
    Ok(())
}

fn parse_non_blank_iri(raw: &str, field: &str) -> Result<NamedNode, VerifyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VerifyError::InvalidPlan(format!(
            "`{field}` must not be empty"
        )));
    }
    if trimmed.starts_with("_:") || trimmed.contains("_:") {
        return Err(VerifyError::InvalidPlan(format!(
            "anonymous RDF blank identifier '{trimmed}' is strictly forbidden in `{field}`"
        )));
    }
    NamedNode::new(trimmed).map_err(|err| {
        VerifyError::InvalidPlan(format!("invalid IRI '{trimmed}' for `{field}`: {err}"))
    })
}

pub fn normalize_entity_kind(raw: &str) -> Result<&'static str, VerifyError> {
    let stripped = raw.trim().strip_prefix(GR_NAMESPACE).unwrap_or(raw.trim());
    match stripped.to_ascii_lowercase().as_str() {
        "module" | "file" => Ok("Module"),
        "callable" | "function" | "fn" | "method" => Ok("Callable"),
        "typedefinition" | "type-definition" | "type_definition" | "type" | "struct" | "class"
        | "enum" | "interface" => Ok("TypeDefinition"),
        "endpoint" | "route" => Ok("Endpoint"),
        "datastore" | "data-store" | "data_store" | "table" => Ok("DataStore"),
        "codeentity" | "code-entity" | "code_entity" => Ok("CodeEntity"),
        _ => Err(VerifyError::InvalidPlan(format!(
            "unsupported entityKind '{raw}' (expected Module, Callable, TypeDefinition, Endpoint, or DataStore)"
        ))),
    }
}

pub fn normalize_relation_kind(raw: &str) -> Result<&'static str, VerifyError> {
    let stripped = raw.trim().strip_prefix(GR_NAMESPACE).unwrap_or(raw.trim());
    match stripped.to_ascii_lowercase().as_str() {
        "calls" | "call" => Ok("calls"),
        "dependson" | "depends_on" | "depends-on" => Ok("dependsOn"),
        "communicatesvia" | "communicates_via" | "communicates-via" | "contract_link"
        | "contract-link" => Ok("communicatesVia"),
        _ => Err(VerifyError::InvalidPlan(format!(
            "unsupported relationKind '{raw}' (expected 'calls', 'depends_on', or 'communicates_via')"
        ))),
    }
}

pub fn normalize_role_iri(raw: &str) -> Result<NamedNode, VerifyError> {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("urn:")
    {
        return parse_non_blank_iri(trimmed, "hasRole");
    }
    let canonical = match trimmed.to_ascii_lowercase().as_str() {
        "httphandler" | "http-handler" | "http_handler" => "HttpHandler",
        "repository" | "repo" => "Repository",
        "eventpublisher" | "event-publisher" | "event_publisher" => "EventPublisher",
        "eventconsumer" | "event-consumer" | "event_consumer" => "EventConsumer",
        _ => {
            return Err(VerifyError::InvalidPlan(format!(
                "unsupported ArchitecturalRole '{raw}' (expected HttpHandler, Repository, EventPublisher, or EventConsumer)"
            )));
        }
    };
    Ok(gr_node(canonical))
}

pub fn normalize_concept_iri(raw: &str) -> Result<NamedNode, VerifyError> {
    let trimmed = raw.trim();
    if trimmed.starts_with("_:") {
        return Err(VerifyError::InvalidPlan(format!(
            "anonymous RDF blank identifier '{trimmed}' is strictly forbidden"
        )));
    }
    if trimmed.starts_with("urn:grafr:concept:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return parse_non_blank_iri(trimmed, "boundConcept");
    }
    Ok(domain_concept_iri(trimmed))
}

pub fn normalize_entity_or_endpoint_ref(raw: &str) -> Result<NamedNode, VerifyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VerifyError::InvalidPlan(
            "entity or relation endpoint reference must not be empty".to_string(),
        ));
    }
    if trimmed.starts_with("_:") || trimmed.contains("_:") {
        return Err(VerifyError::InvalidPlan(format!(
            "anonymous RDF blank identifier '{trimmed}' is strictly forbidden"
        )));
    }
    if trimmed.starts_with("urn:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return parse_non_blank_iri(trimmed, "endpoint");
    }
    // Support external package shorthand like `cargo:sqlx` or `npm:@prisma/client#PrismaClient`.
    if let Some((eco, rest)) = trimmed.split_once(':')
        && matches!(
            eco.to_ascii_lowercase().as_str(),
            "cargo" | "npm" | "pypi" | "pip" | "ext"
        )
    {
        let ecosystem = if eco.eq_ignore_ascii_case("pip") {
            "pypi"
        } else {
            eco
        };
        let (pkg, sym) = match rest.split_once('#') {
            Some((p, s)) => (p, Some(s)),
            None => (rest, None),
        };
        return Ok(external_symbol_iri(ecosystem, pkg, sym));
    }
    // Support `src/file.rs#symbol` shorthand.
    if let Some((path, sym)) = trimmed.split_once('#') {
        return Ok(code_entity_iri(path, sym));
    }
    // Otherwise treat as repository-relative module/directory path prefix.
    Ok(module_iri(trimmed))
}

fn term_as_str(term: &Term) -> Option<&str> {
    match term {
        Term::Literal(lit) => Some(lit.value()),
        Term::NamedNode(n) => Some(n.as_str()),
        _ => None,
    }
}

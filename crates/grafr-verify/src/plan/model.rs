//! Ephemeral Change Plan (`urn:grafr:graph:desired` -> `.grafr/desired.trig`) core types,
//! backend abstraction, and IRI/predicate normalization helpers.

use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, code_entity_iri, domain_concept_iri, external_symbol_iri, gr_node,
    module_iri,
};
use grafr_core::rdf::{
    cmp_triples, parse_canonical_turtle, triples_to_named_graph_quads,
    validate_triple_no_blank_nodes,
};
use grafr_core::store::{GrafrStore, SparqlOutputFormat};
use oxrdf::{NamedNode, NamedNodeRef, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::report::VerifyError;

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
    ScopeFence,
    RequireContract,
    ForbidEntity,
    FreezeInterface,
    AcceptanceCriterion,
    RequireTest,
}

impl PlanOperationKind {
    pub const fn as_ontology_local(self) -> &'static str {
        match self {
            Self::RequireEntity => "RequireEntity",
            Self::RequireRelation => "RequireRelation",
            Self::ForbidRelation => "ForbidRelation",
            Self::IntentSpec => "IntentSpec",
            Self::ScopeFence => "ScopeFence",
            Self::RequireContract => "RequireContract",
            Self::ForbidEntity => "ForbidEntity",
            Self::FreezeInterface => "FreezeInterface",
            Self::AcceptanceCriterion => "AcceptanceCriterion",
            Self::RequireTest => "RequireTest",
        }
    }

    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::RequireEntity => "require-entity",
            Self::RequireRelation => "require-relation",
            Self::ForbidRelation => "forbid-relation",
            Self::IntentSpec => "intent-spec",
            Self::ScopeFence => "scope-fence",
            Self::RequireContract => "require-contract",
            Self::ForbidEntity => "forbid-entity",
            Self::FreezeInterface => "freeze-interface",
            Self::AcceptanceCriterion => "acceptance-criterion",
            Self::RequireTest => "require-test",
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
    #[serde(default)]
    pub require_semantic_binding: Option<bool>,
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
    #[serde(default)]
    pub required_test_target: Option<String>,
    #[serde(default)]
    pub required_test_command: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeFenceSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub allowed_prefixes: Vec<String>,
    #[serde(default)]
    pub frozen_prefixes: Vec<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequireContractSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target_entity: Option<String>,
    pub contract_key: String,
    #[serde(default)]
    pub polarity: Option<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForbidEntitySpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    pub target: String,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeInterfaceSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    pub target_entity: String,
    #[serde(default)]
    pub expected_fingerprint: Option<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequireTestSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub linked_intent: Option<String>,
    #[serde(default)]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceCriterionSpec {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub linked_intent: Option<String>,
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
    AddScopeFence(ScopeFenceSpec),
    AddRequireContract(RequireContractSpec),
    AddForbidEntity(ForbidEntitySpec),
    AddFreezeInterface(FreezeInterfaceSpec),
    AddRequireTest(RequireTestSpec),
    AddAcceptanceCriterion(AcceptanceCriterionSpec),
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_contract_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_polarity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_test_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_test_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_verification_quality: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifying_test_iris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_semantic_binding: Option<bool>,
}

impl EvaluatedPlanOperation {
    pub(crate) fn base(
        operation_iri: String,
        kind: PlanOperationKind,
        satisfied: bool,
        message: String,
    ) -> Self {
        Self {
            operation_iri,
            kind,
            satisfied,
            message,
            target_entity: None,
            entity_kind: None,
            repo_path: None,
            qualified_name: None,
            bound_concept: None,
            required_roles: Vec::new(),
            realized_by: None,
            resolved_entity_iri: None,
            matched_via: None,
            relation_source: None,
            resolved_source_iri: None,
            relation_target: None,
            resolved_target_iri: None,
            relation_kind: None,
            intent_prompt: None,
            violating_relations: Vec::new(),
            allowed_prefixes: Vec::new(),
            frozen_prefixes: Vec::new(),
            required_contract_key: None,
            contract_polarity: None,
            expected_fingerprint: None,
            observed_fingerprint: None,
            required_test_target: None,
            required_test_command: None,
            linked_intent: None,
            intent_verification_quality: None,
            verifying_test_iris: Vec::new(),
            require_semantic_binding: None,
        }
    }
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

pub(crate) fn ensure_worktree_initialized(worktree_root: &Path) -> Result<(), VerifyError> {
    let canonical = fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    if !canonical.join(".grafr/ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(canonical.display().to_string()));
    }
    Ok(())
}

pub(crate) fn parse_non_blank_iri(raw: &str, field: &str) -> Result<NamedNode, VerifyError> {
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
        "implements" => Ok("implements"),
        "extends" => Ok("extends"),
        "readsfrom" | "reads_from" | "reads-from" => Ok("readsFrom"),
        "writesto" | "writes_to" | "writes-to" => Ok("writesTo"),
        "callsendpoint" | "calls_endpoint" | "calls-endpoint" => Ok("callsEndpoint"),
        "publishesto" | "publishes_to" | "publishes-to" => Ok("publishesTo"),
        "subscribesto" | "subscribes_to" | "subscribes-to" => Ok("subscribesTo"),
        "verifies" => Ok("verifies"),
        _ => Err(VerifyError::InvalidPlan(format!(
            "unsupported relationKind '{raw}' (expected 'calls', 'depends_on', 'communicates_via', 'implements', 'extends', 'reads_from', 'writes_to', 'calls_endpoint', 'publishes_to', 'subscribes_to', or 'verifies')"
        ))),
    }
}

pub fn normalize_contract_polarity(raw: &str) -> Result<&'static str, VerifyError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "provider" => Ok("provider"),
        "consumer" => Ok("consumer"),
        "producer" => Ok("producer"),
        _ => Err(VerifyError::InvalidPlan(format!(
            "unsupported contractPolarity '{raw}' (expected 'provider', 'consumer', or 'producer')"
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
            "cargo"
                | "npm"
                | "pypi"
                | "pip"
                | "go"
                | "maven"
                | "nuget"
                | "composer"
                | "gem"
                | "ext"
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

pub(crate) fn term_as_str(term: &Term) -> Option<&str> {
    match term {
        Term::Literal(lit) => Some(lit.value()),
        Term::NamedNode(n) => Some(n.as_str()),
        _ => None,
    }
}

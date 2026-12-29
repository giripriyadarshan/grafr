//! `rmcp` MCP server implementation exposing Grafr's 4 architectural resources
//! and 13 Reconciliation, semantic context, exploration, diff, plan-drafting,
//! simulation, SPARQL, and verification tools over both `.grafr/daemon.sock`
//! (`grafr mcp` `stdio`) and `/mcp` Streamable HTTP.

use std::fs;
use std::sync::Arc;

use axum::Router;
use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
use grafr_core::daemon::server::{BoxedAsyncRead, BoxedAsyncWrite, DaemonHandle, McpStdioHandler};
use grafr_core::iri::{GraphKind, canonical_prefixes, gr_node};
use grafr_core::rdf::{
    cmp_triples, parse_canonical_turtle, serialize_canonical_trig, serialize_canonical_turtle,
};
use grafr_core::scaffold::plan_draft_path;
use grafr_core::store::{GrafrStore, SparqlOutputFormat};
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::enrich::propose_inferred_semantic_bindings;
use grafr_verify::plan::{
    ForbidEntitySpec, FreezeInterfaceSpec, IntentSpecInput, PlanActor, PlanBackend,
    PlanSimulationReport, RequireContractSpec, RequireEntitySpec, RequireTestSpec, ScopeFenceSpec,
    bind_change_operation as bind_plan_operation, build_forbid_entity_triples,
    build_freeze_interface_triples, build_intent_spec_triples, build_relation_operation_triples,
    build_require_contract_triples, build_require_entity_triples, build_require_test_triples,
    build_scope_fence_triples, read_plan_draft_triples,
    simulate_change_plan as run_plan_simulation, write_plan_draft,
};
use grafr_verify::report::{
    VerificationMode, VerificationOptions, VerificationReport, cache_and_broadcast_verification,
};
use grafr_verify::{VerifyBackend, verify_worktree_with_backend};
use oxrdf::{Literal, NamedNode, Triple};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{
        CallToolResult, ContentBlock, Implementation, ListResourcesResult, PaginatedRequestParams,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::{Deserialize, Serialize};

use crate::analysis::{
    analyze_impact_in_store, get_architecture_diff_in_store, search_architecture_in_store,
    trace_flow_in_store,
};
use crate::context::{
    collect_all_shape_files, collect_triples, get_reconciliation_plan_in_store,
    get_semantic_context_in_store_with_options, list_domain_concepts_in_store,
};

pub const RESOURCE_ONTOLOGY_URI: &str = "grafr://ontology";
pub const RESOURCE_SHAPES_URI: &str = "grafr://shapes";
pub const RESOURCE_PLAN_URI: &str = "grafr://plan";
pub const RESOURCE_PLAN_DRAFT_URI: &str = "grafr://plan-draft";
pub const DEFAULT_MCP_AGENT_IRI: &str = "urn:grafr:agent:mcp";

#[derive(Clone)]
pub struct GrafrMcpServer {
    handle: DaemonHandle,
}

impl GrafrMcpServer {
    pub fn new(handle: DaemonHandle) -> Self {
        Self { handle }
    }
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct GetReconciliationPlanArgs {
    /// Include Heuristic Structural Relations when evaluating relation requirements (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BindChangeOperationArgs {
    /// The `gr:RequireEntity` operation IRI in `urn:grafr:graph:desired`
    pub operation_iri: String,
    /// Concrete `CodeEntity` IRI realized in repository source code (`urn:grafr:entity:...`)
    pub realized_entity_iri: String,
}

const fn default_context_hops() -> usize {
    2
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetSemanticContextArgs {
    /// DomainConcept IRI/slug, CodeEntity/Module IRI, or repository-relative file/directory path
    pub target: String,
    /// Neighborhood traversal radius in hops (`0..=5`, defaults to `2`)
    #[serde(default = "default_context_hops")]
    pub hops: usize,
    /// Include Heuristic Structural Relations alongside Resolved relations (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
    /// Detail level (`"summary"` omits verbose signatures/doc details and compacts bindings; `"full"` is default)
    #[serde(default)]
    pub detail_level: Option<String>,
    /// Maximum ranked entities to return (`1..=250`, defaults to `60`)
    #[serde(default)]
    pub max_entities: Option<usize>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ListDomainConceptsArgs {
    /// Optional case-insensitive text filter across concept IRI, prefLabel, altLabel, and definition
    #[serde(default)]
    pub query: Option<String>,
    /// Optional Curation State filter (`"curated"` or `"inferred"`)
    #[serde(default)]
    pub curation_state: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpConceptProposal {
    pub slug: String,
    pub pref_label: String,
    #[serde(default)]
    pub alt_labels: Vec<String>,
    #[serde(default)]
    pub broader_slugs: Vec<String>,
    #[serde(default)]
    pub definition: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpBindingProposal {
    pub subject_entity_iri: String,
    pub concept_slug: String,
    #[serde(default)]
    pub rationale: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ProposeSemanticAnnotationsArgs {
    /// Agent-proposed SKOS Domain Concepts (`gr:curationState "inferred"`)
    #[serde(default)]
    pub concepts: Vec<McpConceptProposal>,
    /// Agent-proposed Semantic Bindings (`gr:curationState "inferred"`)
    #[serde(default)]
    pub bindings: Vec<McpBindingProposal>,
    /// Optional W3C PROV-O agent IRI or identifier (defaults to `"urn:grafr:agent:mcp"`)
    #[serde(default)]
    pub agent_id: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QuerySparqlArgs {
    /// Read-only SPARQL 1.1 query (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`) across the five Named Graphs
    pub query: String,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct VerifyChangesArgs {
    /// Stage 1 Governance Artifact baseline is locked to `"HEAD"`; non-`"HEAD"` overrides are rejected
    #[serde(default)]
    pub baseline: Option<String>,
    /// Include Heuristic Structural Relations during Stage 2 Semantic Gate evaluation (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
    /// Verification execution mode (`"fast"`, `"affected"`, or `"full"`, defaults to `"full"`)
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchArchitectureArgs {
    /// Search query text across Domain Concepts, Modules, Symbols, Contracts, and rationales
    pub query: String,
    /// Search scope (`"all"`, `"concept"`, `"module"`, `"symbol"`, or `"contract"`, defaults to `"all"`)
    #[serde(default)]
    pub scope: Option<String>,
    /// Maximum matches to return (`1..=100`, defaults to `20`)
    #[serde(default)]
    pub limit: Option<usize>,
    /// Include test/fixture entities in results (defaults to false)
    #[serde(default)]
    pub include_tests: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AnalyzeImpactArgs {
    /// DomainConcept IRI/slug, CodeEntity/Module IRI, `path#symbol`, repo path, or ExternalSymbol IRI
    pub target: String,
    /// Reverse-BFS depth (`1..=4`, defaults to `3`)
    #[serde(default)]
    pub depth: Option<usize>,
    /// Include Heuristic Structural Relations alongside Resolved relations (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TraceFlowArgs {
    /// DomainConcept IRI/slug, CodeEntity/Module IRI, `path#symbol`, repo path, or ExternalSymbol IRI
    pub target: String,
    /// Flow direction (`"both"`, `"upstream"`, or `"downstream"`, defaults to `"both"`)
    #[serde(default)]
    pub direction: Option<String>,
    /// Traversal depth (`1..=4`, defaults to `3`)
    #[serde(default)]
    pub depth: Option<usize>,
    /// Include Heuristic Structural Relations alongside Resolved relations (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct GetArchitectureDiffArgs {
    /// Baseline is locked to `"HEAD"` for agent safety; non-`"HEAD"` overrides are rejected
    #[serde(default)]
    pub baseline: Option<String>,
    /// Include Heuristic Structural Relations in edge diff comparison (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct McpRequireEntityInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target_entity: Option<String>,
    #[serde(default, alias = "kind")]
    pub entity_kind: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub qualified_name: Option<String>,
    #[serde(default, alias = "concept")]
    pub bound_concept: Option<String>,
    #[serde(default, alias = "roles")]
    pub required_roles: Vec<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
    #[serde(default)]
    pub require_semantic_binding: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpRequireRelationInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(alias = "from")]
    pub source: String,
    #[serde(alias = "to")]
    pub target: String,
    #[serde(default, alias = "kind")]
    pub relation_kind: Option<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpForbidRelationInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(alias = "from")]
    pub source: String,
    #[serde(alias = "to")]
    pub target: String,
    #[serde(default, alias = "kind")]
    pub relation_kind: Option<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpRequireContractInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default, alias = "target")]
    pub target_entity: Option<String>,
    #[serde(alias = "key")]
    pub contract_key: String,
    #[serde(default)]
    pub polarity: Option<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpForbidEntityInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(alias = "target_entity")]
    pub target: String,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpFreezeInterfaceInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(alias = "target")]
    pub target_entity: String,
    #[serde(default, alias = "fingerprint")]
    pub expected_fingerprint: Option<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct McpScopeFenceInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default, alias = "allow")]
    pub allowed_prefixes: Vec<String>,
    #[serde(default, alias = "freeze")]
    pub frozen_prefixes: Vec<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct McpIntentSpecInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default, alias = "target")]
    pub target_entity: Option<String>,
    #[serde(default, alias = "concept")]
    pub bound_concept: Option<String>,
    #[serde(alias = "prompt")]
    pub intent_prompt: String,
    #[serde(default, alias = "test_target")]
    pub required_test_target: Option<String>,
    #[serde(default, alias = "test_command")]
    pub required_test_command: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct McpRequireTestInput {
    #[serde(default)]
    pub operation_iri: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub linked_intent: Option<String>,
    #[serde(default, alias = "intent")]
    pub intent_prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct CandidatePlanOperationsInput {
    #[serde(default)]
    pub require_entities: Vec<McpRequireEntityInput>,
    #[serde(default)]
    pub require_relations: Vec<McpRequireRelationInput>,
    #[serde(default)]
    pub forbid_relations: Vec<McpForbidRelationInput>,
    #[serde(default)]
    pub require_contracts: Vec<McpRequireContractInput>,
    #[serde(default)]
    pub forbid_entities: Vec<McpForbidEntityInput>,
    #[serde(default)]
    pub freeze_interfaces: Vec<McpFreezeInterfaceInput>,
    #[serde(default)]
    pub scope_fence: Option<McpScopeFenceInput>,
    #[serde(default)]
    pub scope_fences: Vec<McpScopeFenceInput>,
    #[serde(default)]
    pub intent_specs: Vec<McpIntentSpecInput>,
    #[serde(default)]
    pub require_tests: Vec<McpRequireTestInput>,
    #[serde(default)]
    pub require_semantic_binding: Option<bool>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ProposeChangePlanArgs {
    /// Optional human-readable summary of the proposed Change Plan draft
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub require_entities: Vec<McpRequireEntityInput>,
    #[serde(default)]
    pub require_relations: Vec<McpRequireRelationInput>,
    #[serde(default)]
    pub forbid_relations: Vec<McpForbidRelationInput>,
    #[serde(default)]
    pub require_contracts: Vec<McpRequireContractInput>,
    #[serde(default)]
    pub forbid_entities: Vec<McpForbidEntityInput>,
    #[serde(default)]
    pub freeze_interfaces: Vec<McpFreezeInterfaceInput>,
    #[serde(default)]
    pub scope_fence: Option<McpScopeFenceInput>,
    #[serde(default)]
    pub scope_fences: Vec<McpScopeFenceInput>,
    #[serde(default)]
    pub intent_specs: Vec<McpIntentSpecInput>,
    #[serde(default)]
    pub require_tests: Vec<McpRequireTestInput>,
    /// Enforce Zero Undocumented Additions (`gr:requireSemanticBinding true`)
    #[serde(default)]
    pub require_semantic_binding: Option<bool>,
    /// Optional W3C PROV-O agent IRI or identifier (defaults to `"urn:grafr:agent:mcp"`)
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Include Heuristic Structural Relations during pre-flight simulation (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposeChangePlanReport {
    pub draft_path: String,
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub operation_iris: Vec<String>,
    pub operation_count: usize,
    pub draft_quad_count: usize,
    pub approval_required: bool,
    pub approval_notice: String,
    pub simulation: PlanSimulationReport,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct SimulateChangePlanArgs {
    /// Plan source to simulate (`"draft"` for `.grafr/plan-draft.trig` or `"active"` for `.grafr/desired.trig`, defaults to `"draft"`)
    #[serde(default)]
    pub source: Option<String>,
    /// Optional inline candidate operations for pure dry-run simulation without writing disk
    #[serde(default)]
    pub candidate_operations: Option<CandidatePlanOperationsInput>,
    /// Include Heuristic Structural Relations during simulation (defaults to false)
    #[serde(default)]
    pub include_heuristic: bool,
}

#[rmcp::tool_router]
impl GrafrMcpServer {
    #[rmcp::tool(
        description = "Evaluate the active Change Plan (urn:grafr:graph:desired) against urn:grafr:graph:actual, returning unsatisfied and satisfied Change Operations, Intent Specs, affected inbound callers, bound Domain Concepts, and applicable Architectural Invariants"
    )]
    async fn get_reconciliation_plan(
        &self,
        Parameters(args): Parameters<GetReconciliationPlanArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                get_reconciliation_plan_in_store(&root, store, args.include_heuristic)
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Record gr:realizedBy linking a gr:RequireEntity operation IRI in urn:grafr:graph:desired to the concrete CodeEntity IRI created during Reconciliation, writing through atomically to .grafr/desired.trig without altering protected plan requirements"
    )]
    async fn bind_change_operation(
        &self,
        Parameters(args): Parameters<BindChangeOperationArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                let backend = PlanBackend::Store {
                    store,
                    indexer: indexer.as_ref(),
                };
                let out = bind_plan_operation(
                    &root,
                    &backend,
                    &args.operation_iri,
                    &args.realized_entity_iri,
                )
                .map_err(|err| err.to_string())?;
                handle.broadcast_event(
                    "plan_updated",
                    serde_json::to_value(&out).unwrap_or_else(|_| serde_json::json!({})),
                );
                Ok(out)
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Fetch the importance-ranked, token-budgeted k-hop architectural neighborhood of a DomainConcept IRI/slug, CodeEntity/Module IRI, or repository-relative path, with detail_level ('summary'|'full'), max_entities (default 60, max 250), and truncation metadata"
    )]
    async fn get_semantic_context(
        &self,
        Parameters(args): Parameters<GetSemanticContextArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                get_semantic_context_in_store_with_options(
                    store,
                    &args.target,
                    args.hops,
                    args.include_heuristic,
                    args.detail_level.as_deref(),
                    args.max_entities,
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "List or search SKOS DomainConcepts in urn:grafr:graph:vocabulary with optional text query and curation_state filter, returning labels, definitions, broader concepts, curation state, and bound entity counts"
    )]
    async fn list_domain_concepts(
        &self,
        Parameters(args): Parameters<ListDomainConceptsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            handle.with_store(true, |store| {
                list_domain_concepts_in_store(
                    store,
                    args.query.as_deref(),
                    args.curation_state.as_deref(),
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Register Inferred SKOS DomainConcepts and/or SemanticBindings with W3C PROV-O agent provenance and current Interface Fingerprints while strictly protecting all Curated records and never mutating .grafr/ontology.ttl"
    )]
    async fn propose_semantic_annotations(
        &self,
        Parameters(args): Parameters<ProposeSemanticAnnotationsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let agent_node = match resolve_mcp_agent_iri(args.agent_id.as_deref()) {
            Ok(node) => node,
            Err(msg) => return Ok(CallToolResult::error(vec![ContentBlock::text(msg)])),
        };

        let concepts: Vec<DomainConceptProposal> = args
            .concepts
            .into_iter()
            .map(|c| DomainConceptProposal {
                slug: c.slug,
                pref_label: c.pref_label,
                alt_labels: c.alt_labels,
                broader_slugs: c.broader_slugs,
                definition: c.definition,
            })
            .collect();

        let bindings: Vec<SemanticBindingProposal> = args
            .bindings
            .into_iter()
            .map(|b| SemanticBindingProposal {
                subject_entity_iri: b.subject_entity_iri,
                concept_slug: b.concept_slug,
                rationale: b.rationale,
            })
            .collect();

        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            handle.with_store(false, |store| {
                let backend = SemanticBackend::Store(store);
                let out = propose_inferred_semantic_bindings(
                    &root,
                    &backend,
                    &concepts,
                    &bindings,
                    &agent_node,
                )
                .map_err(|err| err.to_string())?;
                handle.broadcast_event(
                    "semantic_updated",
                    serde_json::to_value(&out).unwrap_or_else(|_| serde_json::json!({})),
                );
                Ok(out)
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Execute a strictly read-only SPARQL 1.1 query (SELECT, ASK, CONSTRUCT, DESCRIBE) across Grafr's five Named Graphs, rejecting all SPARQL Update mutations"
    )]
    async fn query_sparql(
        &self,
        Parameters(args): Parameters<QuerySparqlArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            handle.with_store(true, |store| {
                store
                    .execute_query(&args.query, SparqlOutputFormat::Json)
                    .map_err(|err| err.to_string())
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        match res {
            Ok(raw_json) => Ok(CallToolResult::success(vec![ContentBlock::text(raw_json)])),
            Err(err_msg) => Ok(CallToolResult::error(vec![ContentBlock::text(err_msg)])),
        }
    }

    #[rmcp::tool(
        description = "Execute the Three-Stage Verification Oracle in 'fast', 'affected', or 'full' mode (Stage 1: Governance Artifact integrity & Scope Fence check; Stage 2: Change Plan convergence + SHACL Architectural Invariants; Stage 3: trusted Behavioral Gate)"
    )]
    async fn verify_changes(
        &self,
        Parameters(args): Parameters<VerifyChangesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || run_in_process_verification(&handle, args))
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Search Domain Concepts, Modules, Symbols, and HTTP/RPC/SQL Contracts with plain-English rdfs:comment rationales, parent capability/module hints, and gr:verifies linked test counts"
    )]
    async fn search_architecture(
        &self,
        Parameters(args): Parameters<SearchArchitectureArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                search_architecture_in_store(
                    store,
                    &args.query,
                    args.scope.as_deref(),
                    args.limit,
                    args.include_tests,
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Compute reverse-BFS blast radius for a target entity/module/concept, returning risk_level, direct_callers, transitive_caller_count, affected_capabilities, affected_endpoints, affected_modules, applicable SHACL invariants, and edge confidence summary"
    )]
    async fn analyze_impact(
        &self,
        Parameters(args): Parameters<AnalyzeImpactArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                analyze_impact_in_store(
                    &root,
                    store,
                    &args.target,
                    args.depth,
                    args.include_heuristic,
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Trace bounded upstream and/or downstream execution and cross-language ContractLink steps (gr:calls, gr:callsEndpoint, gr:readsFrom, gr:writesTo, gr:publishesTo, gr:subscribesTo, gr:implements, gr:extends)"
    )]
    async fn trace_flow(
        &self,
        Parameters(args): Parameters<TraceFlowArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                trace_flow_in_store(
                    store,
                    &args.target,
                    args.direction.as_deref(),
                    args.depth,
                    args.include_heuristic,
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Compare current working-tree graph:actual and graph:semantic against HEAD baseline without mutating .grafr/db, returning added/removed/interface-changed entities, added/removed edges, ScopeFence out_of_scope_paths, undocumented public entities, newly drifted bindings, and affected capabilities"
    )]
    async fn get_architecture_diff(
        &self,
        Parameters(args): Parameters<GetArchitectureDiffArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || {
            let root = handle.worktree_root().to_path_buf();
            let indexer = Arc::clone(handle.indexer());
            handle.with_store(false, |store| {
                store
                    .reload_canonical_graphs()
                    .map_err(|err| err.to_string())?;
                indexer.index_worktree(&root, store)?;
                get_architecture_diff_in_store(
                    &root,
                    store,
                    args.baseline.as_deref(),
                    args.include_heuristic,
                )
            })
        })
        .await
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Stage a guardrail-verified Change Plan draft ONLY into .grafr/plan-draft.trig with W3C PROV-O attribution (never modifying .grafr/desired.trig or self-approving), simulate SHACL invariants on the draft, broadcast plan_draft_updated, and require explicit human approval via `grafr plan approve` or Studio UI"
    )]
    async fn propose_change_plan(
        &self,
        Parameters(args): Parameters<ProposeChangePlanArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let agent_node = match resolve_mcp_agent_iri(args.agent_id.as_deref()) {
            Ok(node) => node,
            Err(msg) => return Ok(CallToolResult::error(vec![ContentBlock::text(msg)])),
        };
        let handle = self.handle.clone();
        let res =
            tokio::task::spawn_blocking(move || run_propose_change_plan(&handle, args, agent_node))
                .await
                .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }

    #[rmcp::tool(
        description = "Simulate a Change Plan draft ('.grafr/plan-draft.trig'), active Change Plan ('.grafr/desired.trig'), or inline candidate_operations against SHACL Architectural Invariants without mutating disk state, returning PlanSimulationReport"
    )]
    async fn simulate_change_plan(
        &self,
        Parameters(args): Parameters<SimulateChangePlanArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let handle = self.handle.clone();
        let res = tokio::task::spawn_blocking(move || run_simulate_change_plan(&handle, args))
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        json_or_tool_error(res)
    }
}

#[rmcp::tool_handler]
impl ServerHandler for GrafrMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("grafr", env!("CARGO_PKG_VERSION")))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.handle.touch_activity();
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new(RESOURCE_ONTOLOGY_URI, "ontology").with_mime_type("text/turtle"),
            Resource::new(RESOURCE_SHAPES_URI, "shapes").with_mime_type("text/turtle"),
            Resource::new(RESOURCE_PLAN_URI, "plan").with_mime_type("application/trig"),
            Resource::new(RESOURCE_PLAN_DRAFT_URI, "plan-draft").with_mime_type("application/trig"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let handle = self.handle.clone();
        let uri = request.uri.clone();
        let (mime, body) = tokio::task::spawn_blocking(move || read_grafr_resource(&handle, &uri))
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))??;

        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(body, request.uri).with_mime_type(mime),
        ])
        .into())
    }
}

fn read_grafr_resource(
    handle: &DaemonHandle,
    uri: &str,
) -> Result<(&'static str, String), ErrorData> {
    let prefixes = canonical_prefixes();
    match uri {
        RESOURCE_ONTOLOGY_URI => {
            let body = handle
                .with_store(false, |store| {
                    let mut triples: Vec<Triple> = store
                        .collect_graph_quads(GraphKind::Ontology)
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .map(|q| Triple::new(q.subject, q.predicate, q.object))
                        .collect();
                    let vocab_triples = store
                        .collect_graph_quads(GraphKind::Vocabulary)
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .map(|q| Triple::new(q.subject, q.predicate, q.object));
                    triples.extend(vocab_triples);
                    serialize_canonical_turtle(&triples, &prefixes).map_err(|e| e.to_string())
                })
                .map_err(|e| ErrorData::internal_error(e, None))?;
            Ok(("text/turtle", body))
        }
        RESOURCE_SHAPES_URI => {
            handle.touch_activity();
            let root = handle.worktree_root();
            let shapes_dir = root.join(".grafr/shapes");
            let files = collect_all_shape_files(&shapes_dir)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            let mut all_triples = Vec::new();
            for path in files {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let raw = fs::read_to_string(&path)
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                let parsed = parse_canonical_turtle(&raw, &rel)
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                all_triples.extend(parsed);
            }
            let body = serialize_canonical_turtle(&all_triples, &prefixes)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            Ok(("text/turtle", body))
        }
        RESOURCE_PLAN_URI => {
            let body = handle
                .with_store(false, |store| {
                    let quads = store
                        .collect_graph_quads(GraphKind::Desired)
                        .map_err(|e| e.to_string())?;
                    serialize_canonical_trig(&quads, &prefixes).map_err(|e| e.to_string())
                })
                .map_err(|e| ErrorData::internal_error(e, None))?;
            Ok(("application/trig", body))
        }
        RESOURCE_PLAN_DRAFT_URI => {
            handle.touch_activity();
            let draft_path = plan_draft_path(handle.worktree_root());
            let body = if draft_path.is_file() {
                let raw = fs::read_to_string(&draft_path)
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                if raw.trim().is_empty() {
                    "# No pending Change Plan draft in .grafr/plan-draft.trig.\n".to_string()
                } else {
                    raw
                }
            } else {
                "# No pending Change Plan draft in .grafr/plan-draft.trig.\n".to_string()
            };
            Ok(("application/trig", body))
        }
        other => Err(ErrorData::resource_not_found(
            format!("unknown Grafr MCP resource URI '{other}'"),
            None,
        )),
    }
}

fn run_in_process_verification(
    handle: &DaemonHandle,
    args: VerifyChangesArgs,
) -> Result<VerificationReport, String> {
    if let Some(requested) = args.baseline.as_deref().map(str::trim)
        && !requested.is_empty()
        && requested != "HEAD"
    {
        return Err(format!(
            "verify_changes locks Stage 1 Governance baseline to \"HEAD\"; non-HEAD baseline '{requested}' is forbidden"
        ));
    }

    let mode = match args
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => VerificationMode::Full,
        Some(raw) if raw.eq_ignore_ascii_case("full") => VerificationMode::Full,
        Some(raw) if raw.eq_ignore_ascii_case("affected") => VerificationMode::Affected,
        Some(raw) if raw.eq_ignore_ascii_case("fast") => VerificationMode::Fast,
        Some(other) => {
            return Err(format!(
                "invalid verification mode '{other}'; expected \"fast\", \"affected\", or \"full\""
            ));
        }
    };

    let root = handle.worktree_root().to_path_buf();
    let options = VerificationOptions {
        baseline: "HEAD".to_string(),
        // External MCP coding agents may NEVER override Governance Artifact tamper detection.
        allow_governance_edits: false,
        include_heuristic: args.include_heuristic,
        ci: false,
        extra_actual_ttl: None,
        mode,
        require_bindings: false,
    };

    let indexer = Arc::clone(handle.indexer());
    let report = handle.with_store(false, |store| {
        let backend = VerifyBackend::Store {
            store,
            indexer: indexer.as_ref(),
        };
        verify_worktree_with_backend(&root, &backend, &options).map_err(|e| e.to_string())
    })?;

    cache_and_broadcast_verification(handle, &report);
    Ok(report)
}

struct FiveGraphSnapshot {
    ontology: Vec<Triple>,
    vocab: Vec<Triple>,
    semantic: Vec<Triple>,
    actual: Vec<Triple>,
    desired: Vec<Triple>,
}

fn collect_five_graphs(handle: &DaemonHandle) -> Result<FiveGraphSnapshot, String> {
    let root = handle.worktree_root().to_path_buf();
    let indexer = Arc::clone(handle.indexer());
    handle.with_store(false, |store| {
        collect_five_graphs_from_store(&root, store, indexer.as_ref())
    })
}

fn collect_five_graphs_from_store(
    root: &std::path::Path,
    store: &GrafrStore,
    indexer: &dyn grafr_core::daemon::server::WorktreeIndexer,
) -> Result<FiveGraphSnapshot, String> {
    store
        .reload_canonical_graphs()
        .map_err(|err| err.to_string())?;
    indexer.index_worktree(root, store)?;
    Ok(FiveGraphSnapshot {
        ontology: collect_triples(store, GraphKind::Ontology)?,
        vocab: collect_triples(store, GraphKind::Vocabulary)?,
        semantic: collect_triples(store, GraphKind::Semantic)?,
        actual: collect_triples(store, GraphKind::Actual)?,
        desired: collect_triples(store, GraphKind::Desired)?,
    })
}

fn build_candidate_plan_triples(
    ops: &CandidatePlanOperationsInput,
    actual_triples: &[Triple],
) -> Result<(Vec<String>, Vec<Triple>), String> {
    let mut op_iris: Vec<String> = Vec::new();
    let mut triples: Vec<Triple> = Vec::new();

    for spec in &ops.require_entities {
        let (op_node, op_triples) = build_require_entity_triples(&RequireEntitySpec {
            operation_iri: spec.operation_iri.clone(),
            target_entity: spec.target_entity.clone(),
            entity_kind: spec.entity_kind.clone(),
            repo_path: spec.repo_path.clone(),
            qualified_name: spec.qualified_name.clone(),
            bound_concept: spec.bound_concept.clone(),
            required_roles: spec.required_roles.clone(),
            intent_prompt: spec.intent_prompt.clone(),
            require_semantic_binding: spec
                .require_semantic_binding
                .or(ops.require_semantic_binding),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.require_relations {
        let (op_node, op_triples) = build_relation_operation_triples(
            grafr_verify::plan::PlanOperationKind::RequireRelation,
            spec.operation_iri.as_deref(),
            &spec.source,
            &spec.target,
            spec.relation_kind.as_deref(),
            spec.intent_prompt.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.forbid_relations {
        let (op_node, op_triples) = build_relation_operation_triples(
            grafr_verify::plan::PlanOperationKind::ForbidRelation,
            spec.operation_iri.as_deref(),
            &spec.source,
            &spec.target,
            spec.relation_kind.as_deref(),
            spec.intent_prompt.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.require_contracts {
        let (op_node, op_triples) = build_require_contract_triples(&RequireContractSpec {
            operation_iri: spec.operation_iri.clone(),
            target_entity: spec.target_entity.clone(),
            contract_key: spec.contract_key.clone(),
            polarity: spec.polarity.clone(),
            intent_prompt: spec.intent_prompt.clone(),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.forbid_entities {
        let (op_node, op_triples) = build_forbid_entity_triples(&ForbidEntitySpec {
            operation_iri: spec.operation_iri.clone(),
            target: spec.target.clone(),
            intent_prompt: spec.intent_prompt.clone(),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.freeze_interfaces {
        let (op_node, op_triples) = build_freeze_interface_triples(
            &FreezeInterfaceSpec {
                operation_iri: spec.operation_iri.clone(),
                target_entity: spec.target_entity.clone(),
                expected_fingerprint: spec.expected_fingerprint.clone(),
                intent_prompt: spec.intent_prompt.clone(),
            },
            Some(actual_triples),
        )
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    let mut all_fences = Vec::new();
    if let Some(ref single) = ops.scope_fence {
        all_fences.push(single);
    }
    all_fences.extend(ops.scope_fences.iter());
    for spec in all_fences {
        let (op_node, op_triples) = build_scope_fence_triples(&ScopeFenceSpec {
            operation_iri: spec.operation_iri.clone(),
            allowed_prefixes: spec.allowed_prefixes.clone(),
            frozen_prefixes: spec.frozen_prefixes.clone(),
            intent_prompt: spec.intent_prompt.clone(),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.intent_specs {
        let (op_node, op_triples) = build_intent_spec_triples(&IntentSpecInput {
            operation_iri: spec.operation_iri.clone(),
            target_entity: spec.target_entity.clone(),
            bound_concept: spec.bound_concept.clone(),
            intent_prompt: spec.intent_prompt.clone(),
            required_test_target: spec.required_test_target.clone(),
            required_test_command: spec.required_test_command.clone(),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    for spec in &ops.require_tests {
        let (op_node, op_triples) = build_require_test_triples(&RequireTestSpec {
            operation_iri: spec.operation_iri.clone(),
            target: spec.target.clone(),
            command: spec.command.clone(),
            linked_intent: spec.linked_intent.clone(),
            intent_prompt: spec.intent_prompt.clone(),
        })
        .map_err(|e| e.to_string())?;
        op_iris.push(op_node.as_str().to_string());
        triples.extend(op_triples);
    }

    if ops.require_semantic_binding == Some(true)
        && ops.require_entities.is_empty()
        && let Some(first_op) = op_iris.first()
        && let Ok(op_node) = NamedNode::new(first_op)
    {
        triples.push(Triple::new(
            op_node,
            gr_node("requireSemanticBinding"),
            Literal::from(true),
        ));
    }

    triples.sort_by(cmp_triples);
    triples.dedup();
    Ok((op_iris, triples))
}

fn run_propose_change_plan(
    handle: &DaemonHandle,
    args: ProposeChangePlanArgs,
    agent_node: NamedNode,
) -> Result<ProposeChangePlanReport, String> {
    let root = handle.worktree_root().to_path_buf();
    let graphs = collect_five_graphs(handle)?;
    let ops = CandidatePlanOperationsInput {
        require_entities: args.require_entities,
        require_relations: args.require_relations,
        forbid_relations: args.forbid_relations,
        require_contracts: args.require_contracts,
        forbid_entities: args.forbid_entities,
        freeze_interfaces: args.freeze_interfaces,
        scope_fence: args.scope_fence,
        scope_fences: args.scope_fences,
        intent_specs: args.intent_specs,
        require_tests: args.require_tests,
        require_semantic_binding: args.require_semantic_binding,
    };

    let (operation_iris, draft_triples) = build_candidate_plan_triples(&ops, &graphs.actual)?;
    let draft_quad_count = write_plan_draft(
        &root,
        PlanActor::ExternalAgent,
        &draft_triples,
        Some(&agent_node),
    )
    .map_err(|e| e.to_string())?;

    let (_, _, persisted_triples) = read_plan_draft_triples(&root).map_err(|e| e.to_string())?;
    let simulation = run_plan_simulation(
        &root,
        &graphs.ontology,
        &graphs.vocab,
        &graphs.semantic,
        &graphs.actual,
        &persisted_triples,
        args.include_heuristic,
    )
    .map_err(|e| e.to_string())?;

    let operation_count = operation_iris.len();
    let summary = args
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let report = ProposeChangePlanReport {
        draft_path: ".grafr/plan-draft.trig".to_string(),
        agent_id: agent_node.as_str().to_string(),
        summary,
        operation_iris,
        operation_count,
        draft_quad_count,
        approval_required: true,
        approval_notice: "Change Plan draft staged to .grafr/plan-draft.trig with W3C PROV-O attribution. Human approval via `grafr plan approve` or Studio UI is required before promoting to .grafr/desired.trig; external agents cannot self-approve or modify .grafr/desired.trig.".to_string(),
        simulation,
    };

    handle.broadcast_event(
        "plan_draft_updated",
        serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({})),
    );

    Ok(report)
}

fn run_simulate_change_plan(
    handle: &DaemonHandle,
    args: SimulateChangePlanArgs,
) -> Result<PlanSimulationReport, String> {
    let source = match args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => "draft",
        Some(s) if s.eq_ignore_ascii_case("draft") => "draft",
        Some(s) if s.eq_ignore_ascii_case("active") => "active",
        Some(other) => {
            return Err(format!(
                "invalid simulate_change_plan source '{other}'; expected \"draft\" or \"active\""
            ));
        }
    };

    let root = handle.worktree_root().to_path_buf();
    let graphs = collect_five_graphs(handle)?;

    let candidate_desired = if let Some(ref ops) = args.candidate_operations {
        let (op_iris, built) = build_candidate_plan_triples(ops, &graphs.actual)?;
        if op_iris.is_empty() {
            return Err(
                "candidate_operations must contain at least one ChangeOperation".to_string(),
            );
        }
        built
    } else if source == "draft" {
        let (has_draft, _, draft_triples) =
            read_plan_draft_triples(&root).map_err(|e| e.to_string())?;
        if !has_draft {
            return Err("no active Change Plan draft found in .grafr/plan-draft.trig".to_string());
        }
        draft_triples
    } else {
        graphs.desired
    };

    run_plan_simulation(
        &root,
        &graphs.ontology,
        &graphs.vocab,
        &graphs.semantic,
        &graphs.actual,
        &candidate_desired,
        args.include_heuristic,
    )
    .map_err(|e| e.to_string())
}

fn resolve_mcp_agent_iri(raw: Option<&str>) -> Result<NamedNode, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(NamedNode::new_unchecked(DEFAULT_MCP_AGENT_IRI));
    };
    if trimmed.contains("_:") {
        return Err(format!(
            "anonymous RDF blank identifier '{trimmed}' is forbidden for `agent_id`"
        ));
    }
    if trimmed.starts_with("urn:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return NamedNode::new(trimmed).map_err(|e| format!("invalid `agent_id` IRI: {e}"));
    }
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    NamedNode::new(format!(
        "urn:grafr:agent:mcp:{}",
        sanitized.trim_matches('-')
    ))
    .map_err(|e| format!("invalid `agent_id`: {e}"))
}

fn json_or_tool_error<T: serde::Serialize>(
    res: Result<T, String>,
) -> Result<CallToolResult, ErrorData> {
    match res {
        Ok(payload) => {
            let rendered = serde_json::to_string_pretty(&payload)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            Ok(CallToolResult::success(vec![ContentBlock::text(rendered)]))
        }
        Err(err_msg) => Ok(CallToolResult::error(vec![ContentBlock::text(err_msg)])),
    }
}

/// Builds an `axum::Router` mounting `StreamableHttpService` at `/mcp` backed by `handle`.
pub fn build_mcp_http_router(handle: DaemonHandle) -> Router {
    let mcp_config = StreamableHttpServerConfig::default().with_legacy_session_mode(false);
    let mcp_service = StreamableHttpService::new(
        move || Ok(GrafrMcpServer::new(handle.clone())),
        Arc::new(LocalSessionManager::default()),
        mcp_config,
    );
    Router::new().nest_service("/mcp", mcp_service)
}

/// Serves an upgraded `.grafr/daemon.sock` Unix stream directly as a `GrafrMcpServer` session.
pub async fn serve_mcp_stream(
    handle: DaemonHandle,
    reader: BoxedAsyncRead,
    writer: BoxedAsyncWrite,
) {
    let server = GrafrMcpServer::new(handle);
    if let Ok(running) = server.serve((reader, writer)).await {
        let _ = running.waiting().await;
    }
}

/// Constructs the `McpStdioHandler` closure wired into `DaemonServerOptions`.
pub fn make_mcp_stdio_handler() -> McpStdioHandler {
    Arc::new(|handle, reader, writer| Box::pin(serve_mcp_stream(handle, reader, writer)))
}

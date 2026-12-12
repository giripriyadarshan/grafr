//! `rmcp 3.13.0` MCP server implementation exposing Grafr's 3 architectural resources
//! and 7 Reconciliation, semantic context, SPARQL, and verification tools over both
//! `.grafr/daemon.sock` (`grafr mcp` `stdio`) and `/mcp` Streamable HTTP.

use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;

use axum::Router;
use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
use grafr_core::daemon::protocol::CachedVerificationSummary;
use grafr_core::daemon::server::{BoxedAsyncRead, BoxedAsyncWrite, DaemonHandle, McpStdioHandler};
use grafr_core::iri::{GraphKind, canonical_prefixes};
use grafr_core::rdf::{
    parse_canonical_turtle, serialize_canonical_trig, serialize_canonical_turtle,
};
use grafr_core::store::SparqlOutputFormat;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::enrich::propose_inferred_annotations;
use grafr_verify::VerifyBackend;
use grafr_verify::behavioral::evaluate_behavioral_gate;
use grafr_verify::governance::evaluate_governance_integrity;
use grafr_verify::plan::{PlanBackend, bind_change_operation as bind_plan_operation};
use grafr_verify::report::{VerificationOptions, VerificationReport};
use grafr_verify::shacl_gate::{execute_prepared_semantic_gate, prepare_semantic_gate_inputs};
use grafr_verify::skipped_report_on_governance_failure;
use oxrdf::{NamedNode, Triple};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{
        CallToolResult, ContentBlock, ListResourcesResult, PaginatedRequestParams,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::Deserialize;

use crate::context::{
    collect_all_shape_files, get_reconciliation_plan_in_store, get_semantic_context_in_store,
    list_domain_concepts_in_store,
};

pub const RESOURCE_ONTOLOGY_URI: &str = "grafr://ontology";
pub const RESOURCE_SHAPES_URI: &str = "grafr://shapes";
pub const RESOURCE_PLAN_URI: &str = "grafr://plan";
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
    /// Git revision baseline for Stage 1 Governance Artifact tamper detection (defaults to `"HEAD"`)
    #[serde(default)]
    pub baseline: Option<String>,
    /// Include Heuristic Structural Relations during Stage 2 Semantic Gate evaluation (defaults to false)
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
        description = "Fetch the k-hop architectural neighborhood of a DomainConcept IRI/slug, CodeEntity/Module IRI, or repository-relative path, including signatures, ArchitecturalRoles, Resolved relations, cross-language ContractLinks (gr:communicatesVia), inbound callers, and SemanticBindings with drift status"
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
                get_semantic_context_in_store(
                    store,
                    &args.target,
                    args.hops,
                    args.include_heuristic,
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
                let out =
                    propose_inferred_annotations(&root, &backend, &concepts, &bindings, &agent_node)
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
        description = "Execute the full Three-Stage Verification Oracle (Stage 1: Governance Artifact integrity check allowing gr:realizedBy; Stage 2: incremental two-pass extraction + Tier-2 materialization + Semantic Gate [Change Plan convergence + SHACL Architectural Invariants over Resolved relations]; Stage 3: trusted Behavioral Gate)"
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
                    let quads = store
                        .collect_graph_quads(GraphKind::Ontology)
                        .map_err(|e| e.to_string())?;
                    let triples: Vec<Triple> = quads
                        .into_iter()
                        .map(|q| Triple::new(q.subject, q.predicate, q.object))
                        .collect();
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
    let root = handle.worktree_root().to_path_buf();
    let baseline = args
        .baseline
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD")
        .to_string();

    let options = VerificationOptions {
        baseline,
        // External MCP coding agents may NEVER override Governance Artifact tamper detection.
        allow_governance_edits: false,
        include_heuristic: args.include_heuristic,
        ci: false,
        extra_actual_ttl: None,
    };

    let governance =
        evaluate_governance_integrity(&root, &options.baseline, false).map_err(|e| e.to_string())?;
    if !governance.passed {
        let report = skipped_report_on_governance_failure(root, &options, governance);
        cache_and_broadcast_verification(handle, &report);
        return Ok(report);
    }

    // Acquire store lock only to reload/index and extract Stage 2 snapshot, releasing it before
    // CPU-bound SHACL validation and Stage 3 Behavioral Gate shell commands execute.
    let indexer = Arc::clone(handle.indexer());
    let prepared = handle.with_store(false, |store| {
        let backend = VerifyBackend::Store {
            store,
            indexer: indexer.as_ref(),
        };
        prepare_semantic_gate_inputs(&root, &backend, options.include_heuristic, None)
            .map_err(|e| e.to_string())
    })?;

    let semantic_gate = execute_prepared_semantic_gate(prepared).map_err(|e| e.to_string())?;
    let behavioral_gate = evaluate_behavioral_gate(&root).map_err(|e| e.to_string())?;
    let passed = governance.passed && semantic_gate.passed && behavioral_gate.passed;

    let report = VerificationReport {
        passed,
        worktree: root,
        baseline: options.baseline,
        include_heuristic: options.include_heuristic,
        governance,
        semantic_gate,
        behavioral_gate,
    };
    cache_and_broadcast_verification(handle, &report);
    Ok(report)
}

fn cache_and_broadcast_verification(handle: &DaemonHandle, report: &VerificationReport) {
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
    NamedNode::new(format!("urn:grafr:agent:mcp:{}", sanitized.trim_matches('-')))
        .map_err(|e| format!("invalid `agent_id`: {e}"))
}

fn json_or_tool_error<T: serde::Serialize>(res: Result<T, String>) -> Result<CallToolResult, ErrorData> {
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
    let mcp_config = StreamableHttpServerConfig::default();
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

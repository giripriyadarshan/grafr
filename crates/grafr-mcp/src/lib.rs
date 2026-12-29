//! MCP Control Plane (`stdio` proxy & `/mcp` Streamable HTTP) and architectural
//! neighborhood / Reconciliation plan query engine for Grafr.

pub mod analysis;
pub mod context;
pub mod server;

pub use analysis::{
    ArchitectureDiffReport, ArchitectureDiffSummary, ArchitectureSearchMatch,
    ArchitectureSearchReport, DiffEdgeSummary, DiffEntitySummary, DriftedBindingSummary,
    FlowTraceEdge, FlowTraceNode, FlowTraceStep, ImpactAnalysisReport, ImpactCapabilitySummary,
    ImpactEntitySummary, ImpactModuleSummary, InterfaceChangedEntitySummary, TraceFlowReport,
    analyze_impact_in_store, get_architecture_diff_in_store, search_architecture_in_store,
    trace_flow_in_store,
};
pub use server::{
    DEFAULT_MCP_AGENT_IRI, GrafrMcpServer, RESOURCE_ONTOLOGY_URI, RESOURCE_PLAN_DRAFT_URI,
    RESOURCE_PLAN_URI, RESOURCE_SHAPES_URI, build_mcp_http_router, make_mcp_stdio_handler,
    serve_mcp_stream,
};

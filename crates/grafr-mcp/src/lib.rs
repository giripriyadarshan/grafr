//! MCP Control Plane (`stdio` proxy & `/mcp` Streamable HTTP) and architectural
//! neighborhood / Reconciliation plan query engine for Grafr.

pub mod context;
pub mod server;

pub use server::{
    DEFAULT_MCP_AGENT_IRI, GrafrMcpServer, RESOURCE_ONTOLOGY_URI, RESOURCE_PLAN_URI,
    RESOURCE_SHAPES_URI, build_mcp_http_router, make_mcp_stdio_handler, serve_mcp_stream,
};

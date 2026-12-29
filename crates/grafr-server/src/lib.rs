//! Authenticated loopback REST (`/api/v1`), WebSocket (`/api/v1/events`),
//! Streamable HTTP MCP (`/mcp`), and embedded Visual Graph Studio SPA router.

pub mod auth;
pub mod brief;
pub mod events;
pub mod explore;
pub mod export;
pub mod export_docs;
pub mod graph;
pub mod mutations;
pub mod neighborhood;
pub mod spa;
pub mod sparql;

use std::sync::Arc;

use axum::{
    Router,
    routing::{get, post},
};
use grafr_core::adapters::{LlmProvider, SecretStore};
use grafr_core::daemon::server::{DaemonHandle, HttpRouterFactory};
use grafr_mcp::build_mcp_http_router;
use grafr_semantic::secrets::EnvAndKeyringSecretStore;

/// External-world adapter seams (`LlmProvider` and `SecretStore`) injected into
/// `grafr-server` handlers. Production daemons use OS env/keyring credentials;
/// Control-Plane integration tests can inject offline `FakeLlmProvider` and `InMemorySecretStore`.
#[derive(Clone)]
pub struct ServerAdapters {
    pub llm_provider: Option<Arc<dyn LlmProvider>>,
    pub secret_store: Arc<dyn SecretStore>,
}

impl Default for ServerAdapters {
    fn default() -> Self {
        Self {
            llm_provider: None,
            secret_store: Arc::new(EnvAndKeyringSecretStore::default_os()),
        }
    }
}

#[derive(Clone)]
pub struct ServerState {
    pub handle: DaemonHandle,
    pub adapters: ServerAdapters,
    pub snapshot_cache: Arc<graph::WorkspaceSnapshotCache>,
}

/// Builds the full `/api/v1`, `WS /api/v1/events`, `/mcp`, and Visual Graph Studio SPA router
/// with default production external-world adapters.
pub fn build_server_router(handle: DaemonHandle) -> Router {
    build_server_router_with_adapters(handle, ServerAdapters::default())
}

/// Builds the full `/api/v1`, `WS /api/v1/events`, `/mcp`, and Visual Graph Studio SPA router
/// with custom external-world adapters.
pub fn build_server_router_with_adapters(handle: DaemonHandle, adapters: ServerAdapters) -> Router {
    let mcp_router = build_mcp_http_router(handle.clone());
    let state = ServerState {
        handle,
        adapters,
        snapshot_cache: Arc::new(graph::WorkspaceSnapshotCache::new()),
    };

    Router::new()
        .route("/", get(spa::serve_root))
        .route("/index.html", get(spa::serve_root))
        .route("/assets/{*path}", get(spa::serve_asset))
        .route(
            "/api/v1/auth/session",
            post(auth::create_session)
                .get(auth::get_session)
                .delete(auth::delete_session),
        )
        .route("/api/v1/graph/hierarchy", get(graph::get_hierarchy))
        .route("/api/v1/graph/diff", get(explore::get_graph_diff))
        .route("/api/v1/graph/search", get(explore::search_graph))
        .route("/api/v1/graph/flow", get(explore::get_flow))
        .route("/api/v1/graph/impact", get(explore::get_impact))
        .route("/api/v1/graph/paths", get(explore::get_graph_paths))
        .route("/api/v1/graph/overview", get(explore::get_graph_overview))
        .route("/api/v1/entity/source", get(explore::get_entity_source))
        .route(
            "/api/v1/graph/neighborhood",
            get(explore::get_enriched_neighborhood),
        )
        .route("/api/v1/plan", get(mutations::get_plan))
        .route("/api/v1/plan/brief", get(brief::get_plan_brief))
        .route("/api/v1/plan/mutate", post(mutations::mutate_plan))
        .route("/api/v1/plan/draft", get(mutations::get_plan_draft))
        .route("/api/v1/plan/draft/approve", post(mutations::approve_draft))
        .route("/api/v1/plan/draft/discard", post(mutations::discard_draft))
        .route("/api/v1/plan/simulate", post(mutations::simulate_plan))
        .route("/api/v1/semantic/enrich", post(mutations::enrich_semantics))
        .route(
            "/api/v1/semantic/enrich/status",
            get(mutations::get_enrich_status),
        )
        .route("/api/v1/semantic/curate", post(mutations::curate_semantics))
        .route("/api/v1/shapes", get(mutations::get_shapes))
        .route("/api/v1/shapes/template", post(mutations::install_shape))
        .route("/api/v1/export/snapshot", get(export::get_export_snapshot))
        .route(
            "/api/v1/export/mermaid",
            get(export_docs::get_export_mermaid),
        )
        .route("/api/v1/export/svg", get(export_docs::get_export_svg))
        .route(
            "/api/v1/export/dossier",
            get(export_docs::get_export_dossier),
        )
        .route("/api/v1/verify/run", post(mutations::run_verify))
        .route("/api/v1/sparql", post(sparql::execute_sparql_workbench))
        .route("/api/v1/events", get(events::ws_events_handler))
        .fallback(spa::serve_spa_fallback)
        .with_state(state)
        .merge(mcp_router)
}

/// Constructs an `HttpRouterFactory` mounting `grafr-server` onto a `grafr-core` worktree daemon.
pub fn make_http_router_factory() -> HttpRouterFactory {
    Arc::new(build_server_router)
}

/// Constructs an `HttpRouterFactory` with custom injected `ServerAdapters` (for integration tests).
pub fn make_http_router_factory_with_adapters(adapters: ServerAdapters) -> HttpRouterFactory {
    Arc::new(move |handle| build_server_router_with_adapters(handle, adapters.clone()))
}

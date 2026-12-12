//! Pluggable Visual Graph Studio SPA asset serving (`/`, `/index.html`, `/assets/*`).
//!
//! Provides a clean static SPA fallback hook ready for Ticket 08's embedded Vite/React Flow
//! production bundle (`rust-embed` / `web/dist`), defaulting to a valid minimal HTML5
//! bootstrap shell when no custom SPA bundle is mounted.

use std::borrow::Cow;

use axum::{
    extract::{Path, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use crate::ServerState;

pub struct SpaAsset {
    pub bytes: Cow<'static, [u8]>,
    pub content_type: &'static str,
    pub immutable: bool,
}

/// Pluggable asset provider for the embedded Visual Graph Studio SPA.
pub trait SpaAssets: Send + Sync + 'static {
    fn get(&self, normalized_path: &str) -> Option<SpaAsset>;
}

const BOOTSTRAP_INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>Grafr Visual Graph Studio</title>
  </head>
  <body>
    <div id="root" data-grafr-studio="bootstrap">Grafr Visual Graph Studio</div>
  </body>
</html>
"#;

/// Default bootstrap SPA shell served at `/` and `/index.html` until an embedded Vite
/// bundle (`web/dist`) is provided.
#[derive(Debug, Default, Clone, Copy)]
pub struct BootstrapSpaAssets;

impl SpaAssets for BootstrapSpaAssets {
    fn get(&self, normalized_path: &str) -> Option<SpaAsset> {
        match normalized_path {
            "" | "index.html" => Some(SpaAsset {
                bytes: Cow::Borrowed(BOOTSTRAP_INDEX_HTML.as_bytes()),
                content_type: "text/html; charset=utf-8",
                immutable: false,
            }),
            _ => None,
        }
    }
}

pub async fn serve_root(State(state): State<ServerState>) -> Response {
    render_spa_path(&state, "index.html", false)
}

pub async fn serve_asset(
    State(state): State<ServerState>,
    Path(rel_path): Path<String>,
) -> Response {
    let asset_path = format!("assets/{}", rel_path.trim_start_matches('/'));
    render_spa_path(&state, &asset_path, true)
}

pub async fn serve_spa_fallback(State(state): State<ServerState>, uri: Uri) -> Response {
    let raw_path = uri.path();
    if raw_path == "/api"
        || raw_path.starts_with("/api/")
        || raw_path == "/mcp"
        || raw_path.starts_with("/mcp/")
    {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"not_found"}"#,
        )
            .into_response();
    }

    let trimmed = raw_path.trim_start_matches('/');
    if let Some(asset) = state.adapters.spa_assets.get(trimmed) {
        return asset_into_response(asset);
    }

    // Asset paths with explicit file extensions return 404 rather than masking broken bundle URLs,
    // whereas extensionless client-side SPA routes fall back to `index.html`.
    let last_segment = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if last_segment.contains('.') && trimmed != "index.html" {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }

    render_spa_path(&state, "index.html", false)
}

fn render_spa_path(state: &ServerState, path: &str, strict_not_found: bool) -> Response {
    if let Some(asset) = state.adapters.spa_assets.get(path) {
        return asset_into_response(asset);
    }
    if !strict_not_found
        && let Some(index) = state.adapters.spa_assets.get("index.html")
    {
        return asset_into_response(index);
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn asset_into_response(asset: SpaAsset) -> Response {
    let cache_control = if asset.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, asset.content_type),
            (header::CACHE_CONTROL, cache_control),
        ],
        asset.bytes.into_owned(),
    )
        .into_response()
}

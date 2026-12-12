//! Pluggable Visual Graph Studio SPA asset serving (`/`, `/index.html`, `/assets/*`).
//!
//! Embeds the production Vite/React Flow/ELK.js bundle (`web/dist`) directly into the native
//! binary via `rust-embed` (`EmbeddedStudioAssets`), while retaining `BootstrapSpaAssets` for
//! lightweight synthetic tests if needed.

use std::borrow::Cow;

use axum::{
    extract::{Path, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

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

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct RawEmbeddedStudioAssets;

/// Production Visual Graph Studio SPA bundle compiled from `web/dist` at build time.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmbeddedStudioAssets;

impl SpaAssets for EmbeddedStudioAssets {
    fn get(&self, normalized_path: &str) -> Option<SpaAsset> {
        let trimmed = normalized_path.trim_start_matches('/');
        let lookup = if trimmed.is_empty() {
            "index.html"
        } else {
            trimmed
        };
        let embedded = RawEmbeddedStudioAssets::get(lookup)?;
        Some(SpaAsset {
            bytes: embedded.data,
            content_type: content_type_for_path(lookup),
            immutable: lookup.starts_with("assets/"),
        })
    }
}

fn content_type_for_path(path: &str) -> &'static str {
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json; charset=utf-8",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "webp" => "image/webp",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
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

/// Minimal HTML5 bootstrap shell kept available as a lightweight `SpaAssets` test adapter.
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

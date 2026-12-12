//! Embedded Visual Graph Studio SPA asset serving (`/`, `/index.html`, `/assets/*`).
//!
//! Embeds the production Vite/React Flow/ELK.js bundle (`web/dist`) directly into the native
//! binary via `rust-embed`.

use std::borrow::Cow;

use axum::{
    extract::Path,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

pub struct SpaAsset {
    pub bytes: Cow<'static, [u8]>,
    pub content_type: &'static str,
    pub immutable: bool,
}

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct RawEmbeddedStudioAssets;

pub fn get_embedded_spa_asset(normalized_path: &str) -> Option<SpaAsset> {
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

pub async fn serve_root() -> Response {
    render_spa_path("index.html", false)
}

pub async fn serve_asset(Path(rel_path): Path<String>) -> Response {
    let asset_path = format!("assets/{}", rel_path.trim_start_matches('/'));
    render_spa_path(&asset_path, true)
}

pub async fn serve_spa_fallback(uri: Uri) -> Response {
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
    if let Some(asset) = get_embedded_spa_asset(trimmed) {
        return asset_into_response(asset);
    }

    // Asset paths with explicit file extensions return 404 rather than masking broken bundle URLs,
    // whereas extensionless client-side SPA routes fall back to `index.html`.
    let last_segment = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if last_segment.contains('.') && trimmed != "index.html" {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }

    render_spa_path("index.html", false)
}

fn render_spa_path(path: &str, strict_not_found: bool) -> Response {
    if let Some(asset) = get_embedded_spa_asset(path) {
        return asset_into_response(asset);
    }
    if !strict_not_found
        && let Some(index) = get_embedded_spa_asset("index.html")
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

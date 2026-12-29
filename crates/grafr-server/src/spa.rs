//! Embedded Visual Graph Studio SPA asset serving (`/`, `/index.html`, `/assets/*`).
//!
//! Embeds the production Vite/React Flow/ELK.js bundle (`web/dist` or staged `web-dist`)
//! directly into the native binary at compile time via `build.rs`.

use std::borrow::Cow;
#[cfg(debug_assertions)]
use std::sync::OnceLock;

use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use grafr_kernel::http_guard::is_control_plane_path;

include!(concat!(env!("OUT_DIR"), "/embedded_studio.rs"));

pub struct SpaAsset {
    pub bytes: Cow<'static, [u8]>,
    pub content_type: &'static str,
    pub immutable: bool,
}

pub fn iter_embedded_spa_assets() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    EMBEDDED_STUDIO_ASSETS.iter().copied()
}

pub fn get_embedded_spa_asset(normalized_path: &str) -> Option<SpaAsset> {
    let trimmed = normalized_path.trim_start_matches('/');
    let lookup = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };
    let bytes = lookup_embedded_studio_asset(lookup)?;
    Some(SpaAsset {
        bytes: Cow::Borrowed(bytes),
        content_type: content_type_for_path(lookup),
        immutable: lookup.starts_with("assets/"),
    })
}

fn content_type_for_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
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

pub async fn serve_root(
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] uri: Uri,
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] headers: HeaderMap,
) -> Response {
    #[cfg(debug_assertions)]
    if let Some(base) = vite_dev_base_url() {
        return proxy_to_vite(&base, &uri, &headers).await;
    }

    render_spa_path("index.html", false)
}

pub async fn serve_asset(
    Path(rel_path): Path<String>,
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] uri: Uri,
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] headers: HeaderMap,
) -> Response {
    #[cfg(debug_assertions)]
    if let Some(base) = vite_dev_base_url() {
        return proxy_to_vite(&base, &uri, &headers).await;
    }

    let asset_path = format!("assets/{}", rel_path.trim_start_matches('/'));
    render_spa_path(&asset_path, true)
}

pub async fn serve_spa_fallback(
    uri: Uri,
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] headers: HeaderMap,
) -> Response {
    let raw_path = uri.path();
    if is_control_plane_path(raw_path) {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"not_found"}"#,
        )
            .into_response();
    }

    #[cfg(debug_assertions)]
    if let Some(base) = vite_dev_base_url() {
        return proxy_to_vite(&base, &uri, &headers).await;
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

#[cfg(debug_assertions)]
fn vite_dev_base_url() -> Option<String> {
    let raw = std::env::var("GRAFR_VITE_DEV_URL").ok()?;
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[cfg(debug_assertions)]
async fn proxy_to_vite(base_url: &str, uri: &Uri, req_headers: &HeaderMap) -> Response {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(reqwest::Client::new);

    let path_and_query = uri.path_and_query().map_or("/", |pq| pq.as_str());
    let target_url = if path_and_query.starts_with('/') {
        format!("{base_url}{path_and_query}")
    } else {
        format!("{base_url}/{path_and_query}")
    };

    let mut req = client.get(&target_url);
    if let Some(accept) = req_headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
    {
        req = req.header(reqwest::header::ACCEPT, accept);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Vite dev server proxy error for {target_url}: {err}"),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out_headers = HeaderMap::new();
    for hdr_name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(val) = resp
            .headers()
            .get(hdr_name.as_str())
            .and_then(|v| axum::http::HeaderValue::from_bytes(v.as_bytes()).ok())
        {
            out_headers.insert(hdr_name, val);
        }
    }

    match resp.bytes().await {
        Ok(bytes) => (status, out_headers, bytes).into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            format!("Vite dev server response body error: {err}"),
        )
            .into_response(),
    }
}

fn render_spa_path(path: &str, strict_not_found: bool) -> Response {
    if let Some(asset) = get_embedded_spa_asset(path) {
        return asset_into_response(asset);
    }
    if !strict_not_found && let Some(index) = get_embedded_spa_asset("index.html") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use tokio::net::TcpListener;

    #[test]
    fn embedded_index_html_is_compiled_into_binary() {
        let index = get_embedded_spa_asset("index.html").expect("embedded index.html");
        assert_eq!(index.content_type, "text/html; charset=utf-8");
        assert!(!index.immutable);
        let html = std::str::from_utf8(&index.bytes).expect("index.html must be UTF-8");
        assert!(
            html.to_ascii_lowercase().contains("<html"),
            "expected embedded index.html to contain `<html`"
        );
        let assets: Vec<&str> = iter_embedded_spa_assets().map(|(k, _)| k).collect();
        assert!(assets.contains(&"index.html"));
        assert!(assets.iter().any(|k| k.starts_with("assets/")));
    }

    #[test]
    fn control_plane_paths_are_excluded_from_spa_and_dev_proxy() {
        assert!(is_control_plane_path("/api"));
        assert!(is_control_plane_path("/api/v1/graph/hierarchy"));
        assert!(is_control_plane_path("/mcp"));
        assert!(is_control_plane_path("/mcp/tools"));
        assert!(is_control_plane_path("/health"));
        assert!(is_control_plane_path("/health/live"));
        assert!(!is_control_plane_path("/"));
        assert!(!is_control_plane_path("/@vite/client"));
        assert!(!is_control_plane_path("/src/main.tsx"));
    }

    #[tokio::test]
    async fn serve_spa_fallback_returns_404_json_for_control_plane_paths() {
        let resp = serve_spa_fallback(Uri::from_static("/health/unknown"), HeaderMap::new()).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn proxy_to_vite_forwards_assets_and_preserves_headers() {
        let app = Router::new().route(
            "/@vite/client",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/javascript")],
                    "console.log('vite hmr');",
                )
            }),
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://127.0.0.1:{port}");
        let uri = Uri::from_static("/@vite/client?v=1");
        let resp = proxy_to_vite(&base, &uri, &HeaderMap::new()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/javascript")
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"console.log('vite hmr');");

        server.abort();
    }
}

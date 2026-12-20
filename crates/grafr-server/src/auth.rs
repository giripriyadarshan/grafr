//! Authenticated loopback session bootstrap (`/api/v1/auth/session`).
//!
//! Exchanges the `0600` per-worktree `.grafr/daemon.json` token (delivered from the
//! `#token=<token>` launch URL fragment or `Authorization: Bearer <token>`) into an
//! `HttpOnly; SameSite=Strict; Path=/` browser session cookie (`grafr_session`).
//!
//! `Secure` is intentionally omitted because the daemon binds strictly to `127.0.0.1:<port>`
//! over plain loopback HTTP (never exposed on a network interface) and enforces Kani-verified
//! loopback `Host`/`Origin` anti-DNS-rebinding guards (`grafr_kernel::http_guard`). Keeping
//! the cookie host-only without `Secure` preserves compatibility with Safari/WebKit and strict
//! RFC 6265 HTTP cookie jars on `http://127.0.0.1`.

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use grafr_core::daemon::server::{SESSION_COOKIE_NAME, is_request_authenticated};
use serde::{Deserialize, Serialize};

use crate::ServerState;

#[derive(Debug, Default, Deserialize)]
pub struct SessionBootstrapRequest {
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SessionStatusResponse {
    pub authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

pub async fn create_session(
    State(state): State<ServerState>,
    headers: HeaderMap,
    jar: CookieJar,
    body: Option<Json<SessionBootstrapRequest>>,
) -> Response {
    let handle = &state.handle;
    let body_token = body
        .and_then(|Json(b)| b.token)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let valid = match body_token {
        Some(ref candidate) => handle.verify_token(candidate),
        None => is_request_authenticated(handle, &headers),
    };

    if !valid {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer realm=\"grafr\"")],
            Json(serde_json::json!({ "error": "invalid or missing daemon session token" })),
        )
            .into_response();
    }

    // `Secure` intentionally omitted: loopback-only plain HTTP (`127.0.0.1:<port>`), protected by
    // host-only `HttpOnly; SameSite=Strict; Path=/`, `0600` token file, and Host/Origin guards.
    let cookie = Cookie::build((SESSION_COOKIE_NAME, handle.token().to_string()))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/")
        .build();

    let payload = SessionStatusResponse {
        authenticated: true,
        worktree: Some(handle.worktree_root().display().to_string()),
        port: Some(handle.port()),
        pid: Some(handle.pid()),
    };

    (StatusCode::OK, jar.add(cookie), Json(payload)).into_response()
}

pub async fn get_session(State(state): State<ServerState>) -> impl IntoResponse {
    let handle = &state.handle;
    Json(SessionStatusResponse {
        authenticated: true,
        worktree: Some(handle.worktree_root().display().to_string()),
        port: Some(handle.port()),
        pid: Some(handle.pid()),
    })
}

pub async fn delete_session(jar: CookieJar) -> impl IntoResponse {
    // `Secure` intentionally omitted to match `create_session` cookie attributes on loopback HTTP.
    let clear_cookie = Cookie::build((SESSION_COOKIE_NAME, ""))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/")
        .removal()
        .build();

    let payload = SessionStatusResponse {
        authenticated: false,
        worktree: None,
        port: None,
        pid: None,
    };

    (StatusCode::OK, jar.add(clear_cookie), Json(payload))
}

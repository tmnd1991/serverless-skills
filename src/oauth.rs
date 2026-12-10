//! OAuth discovery and a stateless pass-through to Entra for MCP clients.
//!
//! Clients such as Claude Code cannot log in to Entra directly: they send a
//! `resource` parameter that Entra rejects, and they do not discover Entra's
//! metadata. These routes advertise this server as the authorization server
//! and forward to Entra without `resource`. Nothing is stored.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::{entra::Entra, http::base_url};

/// Largest accepted `/oauth/token` request body.
const TOKEN_BODY_LIMIT: usize = 16 * 1024;

/// Protected Resource Metadata path for `/mcp` (RFC 9728).
const RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource/mcp";

pub(crate) fn routes(entra: Arc<Entra>) -> Router {
    Router::new()
        .route(RESOURCE_METADATA_PATH, get(protected_resource))
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .route("/oauth/authorize", get(authorize))
        .route(
            "/oauth/token",
            post(token).layer(DefaultBodyLimit::max(TOKEN_BODY_LIMIT)),
        )
        .with_state(entra)
}

/// Where a `401` on `/mcp` points the client.
pub(crate) fn resource_metadata_url(headers: &HeaderMap) -> String {
    format!("{}{RESOURCE_METADATA_PATH}", base_url(headers))
}

async fn protected_resource(State(entra): State<Arc<Entra>>, headers: HeaderMap) -> Json<Value> {
    let base = base_url(&headers);
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": scopes(&entra.config().scope),
        "bearer_methods_supported": ["header"],
    }))
}

async fn authorization_server(State(entra): State<Arc<Entra>>, headers: HeaderMap) -> Json<Value> {
    let base = base_url(&headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": scopes(&entra.config().scope),
    }))
}

async fn authorize(State(entra): State<Arc<Entra>>, RawQuery(query): RawQuery) -> Response {
    let query = strip_resource(query.as_deref().unwrap_or_default());
    let location = match query.as_str() {
        "" => entra.config().authorize_url.clone(),
        q => format!("{}?{q}", entra.config().authorize_url),
    };
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}

async fn token(State(entra): State<Arc<Entra>>, body: Bytes) -> Response {
    let form = strip_resource(&String::from_utf8_lossy(&body));
    let upstream = entra
        .http()
        .post(&entra.config().token_url)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await;
    let upstream = match upstream {
        Ok(resp) => resp,
        Err(e) => {
            tracing::warn!(error = %e, "token endpoint unreachable");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let status = upstream.status();
    let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
    let Ok(body) = upstream.bytes().await else {
        tracing::warn!(status = status.as_u16(), "token response unreadable");
        return StatusCode::BAD_GATEWAY.into_response();
    };
    tracing::info!(status = status.as_u16(), "token request forwarded");
    let mut response = (status, body).into_response();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

/// The configured scopes plus `offline_access`, which makes Entra issue a
/// refresh token, listed once.
fn scopes(configured: &str) -> Vec<&str> {
    let mut scopes: Vec<&str> = configured.split_whitespace().collect();
    if !scopes.contains(&"offline_access") {
        scopes.push("offline_access");
    }
    scopes
}

/// Drop every `resource` parameter from a query string or form body, keeping
/// the other pairs byte for byte and in order.
fn strip_resource(pairs: &str) -> String {
    pairs
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some("resource"))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_resource_keeps_other_pairs_in_order() {
        assert_eq!(
            strip_resource("a=1&resource=https%3A%2F%2Fx&b=%20&resource&c="),
            "a=1&b=%20&c="
        );
        assert_eq!(strip_resource("resource=x"), "");
        assert_eq!(strip_resource(""), "");
        assert_eq!(strip_resource("resources=x"), "resources=x");
    }

    #[test]
    fn scopes_add_offline_access_once() {
        assert_eq!(scopes("api://a/s"), ["api://a/s", "offline_access"]);
        assert_eq!(scopes("offline_access"), ["offline_access"]);
        assert_eq!(
            scopes("api://a/s offline_access"),
            ["api://a/s", "offline_access"]
        );
    }
}

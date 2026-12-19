//! OAuth discovery and a stateless pass-through to Entra for MCP clients.
//!
//! Clients such as Claude Code cannot log in to Entra directly: they send a
//! `resource` parameter that Entra rejects, and they do not discover Entra's
//! metadata. These routes advertise this server as the authorization server
//! and forward to Entra without `resource`. Nothing is stored.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, RawQuery, State},
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::{
    entra::Entra,
    http::{BaseUrl, PublicUrl, require_base_url},
};

/// Largest accepted `/oauth/token` request body.
const TOKEN_BODY_LIMIT: usize = 16 * 1024;

/// Grants an MCP login needs; `/oauth/token` rejects every other one.
const TOKEN_GRANTS: [&str; 2] = ["authorization_code", "refresh_token"];

/// Form fields `/oauth/token` forwards; it drops every other one.
const TOKEN_FIELDS: [&str; 7] = [
    "grant_type",
    "code",
    "code_verifier",
    "refresh_token",
    "client_id",
    "redirect_uri",
    "scope",
];

/// Protected Resource Metadata path for `/mcp` (RFC 9728).
const RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource/mcp";

pub(crate) fn routes(entra: Arc<Entra>, public: Arc<PublicUrl>) -> Router {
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
        // RFC 8414 puts the well-known segment before an issuer's path, which a gateway
        // stage prefix cannot serve. MCP clients then try this OIDC form under the issuer.
        .route(
            "/.well-known/openid-configuration",
            get(authorization_server),
        )
        // Covers only the routes above: the ones below build no URL of this server.
        .route_layer(middleware::from_fn_with_state(public, require_base_url))
        .route("/oauth/authorize", get(authorize))
        .route(
            "/oauth/token",
            post(token).layer(DefaultBodyLimit::max(TOKEN_BODY_LIMIT)),
        )
        .with_state(entra)
}

async fn protected_resource(
    State(entra): State<Arc<Entra>>,
    Extension(base): Extension<BaseUrl>,
) -> Json<Value> {
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base.to_string()],
        "scopes_supported": scopes(&entra.config().scope),
        "bearer_methods_supported": ["header"],
    }))
}

async fn authorization_server(
    State(entra): State<Arc<Entra>>,
    Extension(base): Extension<BaseUrl>,
) -> Json<Value> {
    Json(json!({
        "issuer": base.to_string(),
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": TOKEN_GRANTS,
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": scopes(&entra.config().scope),
        // Required by OIDC Discovery: the MCP SDK rejects `/.well-known/openid-configuration`
        // without them and falls back to `/authorize` at the origin. Entra signs the tokens.
        "jwks_uri": entra.config().jwks_url,
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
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
    let form = match token_form(&String::from_utf8_lossy(&body)) {
        Ok(form) => form,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
        }
    };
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

/// The form to forward to Entra, or the OAuth error code that rejects it.
/// Names and grant types are compared without percent-decoding, so an encoded
/// spelling is never accepted. Kept pairs stay byte for byte and in order.
fn token_form(body: &str) -> Result<String, &'static str> {
    let mut grant_seen = false;
    let mut kept = Vec::new();
    for pair in body.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if !TOKEN_FIELDS.contains(&name) {
            continue;
        }
        if name == "grant_type" {
            if !TOKEN_GRANTS.contains(&value) {
                return Err("unsupported_grant_type");
            }
            grant_seen = true;
        }
        kept.push(pair);
    }
    if grant_seen {
        Ok(kept.join("&"))
    } else {
        Err("invalid_request")
    }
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
    fn token_form_keeps_listed_pairs_in_order() {
        assert_eq!(
            token_form("code=%20&x=1&grant_type=authorization_code&&code_verifier"),
            Ok("code=%20&grant_type=authorization_code&code_verifier".to_owned())
        );
    }

    #[test]
    fn token_form_rejects_a_missing_or_unknown_grant() {
        assert_eq!(token_form("code=k"), Err("invalid_request"));
        assert_eq!(token_form("grant_type"), Err("unsupported_grant_type"));
        assert_eq!(
            token_form("grant_type=refresh_token&grant_type=password"),
            Err("unsupported_grant_type")
        );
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

//! Access control for `/mcp`: a static bearer token, or OAuth2 access tokens
//! (JWTs) from an authorization server such as Entra ID. In OAuth mode the
//! server is a resource server per the MCP authorization spec: it publishes
//! RFC 9728 protected resource metadata and points clients at it on 401.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::{sync::Mutex, time::Instant};

/// How `/mcp` requests are authenticated.
#[derive(Debug, Clone)]
pub enum Auth {
    /// A static shared secret.
    Bearer(String),
    /// JWT access tokens from an OAuth2 authorization server.
    OAuth(OAuthConfig),
}

#[derive(Debug, Clone)]
pub struct OAuthConfig {
    /// Expected `iss`; also advertised as the authorization server.
    pub issuer: String,
    pub jwks_url: String,
    /// Expected `aud`.
    pub audience: String,
    /// Scope the token's `scp` claim must contain.
    pub required_scope: String,
    /// Scopes clients should request, advertised in the metadata.
    pub scopes_supported: Vec<String>,
    /// `resource` in the metadata; defaults to `<scheme>://<host>/mcp`.
    pub resource: Option<String>,
}

impl OAuthConfig {
    /// Entra ID (v2 tokens) for app registration `client_id` in `tenant_id`,
    /// exposing the scope `api://<client_id>/mcp.access`.
    pub fn entra(tenant_id: &str, client_id: &str) -> Self {
        let base = format!("https://login.microsoftonline.com/{tenant_id}");
        Self {
            issuer: format!("{base}/v2.0"),
            jwks_url: format!("{base}/discovery/v2.0/keys"),
            audience: client_id.into(),
            required_scope: "mcp.access".into(),
            scopes_supported: vec![format!("api://{client_id}/mcp.access")],
            resource: None,
        }
    }
}

pub(crate) const METADATA_PATH: &str = "/.well-known/oauth-protected-resource";
/// Unknown `kid`s trigger a JWKS refetch at most this often.
const JWKS_MIN_REFETCH: Duration = Duration::from_secs(60);

pub(crate) enum Verifier {
    Static(Box<[u8]>),
    Jwt(Box<Jwt>),
}

impl Verifier {
    pub(crate) fn new(auth: Auth) -> anyhow::Result<Self> {
        Ok(match auth {
            Auth::Bearer(t) => {
                anyhow::ensure!(!t.is_empty(), "bearer token must not be empty");
                Self::Static(t.into_bytes().into())
            }
            Auth::OAuth(cfg) => Self::Jwt(Box::new(Jwt {
                cfg,
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .build()?,
                keys: Mutex::new((JwkSet { keys: vec![] }, None)),
            })),
        })
    }

    pub(crate) fn oauth(&self) -> Option<&OAuthConfig> {
        match self {
            Self::Jwt(j) => Some(&j.cfg),
            Self::Static(_) => None,
        }
    }
}

pub(crate) struct Jwt {
    cfg: OAuthConfig,
    http: reqwest::Client,
    /// Cached keys and when they were last fetched; empty until first use.
    keys: Mutex<(JwkSet, Option<Instant>)>,
}

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    scp: String,
}

impl Jwt {
    async fn verify(&self, token: &str) -> bool {
        let Some(kid) = decode_header(token).ok().and_then(|h| h.kid) else {
            return false;
        };
        let Some(key) = self.key(&kid).await else {
            return false;
        };
        // Pin the algorithm: never trust `alg` from the token header.
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[&self.cfg.audience]);
        validation.set_issuer(&[&self.cfg.issuer]);
        match decode::<Claims>(token, &key, &validation) {
            Ok(t) => t
                .claims
                .scp
                .split_whitespace()
                .any(|s| s == self.cfg.required_scope),
            Err(e) => {
                tracing::debug!(error = %e, "rejected access token");
                false
            }
        }
    }

    async fn key(&self, kid: &str) -> Option<DecodingKey> {
        let mut guard = self.keys.lock().await;
        let (keys, fetched) = &mut *guard;
        if keys.find(kid).is_none() && fetched.is_none_or(|t| t.elapsed() >= JWKS_MIN_REFETCH) {
            *fetched = Some(Instant::now());
            match self.fetch_jwks().await {
                Ok(fresh) => *keys = fresh,
                Err(e) => tracing::warn!(error = %e, url = %self.cfg.jwks_url, "JWKS fetch failed"),
            }
        }
        DecodingKey::from_jwk(keys.find(kid)?).ok()
    }

    async fn fetch_jwks(&self) -> reqwest::Result<JwkSet> {
        let resp = self.http.get(&self.cfg.jwks_url).send().await?;
        resp.error_for_status()?.json().await
    }
}

pub(crate) async fn require_auth(
    State(verifier): State<Arc<Verifier>>,
    req: Request,
    next: Next,
) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
        })
        .filter(|t| !t.is_empty());

    let ok = match (&*verifier, presented) {
        // `ct_eq` on slices of different length returns false without
        // leaking the position of the first differing byte.
        (Verifier::Static(token), Some(p)) => bool::from(p.as_bytes().ct_eq(token)),
        (Verifier::Jwt(jwt), Some(p)) => jwt.verify(p).await,
        (_, None) => false,
    };
    if ok {
        return next.run(req).await;
    }
    let challenge = match verifier.oauth() {
        Some(cfg) => format!(
            r#"Bearer resource_metadata="{}{METADATA_PATH}", scope="{}""#,
            base_url(req.headers()),
            cfg.scopes_supported.join(" ")
        ),
        None => "Bearer".into(),
    };
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
        "unauthorized",
    )
        .into_response()
}

/// RFC 9728 protected resource metadata.
pub(crate) async fn metadata(
    State(verifier): State<Arc<Verifier>>,
    headers: HeaderMap,
) -> Response {
    let Some(cfg) = verifier.oauth() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let resource = cfg
        .resource
        .clone()
        .unwrap_or_else(|| format!("{}/mcp", base_url(&headers)));
    Json(serde_json::json!({
        "resource": resource,
        "authorization_servers": [cfg.issuer],
        "scopes_supported": cfg.scopes_supported,
        "bearer_methods_supported": ["header"],
    }))
    .into_response()
}

/// Public base URL of this server. Lambda Function URLs set
/// `X-Forwarded-Proto: https`; plain local runs are http.
fn base_url(headers: &HeaderMap) -> String {
    let get = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let proto = get("x-forwarded-proto").unwrap_or("http");
    let host = get(header::HOST.as_str()).unwrap_or("localhost");
    format!("{proto}://{host}")
}

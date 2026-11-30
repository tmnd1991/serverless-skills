//! Authentication for `/mcp`: a static bearer token checked by the app, or
//! a platform in front of the app that authenticates requests itself.

use std::{fmt, sync::Arc};

use anyhow::Context;
use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use subtle::ConstantTimeEq;

/// A non-empty bearer token. `Debug` redacts it, so it never reaches the logs.
#[derive(Clone)]
pub struct BearerToken(Arc<[u8]>);

impl BearerToken {
    /// Accept `token` unless it is empty.
    pub fn new(token: String) -> anyhow::Result<Self> {
        anyhow::ensure!(!token.is_empty(), "bearer token must not be empty");
        Ok(Self(token.into_bytes().into()))
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken([REDACTED])")
    }
}

/// Who authenticates `/mcp` requests.
#[derive(Debug, Clone)]
pub enum Auth {
    /// The app requires `Authorization: Bearer <token>`.
    Bearer(BearerToken),
    /// A platform in front of the app (Azure App Service Authentication with
    /// Microsoft Entra ID) authenticates every request, so the app checks
    /// nothing. The platform owns the `Authorization` header.
    Platform,
}

impl Auth {
    /// Parse the `MCP_AUTH` and `MCP_BEARER_TOKEN` values. An unset or empty
    /// mode means `bearer`, which needs a non-empty token. `platform` refuses
    /// a token, so nobody believes the app still checks it.
    pub fn parse(mode: Option<&str>, token: Option<String>) -> anyhow::Result<Self> {
        let token = token.filter(|t| !t.is_empty());
        match mode.map(str::trim) {
            None | Some("" | "bearer") => {
                let token = token.context("MCP_BEARER_TOKEN must be set to a non-empty value")?;
                Ok(Self::Bearer(BearerToken::new(token)?))
            }
            Some("platform") => {
                anyhow::ensure!(
                    token.is_none(),
                    "MCP_AUTH=platform does not check MCP_BEARER_TOKEN: unset MCP_BEARER_TOKEN"
                );
                Ok(Self::Platform)
            }
            Some(other) => {
                anyhow::bail!("MCP_AUTH must be \"bearer\" or \"platform\", got {other:?}")
            }
        }
    }
}

/// Middleware: reject requests without `Authorization: Bearer <token>`.
pub(crate) async fn require_bearer(
    State(token): State<BearerToken>,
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
        });

    // `ct_eq` on slices of different length returns false without leaking
    // the position of the first differing byte.
    match presented {
        Some(p) if bool::from(p.as_bytes().ct_eq(&token.0)) => next.run(req).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "unauthorized",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_token_is_rejected() {
        assert!(BearerToken::new(String::new()).is_err());
    }

    #[test]
    fn debug_redacts_the_token() {
        let token = BearerToken::new("s3cret".into()).unwrap();
        assert_eq!(format!("{token:?}"), "BearerToken([REDACTED])");
    }

    #[test]
    fn bearer_mode_is_the_default_and_keeps_the_token() {
        for mode in [None, Some("bearer")] {
            let auth = Auth::parse(mode, Some("s3cret".into())).unwrap();
            let Auth::Bearer(token) = auth else {
                panic!("{mode:?} should select bearer mode");
            };
            assert_eq!(&*token.0, b"s3cret");
        }
    }

    #[test]
    fn bearer_mode_requires_a_token() {
        for (mode, token) in [(None, None), (Some("bearer"), None), (None, Some(""))] {
            let err = Auth::parse(mode, token.map(String::from)).unwrap_err();
            assert_eq!(
                err.to_string(),
                "MCP_BEARER_TOKEN must be set to a non-empty value"
            );
        }
    }

    #[test]
    fn platform_mode_needs_no_token() {
        for token in [None, Some(String::new())] {
            assert!(matches!(
                Auth::parse(Some("platform"), token),
                Ok(Auth::Platform)
            ));
        }
    }

    #[test]
    fn platform_mode_rejects_a_configured_token() {
        let err = Auth::parse(Some("platform"), Some("s3cret".into())).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("MCP_AUTH=platform"), "{msg}");
        assert!(msg.contains("MCP_BEARER_TOKEN"), "{msg}");
        assert!(!msg.contains("s3cret"), "token leaked: {msg}");
    }

    #[test]
    fn unknown_auth_mode_is_rejected() {
        let err = Auth::parse(Some("oauth"), Some("s3cret".into())).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("\"bearer\""), "{msg}");
        assert!(msg.contains("\"platform\""), "{msg}");
        assert!(msg.contains("\"oauth\""), "{msg}");
    }
}

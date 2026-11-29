//! Static bearer-token authentication for `/mcp`.

use std::{fmt, sync::Arc};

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
}

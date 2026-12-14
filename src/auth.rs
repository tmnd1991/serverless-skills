//! Authentication for `/mcp`: static bearer token, Entra ID access token, or both.

use std::{fmt, sync::Arc};

use axum::{
    Extension,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use subtle::ConstantTimeEq;

use crate::{
    entra::{Entra, EntraConfig, EntraUser, Verdict},
    http::BaseUrl,
    oauth,
};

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

/// How clients authenticate to `/mcp`. At least one mechanism is required.
#[derive(Debug, Clone)]
pub enum Auth {
    /// Static bearer token only.
    Static(BearerToken),
    /// Entra ID access tokens only.
    Entra(EntraConfig),
    /// Either a static bearer token or an Entra ID access token.
    Both {
        /// Static bearer token.
        token: BearerToken,
        /// Entra ID settings.
        entra: EntraConfig,
    },
}

/// Who passed [`require_auth`], stored in the request extensions.
#[derive(Debug, Clone)]
pub(crate) enum Caller {
    /// Presented the static bearer token.
    Static,
    /// Presented a valid Entra token.
    Entra(EntraUser),
}

/// [`Auth`] with the Entra validator built.
pub(crate) enum Gate {
    Static(BearerToken),
    Entra(Arc<Entra>),
    Both {
        token: BearerToken,
        entra: Arc<Entra>,
    },
}

impl Gate {
    pub(crate) fn new(auth: Auth) -> anyhow::Result<Self> {
        Ok(match auth {
            Auth::Static(token) => Self::Static(token),
            Auth::Entra(config) => Self::Entra(Arc::new(Entra::new(config)?)),
            Auth::Both { token, entra } => Self::Both {
                token,
                entra: Arc::new(Entra::new(entra)?),
            },
        })
    }

    fn token(&self) -> Option<&BearerToken> {
        match self {
            Self::Static(token) | Self::Both { token, .. } => Some(token),
            Self::Entra(_) => None,
        }
    }

    pub(crate) fn entra(&self) -> Option<&Arc<Entra>> {
        match self {
            Self::Entra(entra) | Self::Both { entra, .. } => Some(entra),
            Self::Static(_) => None,
        }
    }
}

/// Middleware: accept the static token, else a valid Entra token with the role.
pub(crate) async fn require_auth(
    State(gate): State<Arc<Gate>>,
    Extension(base): Extension<BaseUrl>,
    mut req: Request,
    next: Next,
) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| rest.trim().to_owned())
        });

    // `ct_eq` on slices of different length returns false without leaking
    // the position of the first differing byte.
    if let (Some(p), Some(token)) = (&presented, gate.token())
        && bool::from(p.as_bytes().ct_eq(&token.0))
    {
        req.extensions_mut().insert(Caller::Static);
        return next.run(req).await;
    }
    let Some(entra) = gate.entra() else {
        return challenge(StatusCode::UNAUTHORIZED, HeaderValue::from_static("Bearer"));
    };
    let Some(p) = presented else {
        return unauthorized(&base);
    };
    match entra.verify(&p).await {
        Verdict::Valid(user) => {
            req.extensions_mut().insert(Caller::Entra(user));
            next.run(req).await
        }
        Verdict::MissingRole => challenge(
            StatusCode::FORBIDDEN,
            HeaderValue::from_static("Bearer error=\"insufficient_scope\""),
        ),
        Verdict::Invalid => unauthorized(&base),
        Verdict::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// `401` that points Entra clients to the Protected Resource Metadata.
fn unauthorized(base: &BaseUrl) -> Response {
    let url = oauth::resource_metadata_url(base);
    let value = HeaderValue::try_from(format!("Bearer resource_metadata=\"{url}\""))
        .expect("a base URL is plain ASCII");
    challenge(StatusCode::UNAUTHORIZED, value)
}

fn challenge(status: StatusCode, www_authenticate: HeaderValue) -> Response {
    let message = status.canonical_reason().unwrap_or_default().to_lowercase();
    (
        status,
        [(header::WWW_AUTHENTICATE, www_authenticate)],
        message,
    )
        .into_response()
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

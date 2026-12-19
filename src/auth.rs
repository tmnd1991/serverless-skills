//! The decision behind the API Gateway Lambda authorizer: static bearer token,
//! Entra ID access token, or both. The `/mcp` request path has no auth code; the
//! gateway runs this before the Lambda does.

use std::{fmt, sync::Arc};

use subtle::ConstantTimeEq;

use crate::entra::{Entra, EntraConfig, EntraUser, Verdict};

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

/// Who passed the authorizer, as the gateway hands it to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// Presented the static bearer token.
    Static,
    /// Presented a valid Entra token.
    Entra(EntraUser),
}

/// What to do with one request.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Let the request through.
    Allow(Identity),
    /// No usable credential: the gateway answers `401`.
    Unauthorized,
    /// A valid Entra token without the required role: the gateway answers `403`.
    Forbidden,
    /// The Entra signing keys could not be fetched.
    Unavailable,
}

/// Decides on the `Authorization` header of a request. At least one mechanism
/// is required.
pub struct Authorizer {
    token: Option<BearerToken>,
    entra: Option<Entra>,
}

impl Authorizer {
    /// Build it from the optional static token and the optional Entra settings.
    pub fn new(token: Option<BearerToken>, entra: Option<EntraConfig>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            token.is_some() || entra.is_some(),
            "no auth configured: set MCP_BEARER_TOKEN, or all of {}",
            EntraConfig::VARS.join(", ")
        );
        Ok(Self {
            token,
            entra: entra.map(Entra::new).transpose()?,
        })
    }

    /// Check an `Authorization` header value: the static token first, else a
    /// valid Entra token with the role.
    pub async fn decide(&self, authorization: Option<&str>) -> Decision {
        let presented = authorization.and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
        });
        let Some(presented) = presented else {
            return Decision::Unauthorized;
        };
        // `ct_eq` on slices of different length returns false without leaking
        // the position of the first differing byte.
        if let Some(token) = &self.token
            && bool::from(presented.as_bytes().ct_eq(&token.0))
        {
            return Decision::Allow(Identity::Static);
        }
        let Some(entra) = &self.entra else {
            return Decision::Unauthorized;
        };
        match entra.verify(presented).await {
            Verdict::Valid(user) => Decision::Allow(Identity::Entra(user)),
            Verdict::MissingRole => Decision::Forbidden,
            Verdict::Invalid => Decision::Unauthorized,
            Verdict::Unavailable => Decision::Unavailable,
        }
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
    fn no_mechanism_names_both_options() {
        let err = Authorizer::new(None, None).err().unwrap().to_string();
        assert!(err.contains("MCP_BEARER_TOKEN"), "{err}");
        assert!(err.contains("ENTRA_TENANT_ID"), "{err}");
    }

    #[tokio::test]
    async fn static_token_is_checked_without_entra() {
        let token = BearerToken::new("t0ken".into()).unwrap();
        let auth = Authorizer::new(Some(token), None).unwrap();
        assert_eq!(
            auth.decide(Some("Bearer t0ken")).await,
            Decision::Allow(Identity::Static)
        );
        assert_eq!(
            auth.decide(Some("bearer  t0ken ")).await,
            Decision::Allow(Identity::Static)
        );
        for bad in [
            None,
            Some("Bearer nope"),
            Some("t0ken"),
            Some("Basic t0ken"),
        ] {
            assert_eq!(auth.decide(bad).await, Decision::Unauthorized, "{bad:?}");
        }
    }
}

//! Who the gateway let through, for the usage logs. The API Gateway JWT
//! authorizer has already decided; nothing here checks a credential.

use axum::{extract::Request, middleware::Next, response::Response};
use serde_json::Value;

/// Header that Lambda Web Adapter fills with the API Gateway request context.
const CONTEXT_HEADER: &str = "x-amzn-request-context";

/// The JWT claims the gateway verified, stored in the request extensions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Caller {
    /// The `sub` claim.
    pub(crate) sub: Option<String>,
    /// The Entra `oid` claim.
    pub(crate) oid: Option<String>,
    /// The Entra `preferred_username` claim.
    pub(crate) username: Option<String>,
}

impl Caller {
    /// Read `authorizer.jwt.claims` of an HTTP API request context. Anything
    /// missing or malformed gives an unknown caller.
    fn from_context(context: &str) -> Self {
        let value: Value = serde_json::from_str(context).unwrap_or_default();
        let claim = |name: &str| {
            value["authorizer"]["jwt"]["claims"][name]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Self {
            sub: claim("sub"),
            oid: claim("oid"),
            username: claim("preferred_username"),
        }
    }
}

/// Middleware: record the gateway claims of the request as a [`Caller`].
pub(crate) async fn record_caller(mut req: Request, next: Next) -> Response {
    let caller = req
        .headers()
        .get(CONTEXT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(Caller::from_context)
        .unwrap_or_default();
    req.extensions_mut().insert(caller);
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_jwt_claims() {
        let context = r#"{"authorizer":{"jwt":{"claims":{"sub":"s-1","oid":"o-1","preferred_username":"a@b.test","scp":"skills.read"}}}}"#;
        assert_eq!(
            Caller::from_context(context),
            Caller {
                sub: Some("s-1".into()),
                oid: Some("o-1".into()),
                username: Some("a@b.test".into()),
            }
        );
    }

    #[test]
    fn a_missing_or_broken_context_is_unknown() {
        for context in ["", "not json", "{}", r#"{"authorizer":{"jwt":{}}}"#] {
            assert_eq!(
                Caller::from_context(context),
                Caller::default(),
                "{context:?}"
            );
        }
    }
}

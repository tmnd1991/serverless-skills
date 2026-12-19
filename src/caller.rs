//! Who the gateway let through, for the usage logs. The API Gateway authorizer
//! has already decided; nothing here checks a credential.

use axum::{extract::Request, middleware::Next, response::Response};
use serde_json::Value;

/// Header that Lambda Web Adapter fills with the API Gateway request context.
const CONTEXT_HEADER: &str = "x-amzn-request-context";

/// The identity the authorizer put in its context, stored in the request extensions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Caller {
    /// `static` or `entra`; `unknown` when the request carries no authorizer context.
    pub(crate) auth: String,
    /// The Entra `oid` claim.
    pub(crate) oid: Option<String>,
    /// The Entra `preferred_username` claim.
    pub(crate) username: Option<String>,
}

impl Caller {
    fn from_context(context: &str) -> Self {
        let value: Value = serde_json::from_str(context).unwrap_or_default();
        let field = |name: &str| {
            value["authorizer"][name]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Self {
            auth: field("caller").unwrap_or_else(|| "unknown".into()),
            oid: field("oid"),
            username: field("username"),
        }
    }
}

/// Middleware: record the authorizer context of the request as a [`Caller`].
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
    fn reads_the_authorizer_context() {
        let context = r#"{"authorizer":{"caller":"entra","oid":"o-1","username":"a@b.test"}}"#;
        assert_eq!(
            Caller::from_context(context),
            Caller {
                auth: "entra".into(),
                oid: Some("o-1".into()),
                username: Some("a@b.test".into()),
            }
        );
    }

    #[test]
    fn a_missing_or_broken_context_is_unknown() {
        for context in ["", "not json", "{}", r#"{"authorizer":{}}"#] {
            let caller = Caller::from_context(context);
            assert_eq!(caller.auth, "unknown", "{context:?}");
            assert_eq!((caller.oid, caller.username), (None, None));
        }
    }
}

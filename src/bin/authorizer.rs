//! API Gateway Lambda authorizer (REST API, `REQUEST` type) for `/mcp`.
//!
//! Reads `MCP_BEARER_TOKEN` and the `ENTRA_*` variables, like the server did before the
//! gateway took over. It answers `Unauthorized` (the gateway's `401`), an allow policy with
//! the caller's identity in its context, or a deny policy (`403`).

use std::sync::Arc;

use anyhow::Context;
use lambda_runtime::{Diagnostic, Error, LambdaEvent, service_fn};
use serde::Deserialize;
use serde_json::{Value, json};
use skills_server::{Authorizer, BearerToken, Decision, EntraConfig, Identity};
use tracing_subscriber::EnvFilter;

/// The part of the authorizer event that matters.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(default)]
    headers: std::collections::HashMap<String, String>,
    method_arn: String,
}

impl Event {
    fn authorization(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str())
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_current_span(false)
        .with_ansi(false)
        .init();

    let token = std::env::var("MCP_BEARER_TOKEN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(BearerToken::new)
        .transpose()?;
    let entra =
        EntraConfig::from_env(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))?;
    let authorizer = Arc::new(Authorizer::new(token, entra).context("configuring the authorizer")?);

    lambda_runtime::run(service_fn(move |event: LambdaEvent<Event>| {
        let authorizer = authorizer.clone();
        async move { respond(&authorizer, event.payload).await }
    }))
    .await
}

async fn respond(authorizer: &Authorizer, event: Event) -> Result<Value, Diagnostic> {
    let decision = authorizer.decide(event.authorization()).await;
    match &decision {
        Decision::Allow(identity) => tracing::info!(auth = caller_kind(identity), "allowed"),
        Decision::Unauthorized => tracing::info!("unauthorized"),
        Decision::Forbidden => tracing::info!("forbidden: the token lacks the required role"),
        Decision::Unavailable => tracing::warn!("entra signing keys unavailable"),
    }
    policy(decision, &event.method_arn)
}

fn caller_kind(identity: &Identity) -> &'static str {
    match identity {
        Identity::Static => "static",
        Identity::Entra(_) => "entra",
    }
}

/// The authorizer's answer. `Unauthorized` is the message API Gateway turns into `401`.
fn policy(decision: Decision, method_arn: &str) -> Result<Value, Diagnostic> {
    let (principal, effect, context) = match decision {
        Decision::Allow(Identity::Static) => {
            ("static".to_owned(), "Allow", json!({"caller": "static"}))
        }
        Decision::Allow(Identity::Entra(user)) => {
            let oid = user.oid.unwrap_or_default();
            let principal = if oid.is_empty() {
                "entra".into()
            } else {
                oid.clone()
            };
            let context = json!({
                "caller": "entra",
                "oid": oid,
                "username": user.username.unwrap_or_default(),
            });
            (principal, "Allow", context)
        }
        Decision::Forbidden => ("forbidden".to_owned(), "Deny", json!({})),
        Decision::Unauthorized => return Err(diagnostic("Unauthorized")),
        Decision::Unavailable => return Err(diagnostic("Entra signing keys unavailable")),
    };
    Ok(json!({
        "principalId": principal,
        "policyDocument": {
            "Version": "2012-10-17",
            "Statement": [{
                "Action": "execute-api:Invoke",
                "Effect": effect,
                "Resource": api_wide_arn(method_arn),
            }],
        },
        "context": context,
    }))
}

fn diagnostic(message: &str) -> Diagnostic {
    Diagnostic {
        error_type: "AuthorizerError".into(),
        error_message: message.into(),
    }
}

/// `arn:aws:execute-api:<region>:<account>:<api>/<stage>/<verb>/<path>` widened to the whole
/// stage. The gateway caches the policy per token, so it must cover every method and path.
fn api_wide_arn(method_arn: &str) -> String {
    let mut parts = method_arn.splitn(6, ':');
    let head: Vec<&str> = parts.by_ref().take(5).collect();
    let api_and_stage = parts
        .next()
        .unwrap_or_default()
        .split('/')
        .take(2)
        .collect::<Vec<_>>()
        .join("/");
    format!("{}:{api_and_stage}/*", head.join(":"))
}

#[cfg(test)]
mod tests {
    use skills_server::EntraUser;

    use super::*;

    const ARN: &str = "arn:aws:execute-api:eu-west-1:123456789012:abc123/prod/POST/mcp";

    #[test]
    fn the_policy_covers_the_whole_stage() {
        assert_eq!(
            api_wide_arn(ARN),
            "arn:aws:execute-api:eu-west-1:123456789012:abc123/prod/*"
        );
    }

    #[test]
    fn an_entra_caller_is_allowed_with_its_identity() {
        let user = EntraUser {
            oid: Some("o-1".into()),
            username: Some("a@b.test".into()),
        };
        let answer = policy(Decision::Allow(Identity::Entra(user)), ARN).unwrap();
        assert_eq!(answer["principalId"], "o-1");
        assert_eq!(answer["policyDocument"]["Statement"][0]["Effect"], "Allow");
        assert_eq!(
            answer["context"],
            json!({"caller": "entra", "oid": "o-1", "username": "a@b.test"})
        );
    }

    #[test]
    fn the_static_token_is_allowed() {
        let answer = policy(Decision::Allow(Identity::Static), ARN).unwrap();
        assert_eq!(answer["context"], json!({"caller": "static"}));
    }

    #[test]
    fn a_missing_role_is_denied() {
        let answer = policy(Decision::Forbidden, ARN).unwrap();
        assert_eq!(answer["policyDocument"]["Statement"][0]["Effect"], "Deny");
    }

    #[test]
    fn no_credential_is_unauthorized_and_an_outage_is_an_error() {
        let err = policy(Decision::Unauthorized, ARN).unwrap_err();
        assert_eq!(err.error_message, "Unauthorized");
        let err = policy(Decision::Unavailable, ARN).unwrap_err();
        assert_ne!(err.error_message, "Unauthorized");
    }

    #[test]
    fn the_authorization_header_is_found_in_any_case() {
        let event: Event = serde_json::from_value(json!({
            "type": "REQUEST",
            "methodArn": ARN,
            "headers": {"authorization": "Bearer x"},
        }))
        .unwrap();
        assert_eq!(event.authorization(), Some("Bearer x"));
    }
}

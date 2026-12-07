//! Checks the "skill used" log line. Its own test binary: tracing caches
//! callsite interest globally, so a scoped subscriber misses events when
//! other tests hit the same callsite on other threads.

use std::{
    io,
    num::NonZeroU64,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::{Router, routing::get};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp as now};
use serde_json::{Value, json};
use skills_server::{
    AllowedHosts, AppConfig, Auth, BearerToken, BundleConfig, EntraConfig, SigningKey,
    build_router, load_catalog,
};
use tracing_subscriber::fmt::MakeWriter;

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";
const KEY1_PEM: &[u8] = include_bytes!("fixtures/entra/key1.pem");
const KEY1_JWK: &str = include_str!("fixtures/entra/key1.jwk.json");
const ISSUER: &str = "https://login.test/tid/v2.0";
const CLIENT_ID: &str = "api-client";
const ROLE: &str = "Skills.Reader";

/// Captures the JSON log lines written while the test runs.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Logs {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

impl Logs {
    /// The `fields` of every "skill used" line.
    fn skill_used(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["fields"].clone())
            .filter(|f| f["message"] == "skill used")
            .collect()
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A server accepting the static token and Entra tokens signed with key1.
async fn spawn_server() -> String {
    let jwks: Value = serde_json::from_str(KEY1_JWK).unwrap();
    let entra = serve(Router::new().route(
        "/keys",
        get(move || async move { axum::Json(json!({ "keys": [jwks] })) }),
    ))
    .await;
    let auth = Auth::Both {
        token: BearerToken::new(TOKEN.into()).unwrap(),
        entra: EntraConfig {
            issuer: ISSUER.into(),
            jwks_url: format!("{entra}/keys"),
            authorize_url: String::new(),
            token_url: String::new(),
            client_id: CLIENT_ID.into(),
            required_role: ROLE.into(),
            scope: String::new(),
        },
    };
    let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let config = AppConfig {
        auth,
        allowed_hosts: AllowedHosts::Loopback,
        bundle: BundleConfig {
            key: SigningKey::new("k".repeat(32)).unwrap(),
            ttl_secs: NonZeroU64::new(300).unwrap(),
            skills_root: skills.clone(),
        },
    };
    serve(build_router(load_catalog(&skills).unwrap(), config, None).unwrap()).await
}

fn entra_token() -> String {
    let claims = json!({
        "iss": ISSUER,
        "aud": CLIENT_ID,
        "exp": now() + 3600,
        "roles": [ROLE],
        "oid": "oid-1",
        "preferred_username": "ada@example.test",
    });
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("key1".into());
    encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(KEY1_PEM).unwrap(),
    )
    .unwrap()
}

async fn call(base: &str, method: &str, params: Value, token: &str) -> Value {
    let mut body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    body["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
    });
    let mut req = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .bearer_auth(token)
        .json(&body);
    if let Some(uri) = params["uri"].as_str() {
        req = req.header("Mcp-Name", uri);
    }
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), 200, "{method}");
    let body: Value = resp.json().await.unwrap();
    assert!(body.get("result").is_some(), "{method}: {body}");
    body
}

#[tokio::test]
async fn skill_fetches_are_logged_with_the_caller() {
    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(logs.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let base = spawn_server().await;
    let entra = entra_token();
    let skill = "skill://hello/SKILL.md";

    call(&base, "skills/get", json!({ "uri": skill }), TOKEN).await;
    call(&base, "resources/read", json!({ "uri": skill }), &entra).await;
    // Listing skills or reading a skill's other files is not a use.
    call(&base, "skills/list", json!({}), TOKEN).await;
    let other = json!({ "uri": "skill://hello/examples.md" });
    call(&base, "resources/read", other, TOKEN).await;

    assert_eq!(
        logs.skill_used(),
        [
            json!({"message": "skill used", "method": "skills/get", "skill": "hello",
                   "uri": skill, "auth": "static"}),
            json!({"message": "skill used", "method": "resources/read", "skill": "hello",
                   "uri": skill, "auth": "entra", "oid": "oid-1", "user": "ada@example.test"}),
        ]
    );
}

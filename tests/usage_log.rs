//! Checks the "skill used" log line. Its own test binary: tracing caches
//! callsite interest globally, so a scoped subscriber misses events when
//! other tests hit the same callsite on other threads.

use std::{
    io,
    num::NonZeroU64,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::Router;
use serde_json::{Value, json};
use skills_server::{
    AllowedHosts, AppConfig, BundleConfig, SigningKey, build_router, load_catalog,
};
use tracing_subscriber::fmt::MakeWriter;

const PROTOCOL: &str = "2026-07-28";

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

/// A server with no Entra routes. The gateway's authorizer context arrives as a header.
async fn spawn_server() -> String {
    let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let config = AppConfig {
        entra: None,
        allowed_hosts: AllowedHosts::Loopback,
        base_path: String::new(),
        bundle: BundleConfig {
            key: SigningKey::new("k".repeat(32)).unwrap(),
            ttl_secs: NonZeroU64::new(300).unwrap(),
        },
    };
    serve(build_router(load_catalog(&skills).unwrap(), config, None).unwrap()).await
}

/// What Lambda Web Adapter hands the app for a request the authorizer let through.
const STATIC_CONTEXT: &str = r#"{"authorizer":{"caller":"static"}}"#;
const ENTRA_CONTEXT: &str =
    r#"{"authorizer":{"caller":"entra","oid":"oid-1","username":"ada@example.test"}}"#;

async fn call(base: &str, method: &str, params: Value, context: &str) -> Value {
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
        .header("x-amzn-request-context", context)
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
    let skill = "skill://hello/SKILL.md";

    call(&base, "skills/get", json!({ "uri": skill }), STATIC_CONTEXT).await;
    call(
        &base,
        "resources/read",
        json!({ "uri": skill }),
        ENTRA_CONTEXT,
    )
    .await;
    // Listing skills or reading a skill's other files is not a use.
    call(&base, "skills/list", json!({}), STATIC_CONTEXT).await;
    let other = json!({ "uri": "skill://hello/examples.md" });
    call(&base, "resources/read", other, STATIC_CONTEXT).await;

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

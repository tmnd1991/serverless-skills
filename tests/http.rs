//! Starts the real router on a random port and exercises auth + skills/list.

use std::path::Path;

use serde_json::{Value, json};
use skills_server::{AllowedHosts, AppConfig, build_router, load_catalog};

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";

async fn spawn_server() -> String {
    let skills = load_catalog(&Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")).unwrap();
    let app = build_router(
        skills,
        AppConfig {
            bearer_token: TOKEN.into(),
            allowed_hosts: AllowedHosts::Loopback,
        },
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn rpc(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
    });
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
}

fn mcp_request(
    client: &reqwest::Client,
    base: &str,
    method: &str,
    name: Option<&str>,
    params: Value,
) -> reqwest::RequestBuilder {
    let mut req = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .json(&rpc(method, params));
    if let Some(name) = name {
        req = req.header("Mcp-Name", name);
    }
    req
}

#[tokio::test]
async fn healthz_is_public() {
    let base = spawn_server().await;
    let resp = reqwest::get(format!("{base}/healthz")).await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn mcp_rejects_missing_or_wrong_token() {
    let base = spawn_server().await;
    let client = reqwest::Client::new();

    let missing = mcp_request(&client, &base, "skills/list", None, json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    assert_eq!(missing.headers()["www-authenticate"], "Bearer");

    for bad in ["wrong", "test-token-12", "test-token-1234", ""] {
        let resp = mcp_request(&client, &base, "skills/list", None, json!({}))
            .bearer_auth(bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "token {bad:?} should be rejected");
    }

    let wrong_scheme = mcp_request(&client, &base, "skills/list", None, json!({}))
        .basic_auth("user", Some(TOKEN))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_scheme.status(), 401);
}

#[tokio::test]
async fn skills_list_and_read_with_valid_token() {
    let base = spawn_server().await;
    let client = reqwest::Client::new();

    let resp = mcp_request(&client, &base, "skills/list", None, json!({}))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let body: Value = resp.json().await.unwrap();
    let skills = body["result"]["skills"].as_array().expect("skills array");
    let hello = skills
        .iter()
        .find(|s| s["frontmatter"]["name"] == "hello")
        .expect("hello skill listed");
    assert_eq!(hello["uri"], "skill://hello/SKILL.md");

    let uri = "skill://hello/SKILL.md";
    let resp = mcp_request(
        &client,
        &base,
        "resources/read",
        Some(uri),
        json!({ "uri": uri }),
    )
    .bearer_auth(TOKEN)
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let text = body["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.contains("name: hello"));
}

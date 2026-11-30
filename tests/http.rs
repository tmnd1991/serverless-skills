//! Starts the real router on a random port and exercises auth, skills/list
//! and the `?skills=` filter.

use std::path::Path;

use serde_json::{Value, json};
use skills_server::{AllowedHosts, AppConfig, Auth, BearerToken, build_router, load_catalog};

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";

fn bundled_skills() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")
}

fn bearer() -> Auth {
    Auth::Bearer(BearerToken::new(TOKEN.into()).unwrap())
}

async fn spawn_server() -> String {
    spawn_server_with(&bundled_skills(), bearer()).await
}

async fn spawn_server_at(dir: &Path) -> String {
    spawn_server_with(dir, bearer()).await
}

async fn spawn_server_with(dir: &Path, auth: Auth) -> String {
    let skills = load_catalog(dir).unwrap();
    let app = build_router(
        skills,
        AppConfig {
            auth,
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
async fn version_is_public() {
    let base = spawn_server().await;
    let resp = reqwest::get(format!("{base}/version")).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), skills_server::GIT_SHA);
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
async fn platform_mode_serves_mcp_without_an_app_token() {
    let base = spawn_server_with(&bundled_skills(), Auth::Platform).await;
    let client = reqwest::Client::new();

    // The platform in front owns the Authorization header (an Entra JWT).
    for bearer in [None, Some("eyJ0eXAiOiJKV1QifQ.platform.jwt")] {
        let mut req = mcp_request(&client, &base, "skills/list", None, json!({}));
        if let Some(bearer) = bearer {
            req = req.bearer_auth(bearer);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), 200, "bearer {bearer:?}");
        let body: Value = resp.json().await.unwrap();
        let skills = body["result"]["skills"].as_array().expect("skills array");
        assert!(
            skills.iter().any(|s| s["frontmatter"]["name"] == "hello"),
            "hello skill listed: {body}"
        );
    }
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

async fn call(base: &str, query: &str, method: &str, params: Value) -> Value {
    let client = reqwest::Client::new();
    let uri = params["uri"].as_str().map(str::to_owned);
    let mut req = client
        .post(format!("{base}/mcp{query}"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .bearer_auth(TOKEN)
        .json(&rpc(method, params));
    if let Some(uri) = uri {
        req = req.header("Mcp-Name", uri);
    }
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

#[tokio::test]
async fn skills_query_filters_every_method() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["hello", "git-commit", "aws-lambda", "aws-legacy"] {
        std::fs::create_dir_all(tmp.path().join(name)).unwrap();
        std::fs::write(
            tmp.path().join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test\n---\n"),
        )
        .unwrap();
    }
    let base = spawn_server_at(tmp.path()).await;
    let q = "?skills=git-*,aws-*,!aws-legacy";

    let names = |body: &Value| -> Vec<String> {
        let mut v: Vec<String> = body["result"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["frontmatter"]["name"].as_str().unwrap().into())
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        names(&call(&base, "", "skills/list", json!({})).await).len(),
        4
    );
    assert_eq!(
        names(&call(&base, q, "skills/list", json!({})).await),
        ["aws-lambda", "git-commit"]
    );

    let listed = call(&base, q, "resources/list", json!({})).await;
    let mut uris: Vec<&str> = listed["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    uris.sort();
    assert_eq!(
        uris,
        ["skill://aws-lambda/SKILL.md", "skill://git-commit/SKILL.md"]
    );

    let ok = call(
        &base,
        q,
        "resources/read",
        json!({"uri": "skill://git-commit/SKILL.md"}),
    )
    .await;
    assert!(ok["result"]["contents"][0]["text"].is_string());
    for (method, uri) in [
        ("resources/read", "skill://hello/SKILL.md"),
        ("skills/get", "skill://aws-legacy/SKILL.md"),
        ("resources/directory/read", "skill://hello"),
    ] {
        let hidden = call(&base, q, method, json!({"uri": uri})).await;
        assert!(
            hidden["error"].is_object(),
            "{method} {uri} leaked: {hidden}"
        );
    }

    let bad = call(&base, "?skills=[", "skills/list", json!({})).await;
    assert_eq!(bad["error"]["code"], -32602);
}

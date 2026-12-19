//! Starts the real router on a random port and exercises skills/list, the `?skills=` filter
//! and the OAuth routes against a fake Entra. Authentication is covered by `authorizer.rs`.

mod common;
use common::copy_dir;

use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use skills_server::{
    AllowedHosts, AppConfig, ArchiveConfig, BoxFuture, BundleConfig, Catalog, EntraConfig, Fetched,
    RefreshConfig, Refresher, SigningKey, SkillSource, build_router, load_catalog, load_catalogs,
};

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";
const SCOPE: &str = "api://api-client/skills.read";
const AUTHORIZE_URL: &str = "https://login.test/tid/oauth2/v2.0/authorize";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Fake Entra token endpoint: echoes the form with `200`, or answers `400` when the form
/// contains `code=bad`.
struct FakeEntra {
    base: String,
}

async fn fake_entra() -> FakeEntra {
    let app = Router::new().route(
        "/token",
        post(|body: Bytes| async move {
            if String::from_utf8_lossy(&body).contains("code=bad") {
                let error = r#"{"error":"invalid_grant"}"#;
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::CONTENT_TYPE, "application/json")],
                    error,
                )
                    .into_response();
            }
            ([(header::CONTENT_TYPE, "text/x-echo")], body).into_response()
        }),
    );
    FakeEntra {
        base: serve(app).await,
    }
}

/// A loopback URL nothing listens on.
async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

fn entra_config(entra_base: &str) -> EntraConfig {
    EntraConfig {
        issuer: "https://login.test/tid/v2.0".into(),
        jwks_url: format!("{entra_base}/keys"),
        authorize_url: AUTHORIZE_URL.into(),
        token_url: format!("{entra_base}/token"),
        client_id: "api-client".into(),
        required_role: "Skills.Reader".into(),
        scope: SCOPE.into(),
    }
}

async fn spawn_server() -> String {
    spawn_server_at(&skills_dir()).await
}

async fn spawn_server_at(dir: &Path) -> String {
    spawn_with(load_catalog(dir).unwrap(), None, None).await
}

async fn spawn_with(
    skills: Arc<Catalog>,
    entra: Option<EntraConfig>,
    refresher: Option<Arc<Refresher>>,
) -> String {
    let app = build_router(
        skills,
        AppConfig {
            entra,
            allowed_hosts: AllowedHosts::List(vec!["127.0.0.1".into(), "example.test".into()]),
            base_path: String::new(),
            bundle: BundleConfig {
                key: SigningKey::new("k".repeat(32)).unwrap(),
                ttl_secs: NonZeroU64::new(300).unwrap(),
            },
        },
        refresher,
    )
    .unwrap();
    serve(app).await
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

#[tokio::test]
async fn tools_list_is_empty_not_method_not_found() {
    let base = spawn_server().await;
    let body = call(&base, "", "tools/list", json!({})).await;
    assert!(body.get("error").is_none(), "tools/list failed: {body}");
    assert_eq!(body["result"]["tools"], json!([]));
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

#[tokio::test]
async fn skillset_manifest_hides_other_skills_and_query_narrows_it() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["hello", "git-commit", "aws-lambda"] {
        std::fs::create_dir_all(tmp.path().join(name)).unwrap();
        std::fs::write(
            tmp.path().join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test\n---\n"),
        )
        .unwrap();
    }
    std::fs::write(
        tmp.path().join("skillset.yaml"),
        "manifestVersion: 1\nname: dev\nversion: 1.0.0\nskills:\n  - '*-*'\n",
    )
    .unwrap();
    let base = spawn_server_at(tmp.path()).await;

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
        names(&call(&base, "", "skills/list", json!({})).await),
        ["aws-lambda", "git-commit"]
    );
    assert_eq!(
        names(&call(&base, "?skills=git-*,hel*", "skills/list", json!({})).await),
        ["git-commit"]
    );
    // `hello` is outside the manifest, so a request cannot add it.
    assert_eq!(
        names(&call(&base, "?skills=git-*,hello", "skills/list", json!({})).await),
        ["git-commit"]
    );

    let listed = call(&base, "", "resources/list", json!({})).await;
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

    for (method, uri) in [
        ("resources/read", "skill://hello/SKILL.md"),
        ("skills/get", "skill://hello/SKILL.md"),
        ("resources/directory/read", "skill://hello"),
    ] {
        let hidden = call(&base, "", method, json!({"uri": uri})).await;
        assert!(
            hidden["error"].is_object(),
            "{method} {uri} leaked: {hidden}"
        );
    }
}

fn write_set(dir: &Path, name: &str, skills: &[&str]) {
    for skill in skills {
        std::fs::create_dir_all(dir.join(skill)).unwrap();
        std::fs::write(
            dir.join(skill).join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: test\n---\n"),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("skillset.yaml"),
        format!("manifestVersion: 1\nname: {name}\nversion: 1\n"),
    )
    .unwrap();
}

fn skill_names(body: &Value) -> Vec<String> {
    body["result"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["frontmatter"]["name"].as_str().unwrap().into())
        .collect()
}

#[tokio::test]
async fn several_skillsets_are_served_together_and_selected_by_name() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_set(one.path(), "one", &["git", "aws"]);
    write_set(two.path(), "two", &["hello"]);
    let catalog = load_catalogs(&[one.path().into(), two.path().into()]).unwrap();
    let base = spawn_with(catalog, None, None).await;

    let list = |query: &'static str| {
        let base = base.clone();
        async move { call(&base, query, "skills/list", json!({})).await }
    };
    assert_eq!(skill_names(&list("").await), ["aws", "git", "hello"]);
    assert_eq!(skill_names(&list("?skills=@one").await), ["aws", "git"]);
    assert_eq!(skill_names(&list("?skills=@TWO").await), ["hello"]);
    assert_eq!(
        skill_names(&list("?skills=@one,@two,!aws").await),
        ["git", "hello"]
    );
    // Tokens add: a skill set plus a skill of the other one; `!` subtracts last.
    assert_eq!(
        skill_names(&list("?skills=@one,hello").await),
        ["aws", "git", "hello"]
    );
    assert_eq!(skill_names(&list("?skills=!@one").await), ["hello"]);
    // A name no skill has matches nothing and does not fail the request.
    assert_eq!(
        skill_names(&list("?skills=@one,helo").await),
        ["aws", "git"]
    );

    let unknown = list("?skills=@nope").await;
    let message = unknown["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("unknown skillset \"nope\"") && message.contains("one, two"),
        "{message}"
    );
    let pattern = list("?skills=@o*").await;
    assert!(
        pattern["error"]["message"]
            .as_str()
            .unwrap()
            .contains("selected by its exact name"),
        "{pattern}"
    );

    // Every method honours the selection.
    for (method, uri) in [
        ("resources/read", "skill://hello/SKILL.md"),
        ("skills/get", "skill://hello/SKILL.md"),
        ("resources/directory/read", "skill://hello"),
    ] {
        let served = call(&base, "?skills=@two", method, json!({"uri": uri})).await;
        assert!(served["error"].is_null(), "{method}: {served}");
        let hidden = call(&base, "?skills=@one", method, json!({"uri": uri})).await;
        assert!(hidden["error"].is_object(), "{method} leaked: {hidden}");
    }
    let listed = call(&base, "?skills=@two", "resources/list", json!({})).await;
    assert_eq!(listed["result"]["resources"].as_array().unwrap().len(), 1);
}

#[test]
fn overlapping_skillsets_fail_the_load() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_set(one.path(), "one", &["git"]);
    write_set(two.path(), "two", &["git"]);
    let err = load_catalogs(&[one.path().into(), two.path().into()])
        .err()
        .unwrap();
    assert!(
        format!("{err:#}").contains("skill \"git\" is in more than one skillset"),
        "{err:#}"
    );
}

/// Serves one archive, or fails to.
struct DirSource {
    dir: PathBuf,
    fail: bool,
}

impl SkillSource for DirSource {
    fn id(&self) -> String {
        format!("dir:{}", self.dir.display())
    }

    fn fetch(
        &self,
        _etag: Option<String>,
        dest: PathBuf,
        _max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
        Box::pin(async move {
            anyhow::ensure!(!self.fail, "not published yet");
            copy_dir(&self.dir, &dest);
            Ok(Fetched::Updated {
                etag: "e1".into(),
                bytes: 1,
            })
        })
    }
}

#[tokio::test]
async fn version_lists_loaded_and_pending_archives_as_json() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_set(one.path(), "one", &["git"]);
    write_set(two.path(), "two", &["hello"]);
    let work = tempfile::tempdir().unwrap();
    let sources: Vec<Arc<dyn SkillSource>> = vec![
        Arc::new(DirSource {
            dir: one.path().into(),
            fail: false,
        }),
        Arc::new(DirSource {
            dir: two.path().into(),
            fail: true,
        }),
    ];
    let (skills, refresher) = Refresher::start(
        sources,
        ArchiveConfig {
            work_root: work.path().join("skills"),
            max_bytes: u64::MAX,
            multi: true,
        },
        RefreshConfig {
            interval: Duration::from_secs(3600),
            wait: Duration::from_millis(100),
            task_timeout: Duration::from_secs(1),
            start_timeout: Duration::from_secs(1),
        },
    )
    .await
    .unwrap();
    let base = spawn_with(skills, None, Some(refresher)).await;

    let plain = reqwest::get(format!("{base}/version")).await.unwrap();
    assert_eq!(plain.text().await.unwrap(), skills_server::GIT_SHA);

    let json: Value = reqwest::Client::new()
        .get(format!("{base}/version"))
        .header("accept", "application/json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(json["gitSha"], skills_server::GIT_SHA);
    assert_eq!(
        json["archives"],
        json!([
            {"slot": 0, "state": "loaded", "skillset": "one", "version": "1", "etag": "e1", "skills": 1},
            {"slot": 1, "state": "pending"},
        ])
    );

    let missing = call(&base, "?skills=@two", "skills/list", json!({})).await;
    let message = missing["error"]["message"].as_str().unwrap();
    assert!(message.contains("1 archive(s) not loaded yet"), "{message}");
}

// --- Entra ID -----------------------------------------------------------------

fn skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")
}

/// Fake Entra plus a server accepting both the static token and Entra.
async fn spawn_both() -> (FakeEntra, String) {
    let entra = fake_entra().await;
    let base = spawn_entra(entra_config(&entra.base)).await;
    (entra, base)
}

async fn spawn_entra(entra: EntraConfig) -> String {
    spawn_with(load_catalog(&skills_dir()).unwrap(), Some(entra), None).await
}

async fn list(base: &str, token: &str) -> reqwest::Response {
    let client = reqwest::Client::new();
    mcp_request(&client, base, "skills/list", None, json!({}))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

async fn list_status(base: &str, token: &str) -> u16 {
    list(base, token).await.status().as_u16()
}

fn on_example_test(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    behind_proxy(req, "example.test", "https")
}

fn behind_proxy(req: reqwest::RequestBuilder, host: &str, proto: &str) -> reqwest::RequestBuilder {
    req.header("Host", host).header("X-Forwarded-Proto", proto)
}

#[tokio::test]
async fn static_only_serves_no_oauth_routes() {
    let base = spawn_server().await;
    assert_eq!(list_status(&base, TOKEN).await, 200);
    let client = reqwest::Client::new();
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
        "/oauth/authorize",
    ] {
        let resp = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), 404, "{path}");
    }
    let resp = client
        .post(format!("{base}/oauth/token"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn oauth_metadata_respects_the_allowlist() {
    let (_entra, base) = spawn_both().await;
    let client = reqwest::Client::new();
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
    ] {
        for (host, status) in [
            ("evil.test", 403),
            ("a$(id).test", 400),
            ("example.test", 200),
        ] {
            let req = client.get(format!("{base}{path}"));
            let resp = behind_proxy(req, host, "https").send().await.unwrap();
            assert_eq!(resp.status(), status, "{path} {host}");
            let has_url = resp.text().await.unwrap().contains("https://");
            assert_eq!(has_url, status == 200, "{path} {host}");
        }
    }
}

#[tokio::test]
async fn protected_resource_metadata_is_served() {
    let (_entra, base) = spawn_both().await;
    let client = reqwest::Client::new();
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        let resp = on_example_test(client.get(format!("{base}{path}")))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["resource"], "https://example.test/mcp");
        assert_eq!(
            body["authorization_servers"],
            json!(["https://example.test"])
        );
        assert_eq!(body["scopes_supported"], json!([SCOPE, "offline_access"]));
    }
}

/// Copies `dir` on the first fetch, then reports no change. Counts fetches.
struct CountingSource {
    dir: PathBuf,
    calls: AtomicUsize,
}

impl SkillSource for CountingSource {
    fn id(&self) -> String {
        "counting".into()
    }

    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        _max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if etag.is_some() {
                return Ok(Fetched::Unchanged);
            }
            copy_dir(&self.dir, &dest);
            Ok(Fetched::Updated {
                etag: "v1".into(),
                bytes: 0,
            })
        })
    }
}

#[tokio::test]
async fn mcp_requests_refresh_skills() {
    let entra = fake_entra().await;
    let work = tempfile::tempdir().unwrap();
    let source = Arc::new(CountingSource {
        dir: skills_dir(),
        calls: AtomicUsize::new(0),
    });
    let (skills, refresher) = Refresher::start(
        vec![source.clone()],
        ArchiveConfig {
            work_root: work.path().join("skills"),
            max_bytes: u64::MAX,
            multi: false,
        },
        RefreshConfig {
            interval: Duration::ZERO,
            wait: Duration::from_secs(2),
            task_timeout: Duration::from_secs(1),
            start_timeout: Duration::from_secs(1),
        },
    )
    .await
    .unwrap();
    // The cold start fetched once.
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    let base = spawn_with(skills, Some(entra_config(&entra.base)), Some(refresher)).await;

    // The gateway authorizes before the app runs: the app refreshes on any `/mcp` request.
    assert_eq!(list_status(&base, TOKEN).await, 200);
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn authorization_server_metadata_is_served() {
    let (_entra, base) = spawn_both().await;
    let resp = on_example_test(
        reqwest::Client::new().get(format!("{base}/.well-known/oauth-authorization-server")),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["issuer"], "https://example.test");
    assert_eq!(
        body["authorization_endpoint"],
        "https://example.test/oauth/authorize"
    );
    assert_eq!(body["token_endpoint"], "https://example.test/oauth/token");
    assert_eq!(body["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(body["scopes_supported"], json!([SCOPE, "offline_access"]));
}

#[tokio::test]
async fn authorize_redirects_to_entra_without_resource() {
    let (_entra, base) = spawn_both().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = client
        .get(format!(
            "{base}/oauth/authorize?response_type=code&client_id=c&scope=s&resource=https%3A%2F%2Fexample.test%2Fmcp&state=x"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers()["location"],
        format!("{AUTHORIZE_URL}?response_type=code&client_id=c&scope=s&state=x").as_str()
    );
}

async fn post_token(base: &str, form: &'static str) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn token_requests_are_forwarded_without_resource() {
    let (_entra, base) = spawn_both().await;
    let resp = post_token(
        &base,
        "grant_type=authorization_code&code=k&resource=https%3A%2F%2Fexample.test%2Fmcp",
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "text/x-echo");
    assert_eq!(
        resp.text().await.unwrap(),
        "grant_type=authorization_code&code=k"
    );
}

#[tokio::test]
async fn token_requests_forward_only_the_listed_fields() {
    let (_entra, base) = spawn_both().await;
    let resp = post_token(
        &base,
        "grant_type=authorization_code&code=a%20b&client_secret=s&code_verifier=v&resource=x\
         &refresh_token=r&client_assertion=a&client_id=c&username=u&redirect_uri=http%3A%2F%2Fl\
         &password=p&scope=s+t",
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.text().await.unwrap(),
        "grant_type=authorization_code&code=a%20b&code_verifier=v&refresh_token=r&client_id=c\
         &redirect_uri=http%3A%2F%2Fl&scope=s+t"
    );
}

#[tokio::test]
async fn refresh_token_requests_are_forwarded() {
    let (_entra, base) = spawn_both().await;
    let form = "grant_type=refresh_token&refresh_token=r&client_id=c&scope=s";
    let resp = post_token(&base, form).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), form);
}

/// Posts each form to a server whose token endpoint is unreachable, so a
/// forwarded request would answer `502`.
async fn assert_token_rejects(forms: &[&'static str], error: &str) {
    let down = spawn_entra(entra_config(&closed_url().await)).await;
    for &form in forms {
        let resp = post_token(&down, form).await;
        assert_eq!(resp.status(), 400, "{form}");
        assert_eq!(resp.headers()["content-type"], "application/json", "{form}");
        assert_eq!(
            resp.json::<Value>().await.unwrap(),
            json!({ "error": error }),
            "{form}"
        );
    }
}

#[tokio::test]
async fn token_requests_for_other_grants_are_rejected() {
    assert_token_rejects(
        &[
            "grant_type=password&username=u&password=p",
            "grant_type=client_credentials&client_secret=s",
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
            "grant_type=urn:ietf:params:oauth:grant-type:device_code",
        ],
        "unsupported_grant_type",
    )
    .await;
}

#[tokio::test]
async fn token_requests_without_a_grant_are_rejected() {
    assert_token_rejects(&["", "code=k", "grant%5Ftype=password"], "invalid_request").await;
}

#[tokio::test]
async fn a_duplicate_grant_type_cannot_hide_a_grant() {
    assert_token_rejects(
        &[
            "grant_type=authorization_code&grant_type=password",
            "grant_type=password&grant_type=authorization_code",
        ],
        "unsupported_grant_type",
    )
    .await;
}

#[tokio::test]
async fn token_errors_are_relayed_and_outages_answer_bad_gateway() {
    let (_entra, base) = spawn_both().await;
    let resp = post_token(&base, "grant_type=authorization_code&code=bad").await;
    assert_eq!(resp.status(), 400);
    assert_eq!(resp.text().await.unwrap(), r#"{"error":"invalid_grant"}"#);

    let down = spawn_entra(entra_config(&closed_url().await)).await;
    let resp = post_token(&down, "grant_type=authorization_code&code=k").await;
    assert_eq!(resp.status(), 502);
}

#[tokio::test]
async fn advertised_urls_include_the_gateway_base_path() {
    let entra = fake_entra().await;
    let app = build_router(
        load_catalog(&skills_dir()).unwrap(),
        AppConfig {
            entra: Some(entra_config(&entra.base)),
            allowed_hosts: AllowedHosts::Any,
            base_path: "/v1".into(),
            bundle: BundleConfig {
                key: SigningKey::new("k".repeat(32)).unwrap(),
                ttl_secs: NonZeroU64::new(300).unwrap(),
            },
        },
        None,
    )
    .unwrap();
    let base = serve(app).await;
    let client = reqwest::Client::new();

    let resp =
        on_example_test(client.get(format!("{base}/.well-known/oauth-protected-resource/mcp")))
            .send()
            .await
            .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["resource"], "https://example.test/v1/mcp");
    assert_eq!(
        body["authorization_servers"],
        json!(["https://example.test/v1"])
    );

    // The OIDC-style path under the issuer answers like the RFC 8414 one.
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/openid-configuration",
    ] {
        let resp = on_example_test(client.get(format!("{base}{path}")))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["issuer"], "https://example.test/v1");
        assert_eq!(
            body["token_endpoint"],
            "https://example.test/v1/oauth/token"
        );
    }
}

#[tokio::test]
async fn openid_configuration_has_the_fields_oidc_discovery_requires() {
    let (entra, base) = spawn_both().await;
    let resp = on_example_test(
        reqwest::Client::new().get(format!("{base}/.well-known/openid-configuration")),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    // The fields the MCP SDK's OpenIdProviderMetadataSchema requires.
    for field in [
        "issuer",
        "authorization_endpoint",
        "token_endpoint",
        "jwks_uri",
        "response_types_supported",
        "subject_types_supported",
        "id_token_signing_alg_values_supported",
    ] {
        assert!(!body[field].is_null(), "{field}");
    }
    assert_eq!(body["jwks_uri"], format!("{}/keys", entra.base));
}

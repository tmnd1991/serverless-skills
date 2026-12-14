//! Starts the real router on a random port and exercises auth (static token
//! and Entra ID against a fake Entra), skills/list and the `?skills=` filter.

mod common;
use common::copy_dir;

use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp as now};
use serde_json::{Value, json};
use skills_server::{
    AllowedHosts, AppConfig, ArchiveConfig, Auth, BearerToken, BoxFuture, BundleConfig, Catalog,
    EntraConfig, Fetched, RefreshConfig, Refresher, SigningKey, SkillSource, build_router,
    load_catalog, load_catalogs,
};
use tokio::sync::Notify;

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";

async fn spawn_server() -> String {
    spawn_server_at(&skills_dir()).await
}

async fn spawn_server_at(dir: &Path) -> String {
    spawn_with(load_catalog(dir).unwrap(), static_auth(), None).await
}

fn static_auth() -> Auth {
    Auth::Static(BearerToken::new(TOKEN.into()).unwrap())
}

async fn spawn_with(skills: Arc<Catalog>, auth: Auth, refresher: Option<Arc<Refresher>>) -> String {
    let app = build_router(
        skills,
        AppConfig {
            auth,
            allowed_hosts: AllowedHosts::List(vec!["127.0.0.1".into(), "example.test".into()]),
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

async fn serve(app: Router) -> String {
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
    let base = spawn_with(catalog, static_auth(), None).await;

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
    let base = spawn_with(skills, static_auth(), Some(refresher)).await;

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

const KEY1_PEM: &[u8] = include_bytes!("fixtures/entra/key1.pem");
const KEY2_PEM: &[u8] = include_bytes!("fixtures/entra/key2.pem");
const KEY1_JWK: &str = include_str!("fixtures/entra/key1.jwk.json");
const KEY2_JWK: &str = include_str!("fixtures/entra/key2.jwk.json");
const ISSUER: &str = "https://login.test/tid/v2.0";
const CLIENT_ID: &str = "api-client";
const ROLE: &str = "Skills.Reader";
const SCOPE: &str = "api://api-client/skills.read";
const AUTHORIZE_URL: &str = "https://login.test/tid/oauth2/v2.0/authorize";

/// How the fake `/keys` endpoint answers.
#[derive(Clone)]
enum KeysMode {
    Serve,
    /// Answers `500` after the delay.
    Fail(Duration),
    /// Serves the keys once notified.
    Block(Arc<Notify>),
}

/// Fake Entra: `/keys` serves `keys` as `mode` says and counts hits; `/token` echoes the
/// form with `200`, or answers `400` when the form contains `code=bad`.
struct FakeEntra {
    base: String,
    state: FakeState,
}

#[derive(Clone)]
struct FakeState {
    keys: Arc<Mutex<Vec<Value>>>,
    hits: Arc<AtomicUsize>,
    mode: Arc<Mutex<KeysMode>>,
}

async fn fake_entra() -> FakeEntra {
    let state = FakeState {
        keys: Arc::new(Mutex::new(vec![jwk(KEY1_JWK)])),
        hits: Arc::new(AtomicUsize::new(0)),
        mode: Arc::new(Mutex::new(KeysMode::Serve)),
    };
    let app = Router::new()
        .route(
            "/keys",
            get(|State(s): State<FakeState>| async move {
                s.hits.fetch_add(1, Ordering::SeqCst);
                let mode = s.mode.lock().unwrap().clone();
                match mode {
                    KeysMode::Serve => {}
                    KeysMode::Fail(delay) => {
                        tokio::time::sleep(delay).await;
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    KeysMode::Block(release) => release.notified().await,
                }
                axum::Json(json!({ "keys": *s.keys.lock().unwrap() })).into_response()
            }),
        )
        .route(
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
        )
        .with_state(state.clone());
    FakeEntra {
        base: serve(app).await,
        state,
    }
}

/// A loopback URL nothing listens on.
async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

fn jwk(json: &str) -> Value {
    serde_json::from_str(json).unwrap()
}

fn entra_config(entra_base: &str) -> EntraConfig {
    EntraConfig {
        issuer: ISSUER.into(),
        jwks_url: format!("{entra_base}/keys"),
        authorize_url: AUTHORIZE_URL.into(),
        token_url: format!("{entra_base}/token"),
        client_id: CLIENT_ID.into(),
        required_role: ROLE.into(),
        scope: SCOPE.into(),
    }
}

fn both_auth(entra_base: &str) -> Auth {
    Auth::Both {
        token: BearerToken::new(TOKEN.into()).unwrap(),
        entra: entra_config(entra_base),
    }
}

fn skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")
}

/// Fake Entra plus a server accepting both the static token and Entra.
async fn spawn_both() -> (FakeEntra, String) {
    let entra = fake_entra().await;
    let base = spawn_entra(both_auth(&entra.base)).await;
    (entra, base)
}

async fn spawn_entra(auth: Auth) -> String {
    spawn_with(load_catalog(&skills_dir()).unwrap(), auth, None).await
}

fn claims() -> Value {
    json!({
        "iss": ISSUER,
        "aud": CLIENT_ID,
        "exp": now() + 3600,
        "nbf": now() - 10,
        "roles": [ROLE],
    })
}

fn no_roles() -> Value {
    let mut c = claims();
    c.as_object_mut().unwrap().remove("roles");
    c
}

fn sign_with(claims: &Value, kid: &str, pem: &[u8]) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    encode(&header, claims, &EncodingKey::from_rsa_pem(pem).unwrap()).unwrap()
}

fn sign(claims: &Value) -> String {
    sign_with(claims, "key1", KEY1_PEM)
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
async fn entra_token_with_role_is_accepted() {
    let entra = fake_entra().await;
    let base = spawn_entra(Auth::Entra(entra_config(&entra.base))).await;
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
}

#[tokio::test]
async fn entra_token_without_role_is_forbidden() {
    let (_entra, base) = spawn_both().await;
    let mut other_role = claims();
    other_role["roles"] = json!(["Other"]);
    for c in [other_role, no_roles()] {
        let resp = list(&base, &sign(&c)).await;
        assert_eq!(resp.status(), 403);
        let challenge = resp.headers()["www-authenticate"].to_str().unwrap();
        assert!(
            challenge.contains(r#"error="insufficient_scope""#),
            "{challenge}"
        );
    }
}

#[tokio::test]
async fn invalid_entra_tokens_are_rejected() {
    let (_entra, base) = spawn_both().await;
    let with = |claim: &str, value: Value| {
        let mut c = claims();
        c[claim] = value;
        sign(&c)
    };
    let mut hs256 = Header::new(Algorithm::HS256);
    hs256.kid = Some("key1".into());
    let cases = [
        ("expired", with("exp", json!(now() - 3600))),
        ("wrong aud", with("aud", json!("other"))),
        ("wrong iss", with("iss", json!("https://login.test/x/v2.0"))),
        ("unknown kid", sign_with(&claims(), "nope", KEY1_PEM)),
        ("bad signature", sign_with(&claims(), "key1", KEY2_PEM)),
        (
            "HS256",
            encode(&hs256, &claims(), &EncodingKey::from_secret(b"k").unwrap()).unwrap(),
        ),
    ];
    for (name, token) in cases {
        assert_eq!(list_status(&base, &token).await, 401, "{name}");
    }
}

#[tokio::test]
async fn unauthorized_points_to_resource_metadata() {
    let (_entra, base) = spawn_both().await;
    let client = reqwest::Client::new();
    let resp = on_example_test(mcp_request(&client, &base, "skills/list", None, json!({})))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    assert_eq!(
        resp.headers()["www-authenticate"],
        r#"Bearer resource_metadata="https://example.test/.well-known/oauth-protected-resource/mcp""#
    );
}

#[tokio::test]
async fn challenge_carries_only_a_validated_url() {
    let (_entra, base) = spawn_both().await;
    let client = reqwest::Client::new();
    for (host, proto, status) in [
        ("evil.test", "https", 403),
        ("example.test", "x\"y", 400),
        ("example.test", "https", 401),
    ] {
        let req = mcp_request(&client, &base, "skills/list", None, json!({}));
        let resp = behind_proxy(req, host, proto).send().await.unwrap();
        assert_eq!(resp.status(), status, "{host} {proto}");
        let challenged = resp.headers().contains_key("www-authenticate");
        assert_eq!(challenged, status == 401, "{host} {proto}");
    }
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

#[tokio::test]
async fn static_and_entra_tokens_coexist() {
    let (_entra, base) = spawn_both().await;
    assert_eq!(list_status(&base, TOKEN).await, 200);
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
}

#[tokio::test]
async fn jwks_is_fetched_lazily_and_cached() {
    let (entra, base) = spawn_both().await;
    assert_eq!(list_status(&base, TOKEN).await, 200);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 0);
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unknown_kid_triggers_one_rate_limited_refetch() {
    let (entra, base) = spawn_both().await;
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);

    entra.state.keys.lock().unwrap().push(jwk(KEY2_JWK));
    let key2 = sign_with(&claims(), "key2", KEY2_PEM);
    assert_eq!(list_status(&base, &key2).await, 200);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);

    let key3 = sign_with(&claims(), "key3", KEY2_PEM);
    assert_eq!(list_status(&base, &key3).await, 401);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn jwks_outage_is_unavailable_but_static_token_works() {
    let base = spawn_entra(both_auth(&closed_url().await)).await;
    assert_eq!(list_status(&base, &sign(&claims())).await, 503);
    assert_eq!(list_status(&base, TOKEN).await, 200);
}

#[tokio::test]
async fn failed_first_fetch_is_rate_limited() {
    let (entra, base) = spawn_both().await;
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::ZERO);
    assert_eq!(list_status(&base, &sign(&claims())).await, 503);
    assert_eq!(list_status(&base, &sign(&claims())).await, 503);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_requests_share_one_failed_fetch() {
    let (entra, base) = spawn_both().await;
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::from_millis(500));
    let token = sign(&claims());
    let statuses = tokio::join!(
        list_status(&base, &token),
        list_status(&base, &token),
        list_status(&base, &token),
        list_status(&base, &token),
        list_status(&base, &token),
    );
    assert_eq!(statuses, (503, 503, 503, 503, 503));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_refetch_keeps_cached_keys() {
    let (entra, base) = spawn_both().await;
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::ZERO);
    let key2 = sign_with(&claims(), "key2", KEY2_PEM);
    assert_eq!(list_status(&base, &key2).await, 503);
    assert_eq!(list_status(&base, &key2).await, 503);
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn fetch_does_not_delay_a_cached_key() {
    let (entra, base) = spawn_both().await;
    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
    let release = Arc::new(Notify::new());
    *entra.state.mode.lock().unwrap() = KeysMode::Block(release.clone());
    let pending = tokio::spawn({
        let base = base.clone();
        async move { list_status(&base, &sign_with(&claims(), "key2", KEY2_PEM)).await }
    });
    while entra.state.hits.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Well under the 5 s the blocked fetch takes to time out.
    let token = sign(&claims());
    let limit = Duration::from_secs(2);
    let cached = tokio::time::timeout(limit, list_status(&base, &token));
    assert_eq!(cached.await, Ok(200));
    release.notify_one();
    assert_eq!(pending.await.unwrap(), 401);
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
async fn unauthenticated_requests_never_refresh_skills() {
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
    let base = spawn_with(skills, both_auth(&entra.base), Some(refresher)).await;

    let client = reqwest::Client::new();
    let missing = mcp_request(&client, &base, "skills/list", None, json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    assert_eq!(list_status(&base, "not-a-jwt").await, 401);
    assert_eq!(list_status(&base, &sign(&no_roles())).await, 403);
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);

    assert_eq!(list_status(&base, &sign(&claims())).await, 200);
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
    let down = spawn_entra(both_auth(&closed_url().await)).await;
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

    let down = spawn_entra(both_auth(&closed_url().await)).await;
    let resp = post_token(&down, "grant_type=authorization_code&code=k").await;
    assert_eq!(resp.status(), 502);
}

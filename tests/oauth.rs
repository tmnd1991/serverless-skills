//! OAuth mode against a local JWKS: tokens are signed with a test RSA key.

use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{Router, routing::get};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use skills_server::{AllowedHosts, AppConfig, Auth, OAuthConfig, build_router, load_catalog};

const ISSUER: &str = "https://issuer.test/tenant/v2.0";
const AUDIENCE: &str = "client-id";
const KEY: &[u8] = include_bytes!("fixtures/oauth_test_key.pem");
const JWKS: &str = include_str!("fixtures/oauth_test_jwks.json");

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn spawn_server() -> String {
    let jwks = serve(Router::new().route("/keys", get(|| async { JWKS }))).await;
    let skills = load_catalog(&Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")).unwrap();
    let cfg = OAuthConfig {
        issuer: ISSUER.into(),
        jwks_url: format!("{jwks}/keys"),
        audience: AUDIENCE.into(),
        required_scope: "mcp.access".into(),
        scopes_supported: vec!["api://client-id/mcp.access".into()],
        resource: None,
    };
    let config = AppConfig {
        auth: Auth::OAuth(cfg),
        allowed_hosts: AllowedHosts::Loopback,
    };
    serve(build_router(skills, config, None).unwrap()).await
}

fn token(kid: &str, claims: Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    encode(&header, &claims, &EncodingKey::from_rsa_pem(KEY).unwrap()).unwrap()
}

fn claims() -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    json!({"iss": ISSUER, "aud": AUDIENCE, "exp": now + 600, "scp": "openid mcp.access"})
}

async fn list(base: &str, bearer: Option<&str>) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "skills/list")
        .json(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "skills/list", "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
            }}}),
        );
    if let Some(b) = bearer {
        req = req.bearer_auth(b);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn publishes_protected_resource_metadata() {
    let base = spawn_server().await;
    for path in ["", "/mcp"] {
        let url = format!("{base}/.well-known/oauth-protected-resource{path}");
        let body: Value = reqwest::get(url).await.unwrap().json().await.unwrap();
        assert_eq!(body["resource"], format!("{base}/mcp"));
        assert_eq!(body["authorization_servers"], json!([ISSUER]));
        assert_eq!(
            body["scopes_supported"],
            json!(["api://client-id/mcp.access"])
        );
    }
}

#[tokio::test]
async fn unauthorized_points_to_metadata() {
    let base = spawn_server().await;
    let resp = list(&base, None).await;
    assert_eq!(resp.status(), 401);
    assert_eq!(
        resp.headers()["www-authenticate"],
        format!(
            r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource", scope="api://client-id/mcp.access""#
        )
    );
}

#[tokio::test]
async fn accepts_valid_token() {
    let base = spawn_server().await;
    assert_eq!(
        list(&base, Some(&token("test-key", claims())))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn rejects_invalid_tokens() {
    let base = spawn_server().await;
    let with = |k: &str, v: Value| {
        let mut c = claims();
        c[k] = v;
        token("test-key", c)
    };
    let hs256 = encode(
        &Header {
            kid: Some("test-key".into()),
            ..Header::new(Algorithm::HS256)
        },
        &claims(),
        &EncodingKey::from_secret(b"secret").unwrap(),
    )
    .unwrap();
    let cases = [
        ("wrong audience", with("aud", json!("other"))),
        ("wrong issuer", with("iss", json!("https://evil.test"))),
        ("missing scope", with("scp", json!("openid"))),
        ("expired", with("exp", json!(1))),
        ("unknown kid", token("other-key", claims())),
        ("HS256 forgery", hs256),
        ("garbage", "not.a.jwt".into()),
    ];
    for (name, t) in cases {
        assert_eq!(list(&base, Some(&t)).await.status(), 401, "{name}");
    }
}

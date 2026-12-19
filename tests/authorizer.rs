//! The API Gateway authorizer decision (static token and Entra ID against a fake Entra).

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp as now};
use serde_json::{Value, json};
use skills_server::{Authorizer, BearerToken, Decision, EntraConfig, Identity};
use tokio::sync::Notify;

const TOKEN: &str = "test-token-123";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

const KEY1_PEM: &[u8] = include_bytes!("fixtures/entra/key1.pem");
const KEY2_PEM: &[u8] = include_bytes!("fixtures/entra/key2.pem");
const KEY1_JWK: &str = include_str!("fixtures/entra/key1.jwk.json");
const KEY2_JWK: &str = include_str!("fixtures/entra/key2.jwk.json");
const ISSUER: &str = "https://login.test/tid/v2.0";
const CLIENT_ID: &str = "api-client";
const ROLE: &str = "Skills.Reader";

/// How the fake `/keys` endpoint answers.
#[derive(Clone)]
enum KeysMode {
    Serve,
    /// Answers `500` after the delay.
    Fail(Duration),
    /// Serves the keys once notified.
    Block(Arc<Notify>),
}

/// Fake Entra: `/keys` serves `keys` as `mode` says and counts hits.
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
        authorize_url: String::new(),
        token_url: String::new(),
        client_id: CLIENT_ID.into(),
        required_role: ROLE.into(),
        scope: String::new(),
    }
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

fn authorizer(entra_base: &str) -> Authorizer {
    Authorizer::new(
        Some(BearerToken::new(TOKEN.into()).unwrap()),
        Some(entra_config(entra_base)),
    )
    .unwrap()
}

async fn both() -> (FakeEntra, Arc<Authorizer>) {
    let entra = fake_entra().await;
    let auth = Arc::new(authorizer(&entra.base));
    (entra, auth)
}

async fn decide(auth: &Authorizer, token: &str) -> Decision {
    auth.decide(Some(&format!("Bearer {token}"))).await
}

fn is_allowed(decision: &Decision) -> bool {
    matches!(decision, Decision::Allow(_))
}

#[tokio::test]
async fn a_token_without_a_header_is_unauthorized() {
    let (_entra, auth) = both().await;
    assert_eq!(auth.decide(None).await, Decision::Unauthorized);
    assert_eq!(auth.decide(Some("Basic abc")).await, Decision::Unauthorized);
}

#[tokio::test]
async fn static_token_must_match_exactly() {
    let (_entra, auth) = both().await;
    assert_eq!(
        decide(&auth, TOKEN).await,
        Decision::Allow(Identity::Static)
    );
    for bad in ["wrong", "test-token-12", "test-token-1234", ""] {
        assert_eq!(decide(&auth, bad).await, Decision::Unauthorized, "{bad:?}");
    }
}

#[tokio::test]
async fn entra_token_with_role_is_allowed_with_its_identity() {
    let entra = fake_entra().await;
    let auth = Authorizer::new(None, Some(entra_config(&entra.base))).unwrap();
    let mut c = claims();
    c["oid"] = json!("oid-1");
    c["preferred_username"] = json!("ada@example.test");
    let Decision::Allow(Identity::Entra(user)) = decide(&auth, &sign(&c)).await else {
        panic!("expected an Entra identity");
    };
    assert_eq!(user.oid.as_deref(), Some("oid-1"));
    assert_eq!(user.username.as_deref(), Some("ada@example.test"));
}

#[tokio::test]
async fn entra_token_without_role_is_forbidden() {
    let (_entra, auth) = both().await;
    let mut other_role = claims();
    other_role["roles"] = json!(["Other"]);
    for c in [other_role, no_roles()] {
        assert_eq!(decide(&auth, &sign(&c)).await, Decision::Forbidden);
    }
}

#[tokio::test]
async fn invalid_entra_tokens_are_unauthorized() {
    let (_entra, auth) = both().await;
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
        ("not a jwt", "not-a-jwt".into()),
    ];
    for (name, token) in cases {
        assert_eq!(
            decide(&auth, &token).await,
            Decision::Unauthorized,
            "{name}"
        );
    }
}

#[tokio::test]
async fn without_a_static_token_only_entra_is_accepted() {
    let entra = fake_entra().await;
    let auth = Authorizer::new(None, Some(entra_config(&entra.base))).unwrap();
    assert_eq!(decide(&auth, TOKEN).await, Decision::Unauthorized);
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
}

#[tokio::test]
async fn jwks_is_fetched_lazily_and_cached() {
    let (entra, auth) = both().await;
    assert!(is_allowed(&decide(&auth, TOKEN).await));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 0);
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unknown_kid_triggers_one_rate_limited_refetch() {
    let (entra, auth) = both().await;
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);

    entra.state.keys.lock().unwrap().push(jwk(KEY2_JWK));
    let key2 = sign_with(&claims(), "key2", KEY2_PEM);
    assert!(is_allowed(&decide(&auth, &key2).await));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);

    let key3 = sign_with(&claims(), "key3", KEY2_PEM);
    assert_eq!(decide(&auth, &key3).await, Decision::Unauthorized);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn jwks_outage_is_unavailable_but_static_token_works() {
    let auth = authorizer(&closed_url().await);
    assert_eq!(decide(&auth, &sign(&claims())).await, Decision::Unavailable);
    assert!(is_allowed(&decide(&auth, TOKEN).await));
}

#[tokio::test]
async fn failed_first_fetch_is_rate_limited() {
    let (entra, auth) = both().await;
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::ZERO);
    assert_eq!(decide(&auth, &sign(&claims())).await, Decision::Unavailable);
    assert_eq!(decide(&auth, &sign(&claims())).await, Decision::Unavailable);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_requests_share_one_failed_fetch() {
    let (entra, auth) = both().await;
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::from_millis(500));
    let token = sign(&claims());
    let all = tokio::join!(
        decide(&auth, &token),
        decide(&auth, &token),
        decide(&auth, &token),
        decide(&auth, &token),
        decide(&auth, &token),
    );
    assert_eq!(all.0, Decision::Unavailable);
    assert_eq!(all.4, Decision::Unavailable);
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_refetch_keeps_cached_keys() {
    let (entra, auth) = both().await;
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    *entra.state.mode.lock().unwrap() = KeysMode::Fail(Duration::ZERO);
    let key2 = sign_with(&claims(), "key2", KEY2_PEM);
    assert_eq!(decide(&auth, &key2).await, Decision::Unavailable);
    assert_eq!(decide(&auth, &key2).await, Decision::Unavailable);
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    assert_eq!(entra.state.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn fetch_does_not_delay_a_cached_key() {
    let (entra, auth) = both().await;
    assert!(is_allowed(&decide(&auth, &sign(&claims())).await));
    let release = Arc::new(Notify::new());
    *entra.state.mode.lock().unwrap() = KeysMode::Block(release.clone());
    let pending = tokio::spawn({
        let auth = auth.clone();
        async move { decide(&auth, &sign_with(&claims(), "key2", KEY2_PEM)).await }
    });
    while entra.state.hits.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Well under the 5 s the blocked fetch takes to time out.
    let token = sign(&claims());
    let cached = tokio::time::timeout(Duration::from_secs(2), decide(&auth, &token)).await;
    assert!(is_allowed(&cached.unwrap()));
    release.notify_one();
    assert_eq!(pending.await.unwrap(), Decision::Unauthorized);
}

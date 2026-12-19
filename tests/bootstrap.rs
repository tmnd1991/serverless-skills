//! `lambda/bootstrap`, the Lambda entry script, against a fake Secrets Manager
//! and a stub server that records its environment.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN_ARN: &str = "arn:aws:secretsmanager:eu-west-1:123456789012:secret:token-AbCdEf";
const KEY_ARN: &str = "arn:aws:secretsmanager:eu-west-1:123456789012:secret:key-GhIjKl";
const TOKEN: &str = "fetchedToken123";
const KEY: &str = "fetchedKey0123456789abcdefghijklmnop";
const SECRET_ACCESS_KEY: &str = "fake/secret+access=key";
const SESSION_TOKEN: &str = "fake/session+token==";

/// How the fake answers a request for the signing key. The token always works.
#[derive(Clone, Copy)]
enum KeyAnswer {
    Value(&'static str),
    Denied,
    Never,
}

struct Request {
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone)]
struct Fake {
    key: KeyAnswer,
    requests: Arc<Mutex<Vec<Request>>>,
}

async fn get_secret_value(
    State(fake): State<Fake>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    let body: Value = serde_json::from_str(&body).unwrap();
    let arn = body["SecretId"].as_str().unwrap().to_owned();
    let version = body["VersionId"].clone();
    fake.requests
        .lock()
        .unwrap()
        .push(Request { headers, body });
    let value = match fake.key {
        _ if arn == TOKEN_ARN => TOKEN,
        KeyAnswer::Value(value) => value,
        KeyAnswer::Denied => {
            let error = json!({"__type": "AccessDeniedException", "Message": SESSION_TOKEN});
            return (StatusCode::BAD_REQUEST, error.to_string());
        }
        KeyAnswer::Never => std::future::pending().await,
    };
    let answer = json!({
        "ARN": arn, "CreatedDate": 1.5, "Name": "n", "SecretString": value,
        "VersionId": version, "VersionStages": ["AWSCURRENT"],
    });
    (StatusCode::OK, answer.to_string())
}

struct Run {
    output: Output,
    /// Process ID of the script.
    pid: u32,
    /// The environment the stub server saw; `None` when it never started.
    server_env: Option<String>,
    requests: Vec<Request>,
}

impl Run {
    fn stderr(&self) -> String {
        String::from_utf8(self.output.stderr.clone()).unwrap()
    }

    /// The start failed before the server ran, and stderr names `cause`.
    fn assert_not_started(&self, cause: &str) {
        assert!(!self.output.status.success());
        assert_eq!(self.server_env, None);
        assert!(self.stderr().contains(cause), "{}", self.stderr());
    }

    fn assert_no_leak(&self) {
        let stdout = String::from_utf8(self.output.stdout.clone()).unwrap();
        for secret in [TOKEN, KEY, SECRET_ACCESS_KEY, SESSION_TOKEN] {
            assert!(!stdout.contains(secret), "{stdout}");
            assert!(!self.stderr().contains(secret), "{}", self.stderr());
        }
    }
}

/// A Lambda task root whose `binary` writes its environment to `env`.
fn task_root(binary: &str) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let server = root.path().join(binary);
    fs::write(
        &server,
        "#!/bin/bash\n{ env; echo \"STUB_PID=$$\"; } > \"$LAMBDA_TASK_ROOT/env\"\n",
    )
    .unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
    root
}

async fn run(key: KeyAnswer, unset: Option<&'static str>) -> Run {
    run_binary(None, key, unset).await
}

/// `binary` is `LAMBDA_BINARY`; `None` leaves it unset, as for the server.
async fn run_binary(
    binary: Option<&'static str>,
    key: KeyAnswer,
    unset: Option<&'static str>,
) -> Run {
    let fake = Fake {
        key,
        requests: Arc::default(),
    };
    let app = Router::new()
        .route("/", post(get_secret_value))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let root = task_root(binary.unwrap_or("skills-server"));
    let mut script = Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("lambda/bootstrap"));
    script
        .env("LAMBDA_TASK_ROOT", root.path())
        .env("AWS_REGION", "eu-west-1")
        .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
        .env("AWS_SECRET_ACCESS_KEY", SECRET_ACCESS_KEY)
        .env("AWS_SESSION_TOKEN", SESSION_TOKEN)
        .env("AWS_ENDPOINT_URL_SECRETS_MANAGER", endpoint)
        .env("MCP_BEARER_TOKEN_SECRET_ARN", TOKEN_ARN)
        .env("MCP_BEARER_TOKEN_SECRET_VERSION", "token-v1")
        .env("BUNDLE_SIGNING_KEY_SECRET_ARN", KEY_ARN)
        .env("BUNDLE_SIGNING_KEY_SECRET_VERSION", "key-v1");
    if let Some(binary) = binary {
        script.env("LAMBDA_BINARY", binary);
    }
    if let Some(name) = unset {
        script.env_remove(name);
    }
    let child = script
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    Run {
        output,
        pid,
        server_env: fs::read_to_string(root.path().join("env")).ok(),
        requests: std::mem::take(&mut *fake.requests.lock().unwrap()),
    }
}

#[tokio::test]
async fn server_gets_only_the_signing_key_at_the_configured_version() {
    let run = run(KeyAnswer::Value(KEY), None).await;
    assert!(run.output.status.success(), "{}", run.stderr());
    let env = run.server_env.as_deref().unwrap();
    let has = |line: String| env.lines().any(|l| l == line);
    assert!(has(format!("BUNDLE_SIGNING_KEY={KEY}")));
    assert!(!env.contains("MCP_BEARER_TOKEN="), "{env}");
    // The server replaced the script, so it gets the signals Lambda sends.
    assert!(has(format!("STUB_PID={}", run.pid)));

    let bodies: Vec<Value> = run.requests.iter().map(|r| r.body.clone()).collect();
    assert_eq!(
        bodies,
        [json!({"SecretId": KEY_ARN, "VersionId": "key-v1"})]
    );
    for request in &run.requests {
        let header = |name| request.headers[name].to_str().unwrap();
        assert_eq!(header("x-amz-target"), "secretsmanager.GetSecretValue");
        assert_eq!(header("content-type"), "application/x-amz-json-1.1");
        assert_eq!(header("x-amz-security-token"), SESSION_TOKEN);
        let auth = header("authorization");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"));
        assert!(auth.contains("/eu-west-1/secretsmanager/aws4_request"));
    }
    run.assert_no_leak();
}

#[tokio::test]
async fn authorizer_gets_only_the_bearer_token() {
    let run = run_binary(Some("authorizer"), KeyAnswer::Value(KEY), None).await;
    assert!(run.output.status.success(), "{}", run.stderr());
    let env = run.server_env.as_deref().unwrap();
    assert!(
        env.lines()
            .any(|l| l == format!("MCP_BEARER_TOKEN={TOKEN}"))
    );
    assert!(!env.contains("BUNDLE_SIGNING_KEY="), "{env}");
    let bodies: Vec<Value> = run.requests.iter().map(|r| r.body.clone()).collect();
    assert_eq!(
        bodies,
        [json!({"SecretId": TOKEN_ARN, "VersionId": "token-v1"})]
    );
    run.assert_no_leak();
}

#[tokio::test]
async fn unknown_binary_does_not_start() {
    let run = run_binary(Some("other"), KeyAnswer::Value(KEY), None).await;
    run.assert_not_started("unknown LAMBDA_BINARY: other");
    assert!(run.requests.is_empty());
}

#[tokio::test]
async fn denied_secret_stops_the_start_and_is_named() {
    let run = run(KeyAnswer::Denied, None).await;
    run.assert_not_started(KEY_ARN);
    assert!(run.stderr().contains("AccessDeniedException"));
    run.assert_no_leak();
}

#[tokio::test]
async fn empty_secret_stops_the_start_and_is_named() {
    let run = run(KeyAnswer::Value(""), None).await;
    run.assert_not_started(KEY_ARN);
}

#[tokio::test]
async fn secret_that_never_answers_does_not_hang_the_start() {
    let start = Instant::now();
    let run = run(KeyAnswer::Never, None).await;
    let elapsed = start.elapsed();
    run.assert_not_started(KEY_ARN);
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
}

#[tokio::test]
async fn missing_variable_stops_the_start_and_is_named() {
    for (binary, name) in [
        (None, "BUNDLE_SIGNING_KEY_SECRET_ARN"),
        (None, "BUNDLE_SIGNING_KEY_SECRET_VERSION"),
        (Some("authorizer"), "MCP_BEARER_TOKEN_SECRET_ARN"),
        (Some("authorizer"), "MCP_BEARER_TOKEN_SECRET_VERSION"),
    ] {
        let run = run_binary(binary, KeyAnswer::Value(KEY), Some(name)).await;
        run.assert_not_started(name);
        assert!(run.requests.is_empty());
    }
}

/// Bash opens `<(...)` and `>(...)` through `/dev/fd`, which Lambda does not
/// have. This machine does, so running the script here cannot show it.
#[test]
fn script_does_not_need_dev_fd() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("lambda/bootstrap");
    let script = fs::read_to_string(path).unwrap();
    let code = script.lines().filter(|l| !l.trim_start().starts_with('#'));
    for line in code {
        for construct in ["<(", ">(", "/dev/"] {
            assert!(!line.contains(construct), "{line}");
        }
    }
}

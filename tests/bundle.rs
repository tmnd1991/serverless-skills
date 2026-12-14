//! `GET /bundle/{name}`, the block appended to `SKILL.md` and the `bundle://<name>`
//! resource it points to, whose signed link downloads the skill without a bearer token.

mod common;
use common::copy_dir;

use std::{
    io::Read,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use flate2::read::GzDecoder;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skills_server::{
    AllowedHosts, AppConfig, ArchiveConfig, Auth, BearerToken, BoxFuture, BundleConfig, Catalog,
    Fetched, RefreshConfig, Refresher, SigningKey, SkillSource, build_router, load_catalog,
    load_catalogs,
};

const TOKEN: &str = "test-token-123";
const PROTOCOL: &str = "2026-07-28";
const KEY: &str = "0123456789abcdef0123456789abcdef";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/skills")
}

async fn spawn(refresher: Option<Arc<Refresher>>) -> String {
    spawn_with(load_catalog(&fixtures()).unwrap(), refresher).await
}

async fn spawn_with(skills: Arc<Catalog>, refresher: Option<Arc<Refresher>>) -> String {
    spawn_allowing(AllowedHosts::Any, skills, refresher).await
}

async fn spawn_allowing(
    allowed_hosts: AllowedHosts,
    skills: Arc<Catalog>,
    refresher: Option<Arc<Refresher>>,
) -> String {
    let app = build_router(
        skills,
        AppConfig {
            auth: Auth::Static(BearerToken::new(TOKEN.into()).unwrap()),
            allowed_hosts,
            bundle: BundleConfig {
                key: SigningKey::new(KEY.into()).unwrap(),
                ttl_secs: NonZeroU64::new(300).unwrap(),
            },
        },
        refresher,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A JSON-RPC call with the bearer token, as a client behind a proxy sends it.
async fn call(base: &str, method: &str, uri: &str) -> Value {
    call_at(&format!("{base}/mcp"), method, uri).await
}

async fn call_at(endpoint: &str, method: &str, uri: &str) -> Value {
    send(endpoint, method, uri, "example.test", "https")
        .await
        .json()
        .await
        .unwrap()
}

async fn send(
    endpoint: &str,
    method: &str,
    uri: &str,
    host: &str,
    proto: &str,
) -> reqwest::Response {
    reqwest::Client::new()
        .post(endpoint)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .header("Mcp-Name", uri)
        .header("Host", host)
        .header("X-Forwarded-Proto", proto)
        .bearer_auth(TOKEN)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method,
            "params": {
                "uri": uri,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
                },
            },
        }))
        .send()
        .await
        .unwrap()
}

async fn read(base: &str, uri: &str) -> String {
    let body = call(base, "resources/read", uri).await;
    body["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text in {body}"))
        .to_owned()
}

fn stored(skill: &str, path: &str) -> String {
    std::fs::read_to_string(fixtures().join(skill).join(path)).unwrap()
}

/// The signed URL inside the `bundle://` text, with the public host swapped for `base`.
fn signed_url(text: &str, base: &str) -> String {
    let start = text.find("\"https://example.test").expect("URL in command") + 1;
    let len = text[start..].find('"').unwrap();
    text[start..start + len].replacen("https://example.test", base, 1)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn sign(name: &str, exp: u64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_bytes()).unwrap();
    mac.update(format!("{name}\n{exp}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn status(url: &str) -> u16 {
    reqwest::get(url).await.unwrap().status().as_u16()
}

struct Entry {
    path: String,
    mode: u32,
    bytes: Vec<u8>,
}

fn unpack(gz: &[u8]) -> Vec<Entry> {
    let mut archive = tar::Archive::new(GzDecoder::new(gz));
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            Entry {
                path: entry.path().unwrap().to_string_lossy().into_owned(),
                mode: entry.header().mode().unwrap(),
                bytes,
            }
        })
        .collect()
}

#[tokio::test]
async fn shell_syntax_never_reaches_the_download_command() {
    let endpoint = format!("{}/mcp", spawn(None).await);
    for (host, proto) in [("a$(id).test", "https"), ("example.test", "$(id)https")] {
        let resp = send(
            &endpoint,
            "resources/read",
            "bundle://scripted",
            host,
            proto,
        )
        .await;
        assert_eq!(resp.status(), 400, "{host} {proto}");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("curl"), "{body}");
    }
}

#[tokio::test]
async fn routes_that_build_no_url_accept_any_host() {
    let hosts = AllowedHosts::List(vec!["example.test".into()]);
    let base = spawn_allowing(hosts, load_catalog(&fixtures()).unwrap(), None).await;
    let exp = unix_now() + 60;
    let sig = sign("scripted", exp);
    for path in [
        "/healthz",
        "/version",
        &format!("/bundle/scripted?exp={exp}&sig={sig}"),
    ] {
        assert_eq!(status(&format!("{base}{path}")).await, 200, "{path}");
    }
}

#[tokio::test]
async fn bundle_link_downloads_the_skill_with_modes() {
    let base = spawn(None).await;
    let text = read(&base, "skill://scripted/SKILL.md").await;

    let original = stored("scripted", "SKILL.md");
    assert!(text.starts_with(&original), "{text}");
    assert!(text.contains("`bundle://scripted`"));
    assert!(
        !text.contains("exp="),
        "SKILL.md must not hold the signed link"
    );
    assert_eq!(text, read(&base, "skill://scripted/SKILL.md").await);

    let command = read(&base, "bundle://scripted").await;
    assert!(command.contains("\"https://example.test/bundle/scripted?exp="));
    assert!(command.contains("tar -xzf .tmp-skills/scripted.tgz -C .tmp-skills"));
    assert!(command.contains(".tmp-skills/skills/scripted/"));

    let resp = reqwest::get(signed_url(&command, &base)).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "application/gzip");
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let mut entries = unpack(&resp.bytes().await.unwrap());
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let got: Vec<_> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.mode, e.bytes.as_slice()))
        .collect();
    assert_eq!(
        got,
        [
            ("skills/scripted/SKILL.md", 0o644, original.as_bytes()),
            (
                "skills/scripted/scripts/run.sh",
                0o755,
                stored("scripted", "scripts/run.sh").as_bytes()
            ),
        ]
    );
}

#[tokio::test]
async fn expired_link_is_refused() {
    let base = spawn(None).await;
    let exp = unix_now() - 1;
    let sig = sign("scripted", exp);
    assert_eq!(
        status(&format!("{base}/bundle/scripted?exp={exp}&sig={sig}")).await,
        403
    );
    let exp = unix_now() + 60;
    let sig = sign("scripted", exp);
    assert_eq!(
        status(&format!("{base}/bundle/scripted?exp={exp}&sig={sig}")).await,
        200
    );
}

#[tokio::test]
async fn tampered_link_is_refused() {
    let base = spawn(None).await;
    let exp = unix_now() + 60;
    let sig = sign("scripted", exp);
    let flipped = format!(
        "{}{}",
        if sig.starts_with('0') { '1' } else { '0' },
        &sig[1..]
    );
    for url in [
        format!("{base}/bundle/single?exp={exp}&sig={sig}"),
        format!("{base}/bundle/scripted?exp={}&sig={sig}", exp + 1),
        format!("{base}/bundle/scripted?exp={exp}&sig={flipped}"),
        format!("{base}/bundle/scripted?exp={exp}"),
        format!("{base}/bundle/scripted?sig={sig}"),
        format!("{base}/bundle/scripted?exp=abc&sig={sig}"),
        format!("{base}/bundle/scripted"),
    ] {
        let resp = reqwest::get(&url).await.unwrap();
        assert_eq!(resp.status(), 403, "{url}");
        assert!(resp.bytes().await.unwrap().is_empty(), "{url}");
    }
}

#[tokio::test]
async fn unknown_skill_is_not_found() {
    let base = spawn(None).await;
    let exp = unix_now() + 60;
    let sig = sign("nope", exp);
    assert_eq!(
        status(&format!("{base}/bundle/nope?exp={exp}&sig={sig}")).await,
        404
    );
}

#[tokio::test]
async fn single_file_skill_gets_no_block() {
    let base = spawn(None).await;
    let text = read(&base, "skill://single/SKILL.md").await;
    assert_eq!(text, stored("single", "SKILL.md"));
}

#[tokio::test]
async fn other_resources_are_unchanged() {
    let base = spawn(None).await;
    let text = read(&base, "skill://scripted/scripts/run.sh").await;
    assert_eq!(text, stored("scripted", "scripts/run.sh"));
}

struct CountingSource {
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
            copy_dir(&fixtures(), &dest);
            Ok(Fetched::Updated {
                etag: "v1".into(),
                bytes: 0,
            })
        })
    }
}

#[tokio::test]
async fn bundle_route_needs_no_token_and_does_not_refresh() {
    let work = tempfile::tempdir().unwrap();
    let source = Arc::new(CountingSource {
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
            wait: Duration::from_millis(100),
            task_timeout: Duration::from_secs(1),
            start_timeout: Duration::from_secs(1),
        },
    )
    .await
    .unwrap();
    let base = spawn_with(skills, Some(refresher)).await;
    let exp = unix_now() + 60;
    let sig = sign("scripted", exp);
    assert_eq!(
        status(&format!("{base}/bundle/scripted?exp={exp}&sig={sig}")).await,
        200
    );
    // Only the cold start fetched.
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn listed_size_and_digest_match_the_served_skill_md() {
    let base = spawn(None).await;
    for name in ["scripted", "single"] {
        let uri = format!("skill://{name}/SKILL.md");
        let served = read(&base, &uri).await;
        let got = call(&base, "skills/get", &uri).await;
        let entry = got["result"]["skill"]["resources"]
            .as_array()
            .unwrap_or_else(|| panic!("no resources in {got}"))
            .iter()
            .find(|f| f["uri"] == uri)
            .unwrap()
            .clone();
        assert_eq!(entry["size"], served.len(), "{name}");
        let digest: String = Sha256::digest(served.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(entry["digest"], format!("sha256:{digest}"), "{name}");

        let listed = call(&base, "resources/list", &uri).await;
        let resource = listed["result"]["resources"]
            .as_array()
            .unwrap_or_else(|| panic!("no resources in {listed}"))
            .iter()
            .find(|r| r["uri"] == uri)
            .unwrap();
        assert_eq!(resource["size"], served.len(), "{name}");
    }
}

#[tokio::test]
async fn single_file_skill_has_no_bundle_resource() {
    let base = spawn(None).await;
    let body = call(&base, "resources/read", "bundle://single").await;
    assert!(body["error"].is_object(), "{body}");
}

#[tokio::test]
async fn skills_filter_hides_the_bundle_resource() {
    let base = spawn(None).await;
    let endpoint = format!("{base}/mcp?skills=single");
    let body = call_at(&endpoint, "resources/read", "bundle://scripted").await;
    assert!(body["error"].is_object(), "{body}");
}

#[tokio::test]
async fn a_bundle_is_built_from_the_directory_of_the_skillset_that_serves_it() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    copy_dir(&fixtures().join("single"), &one.path().join("single"));
    copy_dir(&fixtures().join("scripted"), &two.path().join("scripted"));
    for (dir, name) in [(&one, "one"), (&two, "two")] {
        std::fs::write(
            dir.path().join("skillset.yaml"),
            format!("manifestVersion: 1\nname: {name}\nversion: 1\n"),
        )
        .unwrap();
    }
    let catalog = load_catalogs(&[one.path().into(), two.path().into()]).unwrap();
    let base = spawn_with(catalog, None).await;

    let command = read(&base, "bundle://scripted").await;
    let url = signed_url(&command, &base);
    let body = reqwest::get(&url).await.unwrap().bytes().await.unwrap();
    let paths: Vec<String> = unpack(&body).into_iter().map(|e| e.path).collect();
    assert!(
        paths.contains(&"skills/scripted/scripts/run.sh".to_owned()),
        "{paths:?}"
    );

    // The skill of the other skillset comes from the other directory.
    let exp = unix_now() + 60;
    let sig = sign("single", exp);
    let url = format!("{base}/bundle/single?exp={exp}&sig={sig}");
    let body = reqwest::get(&url).await.unwrap().bytes().await.unwrap();
    let paths: Vec<String> = unpack(&body).into_iter().map(|e| e.path).collect();
    assert_eq!(paths, ["skills/single/SKILL.md"]);
}

#[tokio::test]
async fn a_nested_skill_hidden_by_the_manifest_is_left_out_of_the_bundle() {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixtures().join("scripted"), &dir.path().join("scripted"));
    let nested = dir.path().join("scripted").join("inner");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        nested.join("SKILL.md"),
        "---\nname: inner\ndescription: hidden\n---\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("skillset.yaml"),
        "manifestVersion: 1\nname: one\nversion: 1\nskills: ['!inner']\n",
    )
    .unwrap();
    let base = spawn_with(load_catalog(dir.path()).unwrap(), None).await;

    let exp = unix_now() + 60;
    let sig = sign("scripted", exp);
    let url = format!("{base}/bundle/scripted?exp={exp}&sig={sig}");
    let body = reqwest::get(&url).await.unwrap().bytes().await.unwrap();
    let paths: Vec<String> = unpack(&body).into_iter().map(|e| e.path).collect();
    assert!(
        paths.contains(&"skills/scripted/scripts/run.sh".to_owned()),
        "{paths:?}"
    );
    assert!(paths.iter().all(|p| !p.contains("inner")), "{paths:?}");
}

#[tokio::test]
async fn a_skill_lists_only_the_files_a_client_can_read() {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixtures().join("scripted"), &dir.path().join("scripted"));
    let nested = dir.path().join("scripted").join("inner");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        nested.join("SKILL.md"),
        "---\nname: inner\ndescription: nested\n---\n",
    )
    .unwrap();
    let base = spawn_with(load_catalog(dir.path()).unwrap(), None).await;

    let uri = "skill://scripted/SKILL.md";
    let lists_inner = |body: Value| body.to_string().contains("skill://scripted/inner/SKILL.md");
    let all = call(&base, "skills/get", uri).await;
    assert!(lists_inner(all));
    let filtered = call_at(&format!("{base}/mcp?skills=!inner"), "skills/get", uri).await;
    assert!(
        filtered.to_string().contains("scripts/run.sh"),
        "{filtered}"
    );
    assert!(!lists_inner(filtered));
}

/// A copy of the `scripted` skill plus a file of `blob`.
fn scripted_with(blob: &[u8]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixtures().join("scripted"), &dir.path().join("scripted"));
    std::fs::write(dir.path().join("scripted/blob.bin"), blob).unwrap();
    dir
}

#[tokio::test]
async fn a_bundle_over_the_lambda_response_limit_is_advised_against() {
    // Hash output does not compress.
    let blob: Vec<u8> = (0..160_000_u32)
        .flat_map(|i| Sha256::digest(i.to_le_bytes()).to_vec())
        .collect();
    let dir = scripted_with(&blob);
    let base = spawn_with(load_catalog(dir.path()).unwrap(), None).await;

    let uri = "skill://scripted/SKILL.md";
    let text = read(&base, uri).await;
    assert!(text.contains("Do not try to download them"), "{text}");
    assert!(!text.contains("bundle://"), "{text}");
    let body = call(&base, "resources/read", "bundle://scripted").await;
    assert!(body["error"].is_object(), "{body}");

    let listed = call(&base, "skills/get", uri).await;
    let digest: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(listed.to_string().contains(&digest), "{listed}");
}

#[tokio::test]
async fn large_files_that_compress_below_the_limit_keep_the_link() {
    let dir = scripted_with(&vec![b'x'; 5_000_000]);
    let base = spawn_with(load_catalog(dir.path()).unwrap(), None).await;

    let text = read(&base, "skill://scripted/SKILL.md").await;
    assert!(text.contains("bundle://scripted"), "{text}");
}

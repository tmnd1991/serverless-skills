//! MCP server that exposes a folder of Agent Skills (SEP-2640) over
//! Streamable HTTP, protected by a static bearer token, Entra ID, or both.
//!
//! The crate is split into a library (this file) and a thin binary so that
//! integration tests can build the exact same router the Lambda runs.

mod auth;
mod bundle;
mod catalog;
mod entra;
mod filter;
mod http;
mod oauth;
mod skillset;
mod source;

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        GetSkillRequestParams, GetSkillResult, Implementation, ListResourcesResult,
        ListSkillsResult, PaginatedRequestParams, ReadResourceDirectoryRequestParams,
        ReadResourceDirectoryResult, ReadResourceRequestParams, ReadResourceResponse,
        ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig, Skill,
        SkillResource, SkillResources,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use tokio::{sync::watch, time::Instant};

use crate::auth::Caller;
pub use crate::auth::{Auth, BearerToken};
use crate::bundle::Bundles;
pub use crate::bundle::{BundleConfig, SigningKey};
pub use crate::catalog::Catalog;
pub use crate::entra::EntraConfig;
use crate::filter::{SkillFilter, Visible};
use crate::http::base_url;
pub use crate::source::{BoxFuture, S3Source, SkillSource};

/// Git commit the binary was built from (`GIT_SHA` at compile time, set by
/// `scripts/build.sh`), or `"unknown"`.
pub const GIT_SHA: &str = match option_env!("GIT_SHA") {
    Some(sha) => sha,
    None => "unknown",
};

/// MCP handler backed by a [`Catalog`] loaded once at startup.
#[derive(Clone)]
struct SkillServer {
    catalog: Arc<Catalog>,
    bundles: Arc<Bundles>,
}

impl SkillServer {
    fn new(catalog: Arc<Catalog>, bundles: Arc<Bundles>) -> Self {
        Self { catalog, bundles }
    }
}

impl ServerHandler for SkillServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_tools()
                .enable_skills_with_directory_read()
                .build(),
        )
        .with_server_info(Implementation::new(
            env!("CARGO_PKG_NAME"),
            format!("{}+{GIT_SHA}", env!("CARGO_PKG_VERSION")),
        ))
    }

    async fn list_skills(
        &self,
        _req: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        let mut skills = self.visible(&ctx)?.skills;
        skills.iter_mut().for_each(|s| self.fix_manifest(s));
        Ok(ListSkillsResult::with_all_items(skills))
    }

    async fn get_skill(
        &self,
        req: GetSkillRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        let mut skill = self
            .visible(&ctx)?
            .skills
            .into_iter()
            .find(|s| s.uri == req.uri)
            .ok_or_else(|| ErrorData::invalid_params(format!("unknown skill {}", req.uri), None))?;
        log_use(&ctx, "skills/get", &skill);
        self.fix_manifest(&mut skill);
        Ok(GetSkillResult::new(skill))
    }

    async fn read_resource_directory(
        &self,
        req: ReadResourceDirectoryRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        let visible = self.visible(&ctx)?;
        if !visible.allows_uri(&req.uri) {
            return Err(ErrorData::invalid_params(
                format!("not a directory: {}", req.uri),
                None,
            ));
        }
        let mut dir = self
            .catalog
            .unfiltered()
            .read_resource_directory(&req.uri)?;
        // A skill directory may contain a nested (possibly hidden) skill.
        dir.resources.retain(|r| visible.allows_uri(&r.uri));
        dir.resources.iter_mut().for_each(|r| self.fix_size(r));
        Ok(dir)
    }

    async fn list_resources(
        &self,
        _req: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let visible = self.visible(&ctx)?;
        let resources: Vec<Resource> = self
            .catalog
            .unfiltered()
            .resources()
            .into_iter()
            .filter(|r| visible.allows_uri(&r.uri))
            .map(|mut r| {
                self.fix_size(&mut r);
                r
            })
            .collect();
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        req: ReadResourceRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let visible = self.visible(&ctx)?;
        let mut content = match req.uri.strip_prefix("bundle://") {
            Some(name) => self.bundle_command(&ctx, &visible, name),
            None => visible
                .allows_uri(&req.uri)
                .then(|| self.catalog.unfiltered().read_resource(&req.uri))
                .flatten(),
        }
        .ok_or_else(|| ErrorData::resource_not_found(req.uri.clone(), None))?;
        // Reading a skill's SKILL.md is a use; reading its other files is not.
        if let Some(skill) = visible.skills.iter().find(|s| s.uri == req.uri) {
            log_use(&ctx, "resources/read", skill);
            if let Some(text) = self.augmented_manifest(&req.uri) {
                content.contents = vec![
                    ResourceContents::text(text, req.uri.clone()).with_mime_type("text/markdown"),
                ];
            }
        }
        Ok(content.into())
    }
}

impl SkillServer {
    /// The skills this request may see: the skill set, narrowed by the
    /// request's `?skills=` filter.
    fn visible(&self, ctx: &RequestContext<RoleServer>) -> Result<Visible, ErrorData> {
        let filter = match ctx.extensions.get::<axum::http::request::Parts>() {
            Some(parts) => SkillFilter::from_parts(parts)?,
            None => None,
        };
        let catalog = &self.catalog;
        Ok(Visible::new(
            catalog.unfiltered().skills(),
            &catalog.members(),
            filter.as_ref(),
        ))
    }

    /// The name of the skill whose `SKILL.md` is at `uri`.
    fn manifest_name(uri: &str) -> Option<&str> {
        uri.strip_prefix("skill://")?.strip_suffix("/SKILL.md")
    }

    /// Stored text of the `SKILL.md` at `uri`.
    fn manifest_text(&self, uri: &str) -> Option<String> {
        let result = self.catalog.unfiltered().read_resource(uri)?;
        result.contents.into_iter().find_map(|item| {
            if let ResourceContents::TextResourceContents { text, .. } = item {
                Some(text)
            } else {
                None
            }
        })
    }

    /// The text served for the `SKILL.md` at `uri` when its skill has a
    /// bundle, else `None` (the stored text is served as it is).
    fn augmented_manifest(&self, uri: &str) -> Option<String> {
        let name = Self::manifest_name(uri)?;
        self.bundles.augment(name, &self.manifest_text(uri)?)
    }

    /// Fix the size and digest of the skill's `SKILL.md` when it is augmented,
    /// so they match what `resources/read` serves.
    fn fix_manifest(&self, skill: &mut Skill) {
        if let SkillResources::Files(files) = &mut skill.resources
            && let Some(file) = files.iter_mut().find(|f| f.uri == skill.uri)
            && let Some(text) = self.augmented_manifest(&skill.uri)
        {
            *file = SkillResource::from_bytes(skill.uri.clone(), text.as_bytes());
        }
    }

    /// Fix `resource.size` when it describes a `SKILL.md` that is augmented.
    fn fix_size(&self, resource: &mut Resource) {
        if let Some(text) = self.augmented_manifest(&resource.uri) {
            resource.size = u64::try_from(text.len()).ok();
        }
    }

    /// The `bundle://<name>` resource: the download command with a fresh signed
    /// URL. It is outside `skill://<name>/`, because clients read only listed
    /// files there, and a fresh URL cannot match a listed digest.
    fn bundle_command(
        &self,
        ctx: &RequestContext<RoleServer>,
        visible: &Visible,
        name: &str,
    ) -> Option<ReadResourceResult> {
        if !visible.allows_uri(&format!("skill://{name}")) {
            return None;
        }
        let parts = ctx.extensions.get::<axum::http::request::Parts>()?;
        let text = self.bundles.command_doc(&base_url(&parts.headers), name)?;
        Some(ReadResourceResult::new(vec![
            ResourceContents::text(text, format!("bundle://{name}"))
                .with_mime_type("text/markdown"),
        ]))
    }
}

/// Log that the caller fetched `skill`, for usage stats.
fn log_use(ctx: &RequestContext<RoleServer>, method: &str, skill: &Skill) {
    let caller = ctx
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<Caller>());
    let (auth, user) = match caller {
        Some(Caller::Static) => ("static", None),
        Some(Caller::Entra(user)) => ("entra", Some(user)),
        None => ("unknown", None),
    };
    tracing::info!(
        method,
        skill = %skill.frontmatter.name,
        uri = %skill.uri,
        auth,
        oid = user.and_then(|u| u.oid.as_deref()),
        user = user.and_then(|u| u.username.as_deref()),
        "skill used"
    );
}

/// Which `Host` header values the MCP transport accepts.
#[derive(Debug, Clone, Default)]
pub enum AllowedHosts {
    /// rmcp's default: loopback only (`localhost`, `127.0.0.1`, `::1`).
    #[default]
    Loopback,
    /// Accept any host. Used behind a Lambda Function URL, whose hostname is
    /// only known after the function exists; the bearer token is the gate.
    Any,
    /// Accept exactly these hosts (optionally `host:port`).
    List(Vec<String>),
}

impl AllowedHosts {
    /// Parse the `MCP_ALLOWED_HOSTS` convention: unset/empty → loopback,
    /// `*` → any, otherwise a comma-separated list.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None | Some("") => Self::Loopback,
            Some("*") => Self::Any,
            Some(list) => Self::List(
                list.split(',')
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                    .map(String::from)
                    .collect(),
            ),
        }
    }
}

/// Runtime configuration for [`build_router`].
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// How clients authenticate to `/mcp`.
    pub auth: Auth,
    /// `Host` header values the MCP transport accepts.
    pub allowed_hosts: AllowedHosts,
    /// How `/bundle` URLs are signed. Always on.
    pub bundle: BundleConfig,
}

/// Load the skills and the optional `skillset.yaml` from `dir`. Call once at
/// startup.
pub fn load_catalog(dir: &Path) -> anyhow::Result<Arc<Catalog>> {
    Ok(Arc::new(Catalog::load(dir)?))
}

/// Timing knobs for [`Refresher`].
#[derive(Debug, Clone)]
pub struct RefreshConfig {
    /// Minimum time between two refresh starts. Zero checks on every request.
    pub interval: Duration,
    /// How long a request waits for an in-flight refresh before using the
    /// current skills.
    pub wait: Duration,
    /// Upper bound for one refresh (fetch + reload).
    pub task_timeout: Duration,
}

/// Keeps a [`Catalog`] in sync with a [`SkillSource`], driven by requests.
///
/// There is no timer: Lambda freezes between invocations. Instead each request
/// starts a refresh once `interval` has passed, waits up to `wait` for it, and
/// otherwise goes on with the current skills while the task keeps running
/// (and later requests wait on that same task rather than starting another).
pub struct Refresher {
    catalog: Arc<Catalog>,
    source: Arc<dyn SkillSource>,
    config: RefreshConfig,
    state: Mutex<RefreshState>,
}

struct RefreshState {
    etag: Option<String>,
    last_start: Instant,
    inflight: Option<watch::Receiver<bool>>,
}

impl Refresher {
    /// `etag` is the version `catalog` was loaded from.
    pub fn new(
        catalog: Arc<Catalog>,
        source: Arc<dyn SkillSource>,
        etag: Option<String>,
        config: RefreshConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            catalog,
            source,
            config,
            state: Mutex::new(RefreshState {
                etag,
                last_start: Instant::now(),
                inflight: None,
            }),
        })
    }

    /// Start a refresh if one is due, then wait (bounded) for the in-flight one.
    pub(crate) async fn maybe_refresh(self: &Arc<Self>) {
        let rx = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &state.inflight {
                Some(rx) => Some(rx.clone()),
                None if state.last_start.elapsed() >= self.config.interval => {
                    // Stamp the start, not the end, so a slow or failing
                    // source is retried once per interval, not per request.
                    state.last_start = Instant::now();
                    let (tx, rx) = watch::channel(false);
                    state.inflight = Some(rx.clone());
                    tokio::spawn(self.clone().run(state.etag.clone(), tx));
                    Some(rx)
                }
                None => None,
            }
        };
        if let Some(mut rx) = rx {
            let _ = tokio::time::timeout(self.config.wait, rx.wait_for(|done| *done)).await;
        }
    }

    async fn run(self: Arc<Self>, etag: Option<String>, done: watch::Sender<bool>) {
        let outcome = tokio::time::timeout(self.config.task_timeout, async {
            let Some(etag) = self.source.fetch(etag).await? else {
                return anyhow::Ok(None);
            };
            let catalog = self.catalog.clone();
            tokio::task::spawn_blocking(move || catalog.reload()).await??;
            Ok(Some(etag))
        })
        .await;

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match outcome {
            Ok(Ok(Some(etag))) => {
                tracing::info!(%etag, skills = self.catalog.skill_count(), "skills reloaded");
                state.etag = Some(etag);
            }
            Ok(Ok(None)) => tracing::debug!("skills unchanged"),
            Ok(Err(e)) => tracing::warn!(error = %format!("{e:#}"), "skills refresh failed"),
            Err(_) => tracing::warn!("skills refresh timed out"),
        }
        state.inflight = None;
        drop(state);
        done.send_replace(true);
    }
}

/// Build the axum app: `/healthz`, `/version` and `/bundle/{name}` (open; the
/// last one needs a signed URL), `/mcp` (authenticated),
/// and with Entra the OAuth discovery and pass-through routes (open).
///
/// With a `refresher`, `/mcp` requests that pass auth may refresh the skills.
pub fn build_router(
    skills: Arc<Catalog>,
    config: AppConfig,
    refresher: Option<Arc<Refresher>>,
) -> anyhow::Result<Router> {
    // The config struct is `#[non_exhaustive]`, so set fields on a default.
    let mut transport = StreamableHttpServerConfig::default();
    // Plain JSON responses: Lambda Function URLs buffer the response.
    transport.json_response = true;
    // Stateless only: every Lambda invocation may land on a new instance.
    transport.legacy_session_mode = false;
    transport.sse_keep_alive = None;
    transport.sse_retry = None;
    let transport = match config.allowed_hosts {
        AllowedHosts::Loopback => transport,
        AllowedHosts::Any => transport.disable_allowed_hosts(),
        AllowedHosts::List(hosts) => transport.with_allowed_hosts(hosts),
    };

    let bundles = Bundles::new(config.bundle, skills.unfiltered().clone());
    let served = bundles.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(SkillServer::new(skills.clone(), served.clone())),
        Arc::new(NeverSessionManager::default()),
        transport,
    );

    let mut protected = Router::new().route_service("/mcp", mcp);
    if let Some(refresher) = refresher {
        // Added before auth, so it runs after it (the last layer is outermost).
        protected = protected.route_layer(middleware::from_fn_with_state(refresher, refresh));
    }
    let gate = Arc::new(auth::Gate::new(config.auth)?);
    let oauth = gate.entra().cloned().map(oauth::routes);
    let protected = protected.route_layer(middleware::from_fn_with_state(gate, auth::require_auth));

    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/version", get(|| async { GIT_SHA }))
        .merge(bundle::routes(bundles))
        .merge(protected);
    Ok(router.merge(oauth.unwrap_or_default()))
}

async fn refresh(State(refresher): State<Arc<Refresher>>, req: Request, next: Next) -> Response {
    refresher.maybe_refresh().await;
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    /// Serves version `next` (a single skill of that name) after `delay`.
    struct FakeSource {
        root: PathBuf,
        next: Mutex<String>,
        delay: Duration,
        fail: bool,
        calls: AtomicUsize,
    }

    impl FakeSource {
        fn write(root: &Path, name: &str) {
            let _ = fs::remove_dir_all(root);
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(
                root.join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n---\n"),
            )
            .unwrap();
        }
    }

    impl SkillSource for FakeSource {
        fn root(&self) -> &Path {
            &self.root
        }

        fn fetch(&self, etag: Option<String>) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                anyhow::ensure!(!self.fail, "boom");
                let next = self.next.lock().unwrap().clone();
                if etag.as_deref() == Some(next.as_str()) {
                    return Ok(None);
                }
                Self::write(&self.root, &next);
                Ok(Some(next))
            })
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        source: Arc<FakeSource>,
        catalog: Arc<Catalog>,
        refresher: Arc<Refresher>,
    }

    /// Catalog loaded with skill `old`; the source will serve `new`.
    fn fixture(interval: Duration, delay: Duration, fail: bool) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        FakeSource::write(&root, "old");
        let catalog = load_catalog(&root).unwrap();
        let source = Arc::new(FakeSource {
            root,
            next: Mutex::new("new".into()),
            delay,
            fail,
            calls: AtomicUsize::new(0),
        });
        let refresher = Refresher::new(
            catalog.clone(),
            source.clone(),
            Some("old".into()),
            RefreshConfig {
                interval,
                wait: Duration::from_millis(200),
                task_timeout: Duration::from_secs(5),
            },
        );
        Fixture {
            _tmp: tmp,
            source,
            catalog,
            refresher,
        }
    }

    fn names(catalog: &Catalog) -> Vec<String> {
        catalog
            .unfiltered()
            .skills()
            .into_iter()
            .map(|s| s.frontmatter.name.to_string())
            .collect()
    }

    const DUE: Duration = Duration::from_millis(1);

    #[tokio::test]
    async fn fast_refresh_is_seen_by_the_same_request() {
        let f = fixture(DUE, Duration::ZERO, false);
        tokio::time::sleep(DUE).await;
        f.refresher.maybe_refresh().await;
        assert_eq!(names(&f.catalog), ["new"]);
    }

    #[tokio::test]
    async fn slow_refresh_serves_old_then_next_request_joins_it() {
        let f = fixture(Duration::from_secs(3600), Duration::from_millis(300), false);
        // Force the first refresh to be due.
        f.refresher.state.lock().unwrap().last_start -= Duration::from_secs(3600);

        f.refresher.maybe_refresh().await; // waits 200ms, task needs 300ms
        assert_eq!(names(&f.catalog), ["old"]);

        f.refresher.maybe_refresh().await; // joins the in-flight task
        assert_eq!(names(&f.catalog), ["new"]);
        assert_eq!(f.source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failing_refresh_keeps_old_skills() {
        let f = fixture(DUE, Duration::ZERO, true);
        tokio::time::sleep(DUE).await;
        f.refresher.maybe_refresh().await;
        assert_eq!(names(&f.catalog), ["old"]);
        assert!(f.refresher.state.lock().unwrap().inflight.is_none());
    }

    #[tokio::test]
    async fn no_refresh_within_interval() {
        let f = fixture(Duration::from_secs(3600), Duration::ZERO, false);
        f.refresher.maybe_refresh().await;
        assert_eq!(f.source.calls.load(Ordering::SeqCst), 0);
        assert_eq!(names(&f.catalog), ["old"]);
    }

    #[test]
    fn parses_allowed_hosts() {
        assert!(matches!(AllowedHosts::parse(None), AllowedHosts::Loopback));
        assert!(matches!(
            AllowedHosts::parse(Some(" ")),
            AllowedHosts::Loopback
        ));
        assert!(matches!(AllowedHosts::parse(Some("*")), AllowedHosts::Any));
        let AllowedHosts::List(v) = AllowedHosts::parse(Some("a.example, b.example:443,")) else {
            panic!("expected a host list");
        };
        assert_eq!(v, ["a.example", "b.example:443"]);
    }
}

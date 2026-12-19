//! MCP server that exposes a folder of Agent Skills (SEP-2640) over
//! Streamable HTTP. Authentication (a static bearer token, Entra ID, or both) runs
//! in an API Gateway Lambda authorizer, built on [`Authorizer`], not in the app.
//!
//! The crate is split into a library (this file) and a thin binary so that
//! integration tests can build the exact same router the Lambda runs.

mod auth;
mod bundle;
mod caller;
mod catalog;
mod entra;
mod filter;
mod http;
mod keys;
mod oauth;
mod refresh;
mod skillset;
mod source;
mod validate;

use std::{path::Path, sync::Arc};

pub use crate::auth::{Authorizer, BearerToken, Decision, Identity};
use crate::bundle::Bundles;
pub use crate::bundle::{BundleConfig, SigningKey};
use crate::caller::{Caller, record_caller};
pub use crate::catalog::Catalog;
pub use crate::entra::{EntraConfig, EntraUser};
use crate::filter::{RequestFilter, Visible};
use crate::http::{BaseUrl, PublicUrl, require_base_url};
pub use crate::refresh::{ArchiveConfig, MAX_ARCHIVES, RefreshConfig, Refresher};
pub use crate::source::{BoxFuture, Discovery, Fetched, S3Prefix, S3Source, SkillSource};
use crate::validate::Limits;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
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

/// Git commit the binary was built from (`GIT_SHA` at compile time, set by
/// `scripts/build.sh`), or `"unknown"`.
pub const GIT_SHA: &str = match option_env!("GIT_SHA") {
    Some(sha) => sha,
    None => "unknown",
};

/// MCP handler backed by a [`Catalog`] loaded at startup.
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
        let mut visible = self.visible(&ctx)?;
        let mut skills = std::mem::take(&mut visible.skills);
        skills
            .iter_mut()
            .for_each(|s| self.fix_manifest(&visible, s));
        Ok(ListSkillsResult::with_all_items(skills))
    }

    async fn get_skill(
        &self,
        req: GetSkillRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        let visible = self.visible(&ctx)?;
        let mut skill = visible
            .skills
            .iter()
            .find(|s| s.uri == req.uri)
            .cloned()
            .ok_or_else(|| ErrorData::invalid_params(format!("unknown skill {}", req.uri), None))?;
        log_use(&ctx, &visible, "skills/get", &skill);
        self.fix_manifest(&visible, &mut skill);
        Ok(GetSkillResult::new(skill))
    }

    async fn read_resource_directory(
        &self,
        req: ReadResourceDirectoryRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        let visible = self.visible(&ctx)?;
        let mut dir = visible.read_directory(&req.uri)?;
        dir.resources
            .iter_mut()
            .for_each(|r| self.fix_size(&visible, r));
        Ok(dir)
    }

    async fn list_resources(
        &self,
        _req: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let visible = self.visible(&ctx)?;
        let mut resources = visible.resources();
        resources
            .iter_mut()
            .for_each(|r| self.fix_size(&visible, r));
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
            None => visible.read_resource(&req.uri),
        }
        .ok_or_else(|| ErrorData::resource_not_found(req.uri.clone(), None))?;
        // Reading a skill's SKILL.md is a use; reading its other files is not.
        if let Some(skill) = visible.skills.iter().find(|s| s.uri == req.uri) {
            log_use(&ctx, &visible, "resources/read", skill);
            if let Some(text) = self.augmented_manifest(&visible, &req.uri) {
                content.contents = vec![
                    ResourceContents::text(text, req.uri.clone()).with_mime_type("text/markdown"),
                ];
            }
        }
        Ok(content.into())
    }
}

impl SkillServer {
    /// The skills this request may see: the skill sets the request selects,
    /// narrowed by its `?skills=` patterns. It holds the one snapshot the
    /// whole request reads from.
    fn visible(&self, ctx: &RequestContext<RoleServer>) -> Result<Visible, ErrorData> {
        let filter = match ctx.extensions.get::<axum::http::request::Parts>() {
            Some(parts) => RequestFilter::from_parts(parts)?,
            None => None,
        };
        Visible::new(self.catalog.snapshot(), filter)
    }

    /// The name of the skill whose `SKILL.md` is at `uri`.
    fn manifest_name(uri: &str) -> Option<&str> {
        uri.strip_prefix("skill://")?.strip_suffix("/SKILL.md")
    }

    /// Stored text of the `SKILL.md` at `uri`.
    fn manifest_text(visible: &Visible, uri: &str) -> Option<String> {
        let result = visible.read_resource(uri)?;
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
    fn augmented_manifest(&self, visible: &Visible, uri: &str) -> Option<String> {
        let name = Self::manifest_name(uri)?;
        let text = Self::manifest_text(visible, uri)?;
        self.bundles.augment(visible.snapshot(), name, &text)
    }

    /// Make the skill's file list match what `resources/read` serves: without
    /// the files of hidden nested skills, and with the size and digest of the
    /// augmented `SKILL.md`.
    fn fix_manifest(&self, visible: &Visible, skill: &mut Skill) {
        if let SkillResources::Files(files) = &mut skill.resources {
            files.retain(|f| visible.allows_uri(&f.uri));
        }
        if let SkillResources::Files(files) = &mut skill.resources
            && let Some(file) = files.iter_mut().find(|f| f.uri == skill.uri)
            && let Some(text) = self.augmented_manifest(visible, &skill.uri)
        {
            *file = SkillResource::from_bytes(skill.uri.clone(), text.as_bytes());
        }
    }

    /// Fix `resource.size` when it describes a `SKILL.md` that is augmented.
    fn fix_size(&self, visible: &Visible, resource: &mut Resource) {
        if let Some(text) = self.augmented_manifest(visible, &resource.uri) {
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
        let text = self.bundles.command_doc(
            visible.snapshot(),
            parts.extensions.get::<BaseUrl>()?,
            name,
        )?;
        Some(ReadResourceResult::new(vec![
            ResourceContents::text(text, format!("bundle://{name}"))
                .with_mime_type("text/markdown"),
        ]))
    }
}

/// Log that the caller fetched `skill`, for usage stats.
fn log_use(ctx: &RequestContext<RoleServer>, visible: &Visible, method: &str, skill: &Skill) {
    let caller = ctx
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<Caller>());
    let unknown = Caller::default();
    let caller = caller.unwrap_or(&unknown);
    tracing::info!(
        method,
        skill = %skill.frontmatter.name,
        skillset = visible.skillset_of(&skill.uri),
        uri = %skill.uri,
        auth = caller.auth,
        oid = caller.oid.as_deref(),
        user = caller.username.as_deref(),
        "skill used"
    );
}

/// Which `Host` header values `/mcp` and the OAuth metadata accept.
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
    /// `*` → any, otherwise a comma-separated list. A list without any host
    /// means loopback too: rmcp reads an empty list as "any host".
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None => Self::Loopback,
            Some(list) if list.split(',').all(|h| h.trim().is_empty()) => Self::Loopback,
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
    /// Entra settings. With them the OAuth discovery and pass-through routes are
    /// mounted. `/mcp` is never authenticated here: the API Gateway authorizer
    /// runs first, so the app must be reachable only through the gateway.
    pub entra: Option<EntraConfig>,
    /// `Host` header values `/mcp` and the OAuth metadata accept.
    pub allowed_hosts: AllowedHosts,
    /// Path the gateway adds in front of every route, such as the API Gateway stage `/v1` on
    /// the default `execute-api` URL; empty for none. It is part of every URL the server
    /// advertises.
    pub base_path: String,
    /// How `/bundle` URLs are signed. Always on.
    pub bundle: BundleConfig,
}

/// Load the skills and the optional `skillset.yaml` from `dir`, as the one
/// skill set. Call once at startup.
pub fn load_catalog(dir: &Path) -> anyhow::Result<Arc<Catalog>> {
    let limits = Limits {
        multi: false,
        max_bytes: u64::MAX,
    };
    Ok(Arc::new(Catalog::from_dirs(&[dir.to_path_buf()], &limits)?))
}

/// Load several directories, each one skill set with a `skillset.yaml` of its
/// own, and check that no skill is in more than one. Call once at startup.
pub fn load_catalogs(dirs: &[std::path::PathBuf]) -> anyhow::Result<Arc<Catalog>> {
    let limits = Limits {
        multi: true,
        max_bytes: u64::MAX,
    };
    Ok(Arc::new(Catalog::from_dirs(dirs, &limits)?))
}

/// Build the axum app: `/healthz`, `/version` and `/bundle/{name}` (open; the
/// last one needs a signed URL), `/mcp` (authenticated by the API Gateway
/// authorizer before the request arrives), and with Entra the OAuth discovery
/// and pass-through routes (open).
///
/// With a `refresher`, `/mcp` requests may refresh the skills.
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
    let public = Arc::new(PublicUrl::new(
        config.allowed_hosts.clone(),
        &config.base_path,
    )?);
    let transport = match config.allowed_hosts {
        AllowedHosts::Loopback => transport,
        AllowedHosts::Any => transport.disable_allowed_hosts(),
        AllowedHosts::List(hosts) => transport.with_allowed_hosts(hosts),
    };

    let bundles = Bundles::new(config.bundle, skills.clone());
    let listed = skills.clone();
    let served = bundles.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(SkillServer::new(skills.clone(), served.clone())),
        Arc::new(NeverSessionManager::default()),
        transport,
    );

    let mut protected = Router::new().route_service("/mcp", mcp);
    if let Some(refresher) = refresher {
        protected = protected.route_layer(middleware::from_fn_with_state(refresher, refresh));
    }
    let oauth = config
        .entra
        .map(entra::Entra::new)
        .transpose()?
        .map(|entra| oauth::routes(Arc::new(entra), public.clone()));
    let protected = protected
        .route_layer(middleware::from_fn(record_caller))
        .route_layer(middleware::from_fn_with_state(public, require_base_url));

    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/version", get(version).with_state(listed))
        .merge(bundle::routes(bundles))
        .merge(protected);
    Ok(router.merge(oauth.unwrap_or_default()))
}

async fn refresh(State(refresher): State<Arc<Refresher>>, req: Request, next: Next) -> Response {
    refresher.maybe_refresh().await;
    next.run(req).await
}

/// The build's git SHA as plain text. A client that sends
/// `Accept: application/json` also gets the archives: those being served,
/// with their skill set name, version and ETag, and those still pending.
async fn version(State(catalog): State<Arc<Catalog>>, headers: HeaderMap) -> Response {
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/json"));
    if !wants_json {
        return GIT_SHA.into_response();
    }
    let snapshot = catalog.snapshot();
    let mut archives: Vec<(usize, serde_json::Value)> = Vec::new();
    for set in &snapshot.sets {
        archives.push((
            set.slot,
            serde_json::json!({
                "slot": set.slot,
                "state": "loaded",
                "skillset": set.name,
                "version": set.version,
                "etag": set.etag,
                "skills": set.members.len(),
            }),
        ));
    }
    for pending in &snapshot.pending {
        archives.push((
            pending.slot,
            serde_json::json!({"slot": pending.slot, "state": "pending"}),
        ));
    }
    archives.sort_by_key(|(slot, _)| *slot);
    let archives: Vec<serde_json::Value> = archives.into_iter().map(|(_, v)| v).collect();
    Json(serde_json::json!({"gitSha": GIT_SHA, "archives": archives})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_allowed_hosts() {
        assert!(matches!(AllowedHosts::parse(None), AllowedHosts::Loopback));
        assert!(matches!(
            AllowedHosts::parse(Some(" ")),
            AllowedHosts::Loopback
        ));
        assert!(matches!(
            AllowedHosts::parse(Some(" , ")),
            AllowedHosts::Loopback
        ));
        assert!(matches!(AllowedHosts::parse(Some("*")), AllowedHosts::Any));
        let AllowedHosts::List(v) = AllowedHosts::parse(Some("a.example, b.example:443,")) else {
            panic!("expected a host list");
        };
        assert_eq!(v, ["a.example", "b.example:443"]);
    }
}

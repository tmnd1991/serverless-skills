//! MCP server that exposes a folder of Agent Skills (SEP-2640) over
//! Streamable HTTP, protected by a static bearer token.
//!
//! The crate is split into a library (this file) and a thin binary so that
//! integration tests can build the exact same router the Lambda runs.

use std::{path::Path, sync::Arc};

use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::skill_catalog::SkillCatalog,
    model::{
        GetSkillRequestParams, GetSkillResult, ListResourcesResult, ListSkillsResult,
        PaginatedRequestParams, ReadResourceDirectoryRequestParams, ReadResourceDirectoryResult,
        ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use subtle::ConstantTimeEq;

/// MCP handler backed by a [`SkillCatalog`] loaded once at startup.
#[derive(Clone)]
pub struct SkillServer {
    skills: Arc<SkillCatalog>,
}

impl SkillServer {
    pub fn new(skills: Arc<SkillCatalog>) -> Self {
        Self { skills }
    }
}

impl ServerHandler for SkillServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_skills_with_directory_read()
                .build(),
        )
    }

    async fn list_skills(
        &self,
        _req: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        Ok(self.skills.list_skills())
    }

    async fn get_skill(
        &self,
        req: GetSkillRequestParams,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        self.skills.get_skill(&req.uri)
    }

    async fn read_resource_directory(
        &self,
        req: ReadResourceDirectoryRequestParams,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        self.skills.read_resource_directory(&req.uri)
    }

    async fn list_resources(
        &self,
        _req: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(self.skills.resources()))
    }

    async fn read_resource(
        &self,
        req: ReadResourceRequestParams,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.skills
            .read_resource(&req.uri)
            .map(Into::into)
            .ok_or_else(|| ErrorData::resource_not_found(req.uri, None))
    }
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
    /// Bearer token required on `/mcp`.
    pub bearer_token: String,
    pub allowed_hosts: AllowedHosts,
}

/// Load the skills catalog from `dir`. Call once at startup.
pub fn load_catalog(dir: &Path) -> anyhow::Result<Arc<SkillCatalog>> {
    let catalog = SkillCatalog::from_dir(dir)?;
    Ok(Arc::new(catalog))
}

/// Build the axum app: `/healthz` (open) and `/mcp` (bearer-protected).
pub fn build_router(skills: Arc<SkillCatalog>, config: AppConfig) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !config.bearer_token.is_empty(),
        "bearer token must not be empty"
    );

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

    let mcp = StreamableHttpService::new(
        move || Ok(SkillServer::new(skills.clone())),
        Arc::new(NeverSessionManager::default()),
        transport,
    );

    let token: Arc<[u8]> = config.bearer_token.into_bytes().into();
    let protected = Router::new()
        .route_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(token, require_bearer));

    Ok(Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(protected))
}

async fn require_bearer(State(token): State<Arc<[u8]>>, req: Request, next: Next) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
        });

    // `ct_eq` on slices of different length returns false without leaking
    // the position of the first differing byte.
    match presented {
        Some(p) if bool::from(p.as_bytes().ct_eq(&token)) => next.run(req).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "unauthorized",
        )
            .into_response(),
    }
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
        assert!(matches!(AllowedHosts::parse(Some("*")), AllowedHosts::Any));
        match AllowedHosts::parse(Some("a.example, b.example:443,")) {
            AllowedHosts::List(v) => assert_eq!(v, ["a.example", "b.example:443"]),
            other => panic!("unexpected {other:?}"),
        }
    }
}

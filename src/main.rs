//! Entry point on Lambda and Azure Functions: reads the environment, builds
//! the router and serves it.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use rmcp::handler::server::skill_catalog::SkillCatalog;
use skills_server::{
    AllowedHosts, AppConfig, Auth, BlobSource, RefreshConfig, Refresher, S3Source, SkillSource,
    build_router, load_catalog,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // JSON logs on stdout → CloudWatch (Lambda) or Application Insights (Azure).
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .with_current_span(false)
        .init();

    let auth = Auth::parse(
        std::env::var("MCP_AUTH").ok().as_deref(),
        std::env::var("MCP_BEARER_TOKEN").ok(),
    )?;
    if let Auth::Platform = auth {
        tracing::warn!("MCP_AUTH=platform: /mcp trusts the platform in front to authenticate");
    }
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let from = skills_from(
        env_nonempty("SKILLS_DIR"),
        env_nonempty("SKILLS_S3_URI"),
        env_nonempty("SKILLS_BLOB_URL"),
    )?;
    let fetch_timeout = || env_u64("SKILLS_FETCH_TIMEOUT_SECS", 5).map(Duration::from_secs);
    let Loaded { skills, refresher } = match from {
        SkillsFrom::S3(uri) => {
            let timeout = fetch_timeout()?;
            let source = S3Source::new(&uri, PathBuf::from(REMOTE_ROOT), timeout).await?;
            load_remote(Arc::new(source), &uri, timeout).await?
        }
        SkillsFrom::Blob(url) => {
            let source = BlobSource::new(&url, PathBuf::from(REMOTE_ROOT))?;
            load_remote(Arc::new(source), &url, fetch_timeout()?).await?
        }
        SkillsFrom::Dir(root) => {
            let skills = load_catalog(&root)
                .with_context(|| format!("loading skills from {}", root.display()))?;
            tracing::info!(skills = skills.skills().len(), dir = %root.display(), "skills catalog loaded");
            Loaded {
                skills,
                refresher: None,
            }
        }
    };
    tracing::info!(?allowed_hosts, git_sha = skills_server::GIT_SHA, "starting");

    let app = build_router(
        skills,
        AppConfig {
            auth,
            allowed_hosts,
        },
        refresher,
    )?;

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Where remote sources unpack the skills: Lambda and Azure Functions can
/// write only under `/tmp`.
const REMOTE_ROOT: &str = "/tmp/skills";

/// Where the skills come from.
enum SkillsFrom {
    /// A local directory (bundled mode).
    Dir(PathBuf),
    /// `SKILLS_S3_URI`.
    S3(String),
    /// `SKILLS_BLOB_URL`.
    Blob(String),
}

/// Pick the skills source from `SKILLS_DIR`, `SKILLS_S3_URI` and
/// `SKILLS_BLOB_URL`. A remote source replaces `SKILLS_DIR`.
fn skills_from(
    dir: Option<String>,
    s3: Option<String>,
    blob: Option<String>,
) -> anyhow::Result<SkillsFrom> {
    match (s3, blob) {
        (Some(_), Some(_)) => anyhow::bail!("set at most one of SKILLS_S3_URI and SKILLS_BLOB_URL"),
        (Some(uri), None) => Ok(SkillsFrom::S3(uri)),
        (None, Some(url)) => Ok(SkillsFrom::Blob(url)),
        (None, None) => Ok(SkillsFrom::Dir(
            dir.map_or_else(|| Path::new("./skills").into(), PathBuf::from),
        )),
    }
}

/// The skills catalog, and the refresher that keeps a remote one in sync
/// (`None` for a local directory or when `SKILLS_REFRESH_SECS=0`).
struct Loaded {
    skills: Arc<SkillCatalog>,
    refresher: Option<Arc<Refresher>>,
}

/// Fetch the skills once from `source`, then build its refresher. The first
/// fetch has the same bound as a refresh: twice `fetch_timeout`.
async fn load_remote(
    source: Arc<dyn SkillSource>,
    uri: &str,
    fetch_timeout: Duration,
) -> anyhow::Result<Loaded> {
    let refresh_secs = env_u64("SKILLS_REFRESH_SECS", 60)?;
    let refresh_wait = Duration::from_millis(env_u64("SKILLS_REFRESH_WAIT_MS", 300)?);
    let task_timeout = fetch_timeout.saturating_mul(2);
    let etag = tokio::time::timeout(task_timeout, source.fetch(None))
        .await
        .with_context(|| format!("fetching skills from {uri} timed out"))?
        .with_context(|| format!("fetching skills from {uri}"))?;
    let skills = load_catalog(source.root())?;
    tracing::info!(skills = skills.skills().len(), %uri, ?etag, "skills catalog loaded");
    // SKILLS_REFRESH_SECS=0 means cold start only: no refresher.
    let refresher = match refresh_secs {
        0 => None,
        secs => Some(Refresher::new(
            skills.clone(),
            source,
            etag,
            RefreshConfig {
                interval: Duration::from_secs(secs),
                wait: refresh_wait,
                task_timeout,
            },
        )),
    };
    Ok(Loaded { skills, refresher })
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_u64(name: &str, default: u64) -> anyhow::Result<u64> {
    env_nonempty(name).map_or(Ok(default), |v| {
        v.trim()
            .parse()
            .with_context(|| format!("{name} must be an integer, got {v:?}"))
    })
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(v: &str) -> Option<String> {
        Some(v.into())
    }

    #[test]
    fn at_most_one_remote_source() {
        let err = skills_from(None, some("s3://b/k"), some("https://a/c/b"))
            .err()
            .expect("both remote sources must be refused");
        let msg = err.to_string();
        assert!(msg.contains("SKILLS_S3_URI"), "{msg}");
        assert!(msg.contains("SKILLS_BLOB_URL"), "{msg}");
    }

    #[test]
    fn selects_the_configured_source() {
        assert!(matches!(
            skills_from(some("/x"), some("s3://b/k"), None),
            Ok(SkillsFrom::S3(uri)) if uri == "s3://b/k"
        ));
        assert!(matches!(
            skills_from(some("/x"), None, some("https://a/c/b")),
            Ok(SkillsFrom::Blob(url)) if url == "https://a/c/b"
        ));
        assert!(matches!(
            skills_from(some("/x"), None, None),
            Ok(SkillsFrom::Dir(dir)) if dir == Path::new("/x")
        ));
        assert!(matches!(
            skills_from(None, None, None),
            Ok(SkillsFrom::Dir(dir)) if dir == Path::new("./skills")
        ));
    }
}

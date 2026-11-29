//! Lambda entry point: reads the environment, builds the router and serves it.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use skills_server::{
    AllowedHosts, AppConfig, BearerToken, RefreshConfig, Refresher, S3Source, SkillSource,
    build_router, load_catalog,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // JSON logs on stdout → CloudWatch.
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .with_current_span(false)
        .init();

    let bearer_token = BearerToken::new(std::env::var("MCP_BEARER_TOKEN").unwrap_or_default())
        .context("MCP_BEARER_TOKEN must be set to a non-empty value")?;
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let (skills, refresher) = match env_nonempty("SKILLS_S3_URI") {
        Some(uri) => {
            let fetch_timeout = Duration::from_secs(env_u64("SKILLS_FETCH_TIMEOUT_SECS", 5)?);
            let refresh_secs = env_u64("SKILLS_REFRESH_SECS", 60)?;
            let refresh_wait = Duration::from_millis(env_u64("SKILLS_REFRESH_WAIT_MS", 300)?);
            let source = S3Source::new(&uri, PathBuf::from("/tmp/skills"), fetch_timeout).await?;
            let etag = source
                .fetch(None)
                .await
                .with_context(|| format!("fetching skills from {uri}"))?;
            let skills = load_catalog(source.root())?;
            tracing::info!(skills = skills.skills().len(), %uri, ?etag, "skills catalog loaded");
            // SKILLS_REFRESH_SECS=0 means cold start only: no refresher.
            let refresher = match refresh_secs {
                0 => None,
                secs => Some(Refresher::new(
                    skills.clone(),
                    Arc::new(source),
                    etag,
                    RefreshConfig {
                        interval: Duration::from_secs(secs),
                        wait: refresh_wait,
                        task_timeout: fetch_timeout.saturating_mul(2),
                    },
                )),
            };
            (skills, refresher)
        }
        None => {
            let root =
                PathBuf::from(env_nonempty("SKILLS_DIR").unwrap_or_else(|| "./skills".into()));
            let skills = load_catalog(&root)
                .with_context(|| format!("loading skills from {}", root.display()))?;
            tracing::info!(skills = skills.skills().len(), dir = %root.display(), "skills catalog loaded");
            (skills, None)
        }
    };
    tracing::info!(?allowed_hosts, git_sha = skills_server::GIT_SHA, "starting");

    let app = build_router(
        skills,
        AppConfig {
            bearer_token,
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

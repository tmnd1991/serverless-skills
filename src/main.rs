use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use skills_server::{
    AllowedHosts, AppConfig, Auth, OAuthConfig, RefreshConfig, Refresher, S3Source, SkillSource,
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

    let auth = match (
        env_nonempty("ENTRA_TENANT_ID"),
        env_nonempty("ENTRA_CLIENT_ID"),
    ) {
        (Some(tenant), Some(client)) => {
            let mut cfg = OAuthConfig::entra(&tenant, &client);
            cfg.resource = env_nonempty("OAUTH_RESOURCE");
            Auth::OAuth(cfg)
        }
        (None, None) => Auth::Bearer(
            env_nonempty("MCP_BEARER_TOKEN")
                .context("set MCP_BEARER_TOKEN, or ENTRA_TENANT_ID and ENTRA_CLIENT_ID")?,
        ),
        _ => anyhow::bail!("ENTRA_TENANT_ID and ENTRA_CLIENT_ID must be set together"),
    };
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let (skills, refresher) = match env_nonempty("SKILLS_S3_URI") {
        Some(uri) => {
            let source = S3Source::new(
                &uri,
                PathBuf::from("/tmp/skills"),
                Duration::from_secs(env_u64("SKILLS_FETCH_TIMEOUT_SECS", 5)?),
            )
            .await?;
            let etag = source
                .fetch(None)
                .await
                .with_context(|| format!("fetching skills from {uri}"))?;
            let skills = load_catalog(source.root())?;
            tracing::info!(skills = skills.skills().len(), %uri, ?etag, "skills catalog loaded");
            let refresher = Refresher::new(
                skills.clone(),
                Arc::new(source),
                etag,
                RefreshConfig {
                    interval: Duration::from_secs(env_u64("SKILLS_REFRESH_SECS", 60)?),
                    wait: Duration::from_millis(env_u64("SKILLS_REFRESH_WAIT_MS", 300)?),
                    task_timeout: Duration::from_secs(env_u64("SKILLS_FETCH_TIMEOUT_SECS", 5)? * 2),
                },
            );
            (skills, Some(refresher))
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
    tracing::info!(
        ?allowed_hosts,
        oauth = matches!(auth, Auth::OAuth(_)),
        "starting"
    );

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

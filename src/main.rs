use std::path::PathBuf;

use anyhow::Context;
use skills_server::{AllowedHosts, AppConfig, build_router, load_catalog};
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

    let root = PathBuf::from(std::env::var("SKILLS_DIR").unwrap_or_else(|_| "./skills".into()));
    let bearer_token = std::env::var("MCP_BEARER_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .context("MCP_BEARER_TOKEN must be set to a non-empty value")?;
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let skills =
        load_catalog(&root).with_context(|| format!("loading skills from {}", root.display()))?;
    tracing::info!(
        skills = skills.skills().len(),
        dir = %root.display(),
        ?allowed_hosts,
        "skills catalog loaded"
    );

    let app = build_router(
        skills,
        AppConfig {
            bearer_token,
            allowed_hosts,
        },
    )?;

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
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

//! Lambda entry point: reads the environment, builds the router and serves it.

use std::{num::NonZeroU64, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use skills_server::{
    AllowedHosts, AppConfig, Auth, BearerToken, BundleConfig, EntraConfig, RefreshConfig,
    Refresher, S3Source, SigningKey, SkillSource, build_router, load_catalog,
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

    let auth = auth_from_env(env_nonempty)?;
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());
    let s3_uri = env_nonempty("SKILLS_S3_URI");
    // Where the catalog is loaded from; the bundle route reads the files here.
    let skills_root = match s3_uri {
        Some(_) => PathBuf::from(S3_SKILLS_DIR),
        None => PathBuf::from(env_nonempty("SKILLS_DIR").unwrap_or_else(|| "./skills".into())),
    };
    let bundle = bundle_from_env(env_nonempty, skills_root.clone())?;

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let (skills, refresher) = match s3_uri {
        Some(uri) => {
            let fetch_timeout =
                Duration::from_secs(env_u64(env_nonempty, "SKILLS_FETCH_TIMEOUT_SECS", 5)?);
            let refresh_secs = env_u64(env_nonempty, "SKILLS_REFRESH_SECS", 60)?;
            let refresh_wait =
                Duration::from_millis(env_u64(env_nonempty, "SKILLS_REFRESH_WAIT_MS", 300)?);
            let max_bytes = max_skills_bytes(env_nonempty)?;
            let source = S3Source::new(&uri, skills_root.clone(), fetch_timeout, max_bytes).await?;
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
            let skills = load_catalog(&skills_root)
                .with_context(|| format!("loading skills from {}", skills_root.display()))?;
            tracing::info!(skills = skills.skills().len(), dir = %skills_root.display(), "skills catalog loaded");
            (skills, None)
        }
    };
    tracing::info!(?allowed_hosts, git_sha = skills_server::GIT_SHA, "starting");

    let app = build_router(
        skills,
        AppConfig {
            auth,
            allowed_hosts,
            bundle,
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

/// Where the S3 source unpacks the skills on Lambda.
const S3_SKILLS_DIR: &str = "/tmp/skills";
const DEFAULT_BUNDLE_URL_TTL_SECS: u64 = 300;

/// Most bytes a skills tarball may unpack to, from `SKILLS_MAX_MB`. Unset, it
/// is 30% of `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`: a reload holds two catalogs of
/// about 1.0 to 1.3 times the file bytes each, plus about 40 MB for the
/// server and the Lambda Web Adapter. Outside Lambda, with neither variable
/// set, there is no limit.
fn max_skills_bytes(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<u64> {
    let mib = match (var("SKILLS_MAX_MB"), var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE")) {
        (Some(_), _) => env_u64(&var, "SKILLS_MAX_MB", 0)?,
        (None, Some(_)) => env_u64(&var, "AWS_LAMBDA_FUNCTION_MEMORY_SIZE", 0)? * 3 / 10,
        (None, None) => return Ok(u64::MAX),
    };
    anyhow::ensure!(mib > 0, "SKILLS_MAX_MB must be above 0");
    Ok(mib.saturating_mul(1024 * 1024))
}

/// Build [`BundleConfig`] from `BUNDLE_SIGNING_KEY` (required) and
/// `BUNDLE_URL_TTL_SECS`, read via `var`.
fn bundle_from_env(
    var: impl Fn(&str) -> Option<String>,
    skills_root: PathBuf,
) -> anyhow::Result<BundleConfig> {
    let key = var("BUNDLE_SIGNING_KEY").context("BUNDLE_SIGNING_KEY must be set")?;
    let key = SigningKey::new(key).context("BUNDLE_SIGNING_KEY is invalid")?;
    let ttl_secs = env_u64(var, "BUNDLE_URL_TTL_SECS", DEFAULT_BUNDLE_URL_TTL_SECS)?;
    let ttl_secs = NonZeroU64::new(ttl_secs).context("BUNDLE_URL_TTL_SECS must be above 0")?;
    Ok(BundleConfig {
        key,
        ttl_secs,
        skills_root,
    })
}

const LOGIN_URL: &str = "https://login.microsoftonline.com";
const ENTRA_VARS: [&str; 4] = [
    "ENTRA_TENANT_ID",
    "ENTRA_CLIENT_ID",
    "ENTRA_REQUIRED_ROLE",
    "ENTRA_SCOPE",
];

/// Build [`Auth`] from `MCP_BEARER_TOKEN` and the `ENTRA_*` vars, read via `var`.
fn auth_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Auth> {
    let token = var("MCP_BEARER_TOKEN").map(BearerToken::new).transpose()?;
    let entra = entra_from_env(&var)?;
    match (token, entra) {
        (Some(token), Some(entra)) => Ok(Auth::Both { token, entra }),
        (Some(token), None) => Ok(Auth::Static(token)),
        (None, Some(entra)) => Ok(Auth::Entra(entra)),
        (None, None) => anyhow::bail!(
            "no auth configured: set MCP_BEARER_TOKEN, or all of {}",
            ENTRA_VARS.join(", ")
        ),
    }
}

/// `None` when no `ENTRA_*` var is set; an error when only some are.
fn entra_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<EntraConfig>> {
    let values = ENTRA_VARS.map(var);
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [
        Some(tenant),
        Some(client_id),
        Some(required_role),
        Some(scope),
    ] = values.clone()
    else {
        let missing: Vec<&str> = ENTRA_VARS
            .iter()
            .zip(&values)
            .filter_map(|(name, value)| value.is_none().then_some(*name))
            .collect();
        anyhow::bail!("incomplete Entra config, missing: {}", missing.join(", "));
    };
    let tenant = tenant.trim();
    Ok(Some(EntraConfig {
        issuer: format!("{LOGIN_URL}/{tenant}/v2.0"),
        jwks_url: format!("{LOGIN_URL}/{tenant}/discovery/v2.0/keys"),
        authorize_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/authorize"),
        token_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/token"),
        client_id: client_id.trim().into(),
        required_role: required_role.trim().into(),
        scope: scope.trim().into(),
    }))
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_u64(var: impl Fn(&str) -> Option<String>, name: &str, default: u64) -> anyhow::Result<u64> {
    var(name).map_or(Ok(default), |v| {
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
    use std::collections::HashMap;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    const ENTRA: [(&str, &str); 4] = [
        ("ENTRA_TENANT_ID", "tid"),
        ("ENTRA_CLIENT_ID", "cid"),
        ("ENTRA_REQUIRED_ROLE", "Skills.Reader"),
        ("ENTRA_SCOPE", "api://cid/skills.read"),
    ];

    #[test]
    fn no_auth_names_both_options() {
        let err = auth_from_env(env(&[])).unwrap_err().to_string();
        assert!(err.contains("MCP_BEARER_TOKEN"), "{err}");
        assert!(err.contains("ENTRA_TENANT_ID"), "{err}");
    }

    #[test]
    fn partial_entra_config_names_the_missing_vars() {
        let err = auth_from_env(env(&[("ENTRA_TENANT_ID", "tid")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ENTRA_CLIENT_ID"), "{err}");
        assert!(!err.contains("ENTRA_TENANT_ID"), "{err}");
    }

    #[test]
    fn token_only_is_static() {
        let auth = auth_from_env(env(&[("MCP_BEARER_TOKEN", "t")])).unwrap();
        assert!(matches!(auth, Auth::Static(_)));
    }

    #[test]
    fn entra_urls_are_derived_from_the_tenant() {
        let Auth::Entra(entra) = auth_from_env(env(&ENTRA)).unwrap() else {
            panic!("expected Entra only");
        };
        assert_eq!(entra.issuer, "https://login.microsoftonline.com/tid/v2.0");
        assert_eq!(
            entra.jwks_url,
            "https://login.microsoftonline.com/tid/discovery/v2.0/keys"
        );
        assert_eq!(
            entra.token_url,
            "https://login.microsoftonline.com/tid/oauth2/v2.0/token"
        );
        assert_eq!(entra.client_id, "cid");
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn bundle(vars: &[(&str, &str)]) -> anyhow::Result<BundleConfig> {
        bundle_from_env(env(vars), PathBuf::from("skills"))
    }

    #[test]
    fn bundle_key_is_required() {
        for vars in [&[][..], &[("BUNDLE_SIGNING_KEY", "")][..]] {
            let err = bundle(vars).unwrap_err().to_string();
            assert!(err.contains("BUNDLE_SIGNING_KEY"), "{err}");
        }
    }

    #[test]
    fn bundle_key_must_have_32_bytes() {
        let err = format!(
            "{:#}",
            bundle(&[("BUNDLE_SIGNING_KEY", "short")]).unwrap_err()
        );
        assert!(err.contains("BUNDLE_SIGNING_KEY"), "{err}");
    }

    #[test]
    fn bundle_ttl_defaults_to_300() {
        let cfg = bundle(&[("BUNDLE_SIGNING_KEY", KEY)]).unwrap();
        assert_eq!(cfg.ttl_secs.get(), 300);
        let cfg = bundle(&[("BUNDLE_SIGNING_KEY", KEY), ("BUNDLE_URL_TTL_SECS", "60")]).unwrap();
        assert_eq!(cfg.ttl_secs.get(), 60);
    }

    #[test]
    fn bundle_ttl_must_be_a_positive_integer() {
        for ttl in ["0", "abc", "-1", "1.5"] {
            let err = bundle(&[("BUNDLE_SIGNING_KEY", KEY), ("BUNDLE_URL_TTL_SECS", ttl)])
                .unwrap_err()
                .to_string();
            assert!(err.contains("BUNDLE_URL_TTL_SECS"), "{ttl}: {err}");
        }
    }

    #[test]
    fn max_skills_bytes_defaults_to_30_percent_of_lambda_memory() {
        let vars = [("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "256")];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 76 << 20);
        let vars = [("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "1024")];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 307 << 20);
    }

    #[test]
    fn max_skills_bytes_is_unlimited_outside_lambda() {
        assert_eq!(max_skills_bytes(env(&[])).unwrap(), u64::MAX);
    }

    #[test]
    fn max_skills_bytes_is_overridden_by_skills_max_mb() {
        let vars = [
            ("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "1024"),
            ("SKILLS_MAX_MB", "50"),
        ];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 50 << 20);
    }

    #[test]
    fn max_skills_bytes_must_be_a_positive_integer() {
        for max in ["0", "abc", "-1"] {
            let err = format!(
                "{:#}",
                max_skills_bytes(env(&[("SKILLS_MAX_MB", max)])).unwrap_err()
            );
            assert!(err.contains("SKILLS_MAX_MB"), "{max}: {err}");
        }
    }

    #[test]
    fn token_and_entra_is_both() {
        let mut vars = ENTRA.to_vec();
        vars.push(("MCP_BEARER_TOKEN", "t"));
        assert!(matches!(
            auth_from_env(env(&vars)).unwrap(),
            Auth::Both { .. }
        ));
    }
}

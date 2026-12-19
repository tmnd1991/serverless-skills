//! Entra ID settings and the HTTP client for the OAuth routes. The API
//! Gateway validates the access tokens; nothing here checks one.

use std::time::Duration;

/// Timeout of the outgoing calls to Entra (token forwarding).
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);

/// Entra ID settings for the OAuth routes. `main.rs` derives the URLs from the tenant ID.
#[derive(Debug, Clone)]
pub struct EntraConfig {
    /// Entra's OAuth authorize endpoint.
    pub authorize_url: String,
    /// Entra's OAuth token endpoint.
    pub token_url: String,
    /// Scope advertised to clients in the OAuth metadata. The metadata also
    /// lists `offline_access`; this field holds only the configured value.
    pub scope: String,
}

/// The Entra settings and the client that forwards token requests.
pub(crate) struct Entra {
    config: EntraConfig,
    http: reqwest::Client,
}

impl Entra {
    pub(crate) fn new(config: EntraConfig) -> anyhow::Result<Self> {
        // Bundled Mozilla roots, not the platform store reqwest uses by default.
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|der| reqwest::Certificate::from_der(der))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            config,
            http: reqwest::Client::builder()
                .tls_certs_only(roots)
                .timeout(UPSTREAM_TIMEOUT)
                .build()?,
        })
    }

    pub(crate) fn config(&self) -> &EntraConfig {
        &self.config
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }
}

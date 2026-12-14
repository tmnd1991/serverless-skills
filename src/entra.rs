//! Entra ID access-token validation for `/mcp`.

use std::{collections::HashMap, sync::Arc, time::Duration};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use tokio::{sync::Mutex, time::Instant};

/// Minimum time between two JWKS refetches caused by an unknown `kid`.
const REFETCH_INTERVAL: Duration = Duration::from_secs(300);
/// Clock skew accepted on `exp` and `nbf`, in seconds.
const LEEWAY_SECS: u64 = 60;
/// Timeout of the outgoing calls to Entra (JWKS and token forwarding).
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);

/// Entra ID settings. `main.rs` derives the URLs from the tenant ID.
#[derive(Debug, Clone)]
pub struct EntraConfig {
    /// Expected `iss`, e.g. `https://login.microsoftonline.com/<tid>/v2.0`.
    pub issuer: String,
    /// Where the signing keys are published.
    pub jwks_url: String,
    /// Entra's OAuth authorize endpoint.
    pub authorize_url: String,
    /// Entra's OAuth token endpoint.
    pub token_url: String,
    /// Client ID of the API app registration: the expected `aud`.
    pub client_id: String,
    /// App role that must appear in the `roles` claim.
    pub required_role: String,
    /// Scope advertised to clients in the OAuth metadata. The metadata also
    /// lists `offline_access`; this field holds only the configured value.
    pub scope: String,
}

/// The outcome of checking one bearer token.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Valid(EntraUser),
    MissingRole,
    Invalid,
    /// The signing keys could not be fetched.
    Unavailable,
}

/// Who a valid Entra token belongs to, for the usage logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntraUser {
    /// The `oid` claim: the user's stable object ID.
    pub(crate) oid: Option<String>,
    /// The `preferred_username` claim, usually the email.
    pub(crate) username: Option<String>,
}

/// Validates Entra tokens against keys fetched lazily from the JWKS URL.
pub(crate) struct Entra {
    config: EntraConfig,
    http: reqwest::Client,
    validator: Validator,
    keys: Mutex<KeyCache>,
}

/// Decoding keys by `kid`, built once per JWKS fetch.
type Keys = HashMap<String, Arc<DecodingKey>>;

#[derive(Default)]
struct KeyCache {
    keys: Option<Keys>,
    last_refetch: Option<Instant>,
}

/// The JWKS fetch failed. The cause is logged where it happens.
struct FetchFailed;

impl Entra {
    pub(crate) fn new(config: EntraConfig) -> anyhow::Result<Self> {
        // Bundled Mozilla roots, not the platform store reqwest uses by default.
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|der| reqwest::Certificate::from_der(der))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            validator: Validator::new(&config),
            config,
            http: reqwest::Client::builder()
                .tls_certs_only(roots)
                .timeout(UPSTREAM_TIMEOUT)
                .build()?,
            keys: Mutex::default(),
        })
    }

    pub(crate) fn config(&self) -> &EntraConfig {
        &self.config
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub(crate) async fn verify(&self, token: &str) -> Verdict {
        let Some(kid) = rs256_kid(token) else {
            return Verdict::Invalid;
        };
        match self.key(&kid).await {
            Ok(Some(key)) => self.validator.check(token, &key),
            Ok(None) => Verdict::Invalid,
            Err(FetchFailed) => Verdict::Unavailable,
        }
    }

    /// The key for `kid`: from the cache, after the first fetch, or after one
    /// refetch per [`REFETCH_INTERVAL`] when the `kid` is unknown.
    async fn key(&self, kid: &str) -> Result<Option<Arc<DecodingKey>>, FetchFailed> {
        let mut cache = self.keys.lock().await;
        let cached = match cache.keys.take() {
            Some(keys) => keys,
            None => self.fetch().await?,
        };
        let cached = cache.keys.insert(cached);
        if let Some(key) = cached.get(kid) {
            return Ok(Some(key.clone()));
        }
        if cache
            .last_refetch
            .is_some_and(|at| at.elapsed() < REFETCH_INTERVAL)
        {
            return Ok(None);
        }
        cache.last_refetch = Some(Instant::now());
        let fresh = cache.keys.insert(self.fetch().await?);
        Ok(fresh.get(kid).cloned())
    }

    async fn fetch(&self) -> Result<Keys, FetchFailed> {
        let result = async {
            self.http
                .get(&self.config.jwks_url)
                .send()
                .await?
                .error_for_status()?
                .json::<JwkSet>()
                .await
        }
        .await;
        let set = result.map_err(|e| {
            tracing::warn!(error = %e, "jwks fetch failed");
            FetchFailed
        })?;
        Ok(decoding_keys(&set))
    }
}

/// The keys of `set` that have a `kid` and decode; others can never match.
fn decoding_keys(set: &JwkSet) -> Keys {
    set.keys
        .iter()
        .filter_map(|jwk| {
            let kid = jwk.common.key_id.clone()?;
            let key = DecodingKey::from_jwk(jwk).ok()?;
            Some((kid, Arc::new(key)))
        })
        .collect()
}

/// The `kid` of an RS256 token; `None` for any other token.
fn rs256_kid(token: &str) -> Option<String> {
    let header = decode_header(token).ok()?;
    (header.alg == Algorithm::RS256).then_some(header.kid)?
}

/// Only the claims checked beyond `jsonwebtoken`'s `Validation`, plus the
/// ones logged. Unknown claims are ignored: Entra tokens carry many.
#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    roles: Vec<String>,
    oid: Option<String>,
    preferred_username: Option<String>,
}

struct Validator {
    validation: Validation,
    required_role: String,
}

impl Validator {
    fn new(config: &EntraConfig) -> Self {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&config.issuer]);
        validation.set_audience(&[&config.client_id]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = LEEWAY_SECS;
        Self {
            validation,
            required_role: config.required_role.clone(),
        }
    }

    fn check(&self, token: &str, key: &DecodingKey) -> Verdict {
        match decode::<Claims>(token, key, &self.validation) {
            Ok(data) if data.claims.roles.contains(&self.required_role) => {
                Verdict::Valid(EntraUser {
                    oid: data.claims.oid,
                    username: data.claims.preferred_username,
                })
            }
            Ok(_) => Verdict::MissingRole,
            Err(_) => Verdict::Invalid,
        }
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::{EncodingKey, Header, encode, get_current_timestamp as now, jwk::Jwk};
    use serde_json::{Value, json};

    use super::*;

    const KEY1_PEM: &[u8] = include_bytes!("../tests/fixtures/entra/key1.pem");
    const KEY2_PEM: &[u8] = include_bytes!("../tests/fixtures/entra/key2.pem");
    const KEY1_JWK: &str = include_str!("../tests/fixtures/entra/key1.jwk.json");

    fn config() -> EntraConfig {
        EntraConfig {
            issuer: "https://login.test/tid/v2.0".into(),
            jwks_url: String::new(),
            authorize_url: String::new(),
            token_url: String::new(),
            client_id: "api-client".into(),
            required_role: "Skills.Reader".into(),
            scope: "api://api-client/skills.read".into(),
        }
    }

    fn claims() -> Value {
        json!({
            "iss": "https://login.test/tid/v2.0",
            "aud": "api-client",
            "exp": now() + 3600,
            "nbf": now() - 10,
            "roles": ["Skills.Reader"],
        })
    }

    fn sign(claims: &Value, pem: &[u8]) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("key1".into());
        encode(&header, claims, &EncodingKey::from_rsa_pem(pem).unwrap()).unwrap()
    }

    fn check(token: &str) -> Verdict {
        let jwk: Jwk = serde_json::from_str(KEY1_JWK).unwrap();
        Validator::new(&config()).check(token, &DecodingKey::from_jwk(&jwk).unwrap())
    }

    const ANONYMOUS: EntraUser = EntraUser {
        oid: None,
        username: None,
    };

    #[test]
    fn token_with_role_is_valid() {
        assert_eq!(check(&sign(&claims(), KEY1_PEM)), Verdict::Valid(ANONYMOUS));
    }

    #[test]
    fn valid_token_carries_the_user() {
        let mut c = claims();
        c["oid"] = json!("oid-1");
        c["preferred_username"] = json!("ada@example.test");
        let user = EntraUser {
            oid: Some("oid-1".into()),
            username: Some("ada@example.test".into()),
        };
        assert_eq!(check(&sign(&c, KEY1_PEM)), Verdict::Valid(user));
    }

    #[test]
    fn token_without_role_is_missing_role() {
        let mut other_role = claims();
        other_role["roles"] = json!(["Other"]);
        assert_eq!(check(&sign(&other_role, KEY1_PEM)), Verdict::MissingRole);
        let mut no_roles = claims();
        no_roles.as_object_mut().unwrap().remove("roles");
        assert_eq!(check(&sign(&no_roles, KEY1_PEM)), Verdict::MissingRole);
    }

    #[test]
    fn invalid_claims_or_signature_are_rejected() {
        let cases = [
            ("exp", json!(now() - 3600)),
            ("nbf", json!(now() + 3600)),
            ("aud", json!("other")),
            ("iss", json!("https://login.test/other/v2.0")),
        ];
        for (claim, value) in cases {
            let mut c = claims();
            c[claim] = value;
            assert_eq!(check(&sign(&c, KEY1_PEM)), Verdict::Invalid, "{claim}");
        }
        assert_eq!(check(&sign(&claims(), KEY2_PEM)), Verdict::Invalid);
    }

    #[test]
    fn clock_skew_within_leeway_is_accepted() {
        let mut c = claims();
        c["exp"] = json!(now() - 30);
        assert_eq!(check(&sign(&c, KEY1_PEM)), Verdict::Valid(ANONYMOUS));
    }

    #[test]
    fn only_rs256_tokens_have_a_kid() {
        assert_eq!(
            rs256_kid(&sign(&claims(), KEY1_PEM)).as_deref(),
            Some("key1")
        );
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("key1".into());
        let hs256 = encode(&header, &claims(), &EncodingKey::from_secret(b"k").unwrap()).unwrap();
        assert_eq!(rs256_kid(&hs256), None);
        assert_eq!(rs256_kid("not.a.jwt"), None);
    }
}

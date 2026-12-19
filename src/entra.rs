//! Entra ID settings and access-token validation. The token check runs in the
//! API Gateway Lambda authorizer; the app uses only the settings.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use tokio::time::Instant;

/// Minimum time between two JWKS refetches caused by an unknown `kid`.
const REFETCH_INTERVAL: Duration = Duration::from_secs(300);
/// Minimum time before a failed JWKS fetch is tried again.
const FAILURE_BACKOFF: Duration = Duration::from_secs(30);
/// Clock skew accepted on `exp` and `nbf`, in seconds.
const LEEWAY_SECS: u64 = 60;
/// Timeout of the outgoing calls to Entra (JWKS and token forwarding).
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);

/// Entra ID settings, derived from the tenant ID by [`EntraConfig::from_env`].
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

const LOGIN_URL: &str = "https://login.microsoftonline.com";

impl EntraConfig {
    /// The environment variables that configure Entra. Set all or none.
    pub const VARS: [&'static str; 4] = [
        "ENTRA_TENANT_ID",
        "ENTRA_CLIENT_ID",
        "ENTRA_REQUIRED_ROLE",
        "ENTRA_SCOPE",
    ];

    /// Read [`EntraConfig::VARS`] via `var`: `None` when none is set, an error
    /// when only some are.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Self>> {
        let values = Self::VARS.map(var);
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
            let missing: Vec<&str> = Self::VARS
                .iter()
                .zip(&values)
                .filter_map(|(name, value)| value.is_none().then_some(*name))
                .collect();
            anyhow::bail!("incomplete Entra config, missing: {}", missing.join(", "));
        };
        let tenant = tenant.trim();
        Ok(Some(Self {
            issuer: format!("{LOGIN_URL}/{tenant}/v2.0"),
            jwks_url: format!("{LOGIN_URL}/{tenant}/discovery/v2.0/keys"),
            authorize_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/authorize"),
            token_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/token"),
            client_id: client_id.trim().into(),
            required_role: required_role.trim().into(),
            scope: scope.trim().into(),
        }))
    }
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
pub struct EntraUser {
    /// The `oid` claim: the user's stable object ID.
    pub oid: Option<String>,
    /// The `preferred_username` claim, usually the email.
    pub username: Option<String>,
}

/// Validates Entra tokens against keys fetched lazily from the JWKS URL.
pub(crate) struct Entra {
    config: EntraConfig,
    http: reqwest::Client,
    validator: Validator,
    /// Locked only for a lookup or a store, never across an `await`.
    keys: Mutex<KeyCache>,
    /// Held during a fetch, so that only one runs at a time.
    fetching: tokio::sync::Mutex<()>,
}

/// Decoding keys by `kid`, built once per JWKS fetch.
type Keys = HashMap<String, Arc<DecodingKey>>;

#[derive(Default)]
struct KeyCache {
    keys: Option<Keys>,
    wait: Option<Wait>,
}

/// No fetch starts before `until`.
struct Wait {
    until: Instant,
    cause: WaitCause,
}

enum WaitCause {
    FetchFailed,
    Refetched,
}

/// What the cache knows about one `kid`.
enum Lookup {
    Found(Arc<DecodingKey>),
    /// The last fetch failed, so the `kid` cannot be checked yet.
    Unavailable,
    /// A recent refetch did not have the `kid`.
    Unknown,
    FetchNeeded,
}

impl KeyCache {
    fn lookup(&self, kid: &str, now: Instant) -> Lookup {
        if let Some(key) = self.keys.as_ref().and_then(|keys| keys.get(kid)) {
            return Lookup::Found(key.clone());
        }
        match &self.wait {
            Some(wait) if now < wait.until => match wait.cause {
                WaitCause::FetchFailed => Lookup::Unavailable,
                WaitCause::Refetched => Lookup::Unknown,
            },
            _ => Lookup::FetchNeeded,
        }
    }

    /// Records a fetch that ended at `now`. A failure keeps the old keys.
    fn store(&mut self, fetched: Result<Keys, FetchFailed>, now: Instant) {
        self.wait = match fetched {
            // The first fetch starts no wait: an unknown `kid` may refetch at once.
            Ok(fresh) => self.keys.replace(fresh).map(|_| Wait {
                until: now + REFETCH_INTERVAL,
                cause: WaitCause::Refetched,
            }),
            Err(FetchFailed) => Some(Wait {
                until: now + FAILURE_BACKOFF,
                cause: WaitCause::FetchFailed,
            }),
        };
    }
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
            fetching: tokio::sync::Mutex::default(),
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

    /// The key for `kid`: from the cache, or after a fetch if no wait applies.
    async fn key(&self, kid: &str) -> Result<Option<Arc<DecodingKey>>, FetchFailed> {
        let mut fetching = None;
        loop {
            let lookup = self.cache().lookup(kid, Instant::now());
            match lookup {
                Lookup::Found(key) => return Ok(Some(key)),
                Lookup::Unknown => return Ok(None),
                Lookup::Unavailable => return Err(FetchFailed),
                // Look up again once locked: another request may have fetched.
                Lookup::FetchNeeded if fetching.is_none() => {
                    fetching = Some(self.fetching.lock().await);
                }
                Lookup::FetchNeeded => {
                    let fetched = self.fetch().await;
                    self.cache().store(fetched, Instant::now());
                }
            }
        }
    }

    /// A poisoned lock is usable: no store can leave the cache half written.
    fn cache(&self) -> MutexGuard<'_, KeyCache> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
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

    fn env(vars: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        let vars = vars.to_vec();
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn no_entra_vars_means_no_entra() {
        assert!(EntraConfig::from_env(env(&[])).unwrap().is_none());
    }

    #[test]
    fn partial_entra_config_names_the_missing_vars() {
        let err = EntraConfig::from_env(env(&[("ENTRA_TENANT_ID", "tid")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ENTRA_CLIENT_ID"), "{err}");
        assert!(!err.contains("ENTRA_TENANT_ID"), "{err}");
    }

    #[test]
    fn entra_urls_are_derived_from_the_tenant() {
        let entra = EntraConfig::from_env(env(&[
            ("ENTRA_TENANT_ID", "tid"),
            ("ENTRA_CLIENT_ID", "cid"),
            ("ENTRA_REQUIRED_ROLE", "Skills.Reader"),
            ("ENTRA_SCOPE", "api://cid/skills.read"),
        ]))
        .unwrap()
        .unwrap();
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

    fn key1_keys() -> Keys {
        let keys = vec![serde_json::from_str(KEY1_JWK).unwrap()];
        decoding_keys(&JwkSet { keys })
    }

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn failed_fetch_is_retried_after_30_seconds() {
        let t = Instant::now();
        let mut cache = KeyCache::default();
        assert!(matches!(cache.lookup("key1", t), Lookup::FetchNeeded));
        cache.store(Err(FetchFailed), t);
        assert!(matches!(
            cache.lookup("key1", after(t, 29)),
            Lookup::Unavailable
        ));
        assert!(matches!(
            cache.lookup("key1", after(t, 30)),
            Lookup::FetchNeeded
        ));
    }

    #[test]
    fn successful_refetch_rejects_unknown_kids_for_5_minutes() {
        let t = Instant::now();
        let mut cache = KeyCache::default();
        cache.store(Ok(key1_keys()), t);
        assert!(matches!(cache.lookup("key2", t), Lookup::FetchNeeded));
        cache.store(Ok(key1_keys()), t);
        assert!(matches!(
            cache.lookup("key2", after(t, 299)),
            Lookup::Unknown
        ));
        assert!(matches!(
            cache.lookup("key2", after(t, 300)),
            Lookup::FetchNeeded
        ));
        assert!(matches!(cache.lookup("key1", t), Lookup::Found(_)));
    }
}

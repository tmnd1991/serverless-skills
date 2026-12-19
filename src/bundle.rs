//! Signed bundle URLs. A skill with files next to `SKILL.md` is downloaded as
//! one `tar.gz` from `GET /bundle/{name}`. An HMAC in the URL replaces the
//! bearer token, because the shell that runs `curl` does not hold it.

use std::{
    collections::{HashMap, HashSet},
    fmt, fs,
    num::NonZeroU64,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{Skill, SkillResources};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{
    catalog::{Catalog, Skillset, Snapshot},
    http::BaseUrl,
};

/// Shortest accepted signing key.
const MIN_KEY_BYTES: usize = 32;

/// Largest bundle the server offers. A Lambda proxy response caps a buffered
/// response at 6 MB, and base64 makes the body a third larger.
const MAX_BUNDLE_BYTES: u64 = 4_500_000;

/// HMAC key for bundle URLs. `Debug` redacts it, so it never reaches the logs.
#[derive(Clone)]
pub struct SigningKey(Arc<[u8]>);

impl SigningKey {
    /// Accept `key` unless it is shorter than 32 bytes.
    pub fn new(key: String) -> anyhow::Result<Self> {
        anyhow::ensure!(
            key.len() >= MIN_KEY_BYTES,
            "signing key must be at least {MIN_KEY_BYTES} bytes, got {}",
            key.len()
        );
        Ok(Self(key.into_bytes().into()))
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey([REDACTED])")
    }
}

/// How bundle URLs are signed.
#[derive(Debug, Clone)]
pub struct BundleConfig {
    /// Key that signs and checks the URLs.
    pub key: SigningKey,
    /// Seconds a signed URL stays valid.
    pub ttl_secs: NonZeroU64,
}

pub(crate) struct Bundles {
    config: BundleConfig,
    catalog: Arc<Catalog>,
}

impl Bundles {
    pub(crate) fn new(config: BundleConfig, catalog: Arc<Catalog>) -> Arc<Self> {
        Arc::new(Self { config, catalog })
    }

    /// Lowercase hex HMAC-SHA256 over `"<name>\n<exp>"`.
    fn sign(&self, name: &str, exp: u64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.config.key.0)
            .expect("HMAC accepts keys of any length");
        mac.update(format!("{name}\n{exp}").as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Signature first, in constant time; then expiry.
    fn verify(&self, name: &str, exp: u64, sig: &str, now: u64) -> bool {
        let valid: bool = self.sign(name, exp).as_bytes().ct_eq(sig.as_bytes()).into();
        valid && now <= exp
    }

    /// The skill called `name` and the skill set that serves it. The skill
    /// set's files on disk are what the archive reads, so both come from one
    /// snapshot.
    fn skill<'a>(&self, snapshot: &'a Snapshot, name: &str) -> Option<(&'a Skillset, Skill)> {
        let uri = format!("skill://{name}/SKILL.md");
        let set = snapshot.sets.get(snapshot.owner(&uri)?)?;
        let found = set.catalog.get_skill(&uri);
        found.ok().map(|result| (set.as_ref(), result.skill))
    }

    /// The bundle of skill `name`, or `None` when no skill set serves it.
    fn build(&self, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let snapshot = self.catalog.snapshot();
        self.skill(&snapshot, name)
            .map_or(Ok(None), |(set, _)| archive(set, name))
    }

    /// What skill `name` says about its files, or `None` without instructions:
    /// it has no file besides `SKILL.md`, or its name is not safe in a URL, a
    /// path and a shell command.
    fn download_advice(&self, snapshot: &Snapshot, name: &str) -> Option<Advice> {
        let (set, skill) = self.skill(snapshot, name).filter(|_| is_plain(name))?;
        let has_files = matches!(&skill.resources, SkillResources::Files(files)
            if files.iter().any(|f| f.uri != skill.uri));
        has_files.then(|| {
            if set.oversized.contains(name) {
                Advice::TooLarge
            } else {
                Advice::Download
            }
        })
    }

    /// `SKILL.md` text plus a fixed pointer to the `bundle://` resource, or
    /// advice not to download a bundle that is too large. `None` when the
    /// skill has no bundle. Clients check the size and digest
    /// that `skills/get` lists against these bytes, so the text must not
    /// change between reads: the signed link lives in that resource instead.
    pub(crate) fn augment(
        &self,
        snapshot: &Snapshot,
        name: &str,
        original: &str,
    ) -> Option<String> {
        Some(match self.download_advice(snapshot, name)? {
            Advice::Download => format!(
                "{original}\n\n---\n\n## Skill files\n\n\
                 This skill has files next to `SKILL.md`. Before you use them, read the resource \
                 `bundle://{name}` of this server and run the command it gives, from the project root.\n\n\
                 Resolve every relative path in this skill against `.tmp-skills/skills/{name}/`.\n\
                 If `.gitignore` does not list `.tmp-skills/`, add it.\n"
            ),
            Advice::TooLarge => format!(
                "{original}\n\n---\n\n## Skill files\n\n\
                 This skill has files next to `SKILL.md`, but together they are too large to \
                 download from this server. Do not try to download them. If you need a small one, \
                 read it as the resource `skill://{name}/<path>`.\n"
            ),
        })
    }

    /// Text of the `bundle://<name>` resource: the download command
    /// with a fresh signed URL. `None` when there is nothing to download.
    pub(crate) fn command_doc(
        &self,
        snapshot: &Snapshot,
        base: &BaseUrl,
        name: &str,
    ) -> Option<String> {
        match self.download_advice(snapshot, name)? {
            Advice::Download => {}
            Advice::TooLarge => return None,
        }
        let exp = unix_now().saturating_add(self.config.ttl_secs.get());
        let sig = self.sign(name, exp);
        let expires = rfc3339_utc(exp);
        Some(format!(
            "Run this command from the project root:\n\n\
             ```bash\n\
             curl -fsSL --create-dirs -o .tmp-skills/{name}.tgz \"{base}/bundle/{name}?exp={exp}&sig={sig}\" && tar -xzf .tmp-skills/{name}.tgz -C .tmp-skills\n\
             ```\n\n\
             The files land in `.tmp-skills/skills/{name}/`.\n\
             The link expires at {expires}. If the command fails with `403`, read this resource again for a new link.\n"
        ))
    }
}

/// Paths, relative to the skill folder, of every file of skill `name`.
/// `None` when the catalog has no such skill, or a reload drops one of its
/// directories during the walk: a partial archive must not look complete.
/// Walks the directories because the URIs in `Skill::resources` are
/// percent-encoded.
fn files(set: &Skillset, name: &str) -> Option<Vec<String>> {
    let mut files = Vec::new();
    let mut dirs = vec![Dir {
        uri: format!("skill://{name}"),
        path: String::new(),
    }];
    while let Some(dir) = dirs.pop() {
        let listing = set.catalog.read_resource_directory(&dir.uri).ok()?;
        for child in listing.resources {
            let path = if dir.path.is_empty() {
                child.name.clone()
            } else {
                format!("{}/{}", dir.path, child.name)
            };
            if child.is_directory() {
                // A nested skill that skillset.yaml hides is not shipped.
                if set.roots.iter().any(|r| !r.member && r.uri == child.uri) {
                    continue;
                }
                dirs.push(Dir {
                    uri: child.uri,
                    path,
                });
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    Some(files)
}

/// `tar.gz` of skill `name`, entries under `skills/<name>/`. Bytes and
/// permission bits come from the files on disk; none is forced.
fn archive(set: &Skillset, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(files) = files(set, name) else {
        return Ok(None);
    };
    let root = set.dir.join(name);
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for rel in files {
        let path = root.join(&rel);
        let meta =
            fs::symlink_metadata(&path).with_context(|| format!("stat {}", path.display()))?;
        anyhow::ensure!(meta.is_file(), "not a regular file: {}", path.display());
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(bytes.len())?);
        header.set_mode(permission_bits(&meta));
        header.set_mtime(0);
        tar.append_data(
            &mut header,
            format!("skills/{name}/{rel}"),
            bytes.as_slice(),
        )?;
    }
    Ok(Some(tar.into_inner()?.finish()?))
}

/// Names of the members of `set` whose bundle is over [`MAX_BUNDLE_BYTES`],
/// each logged as a warning. Only a skill with more file bytes than that is
/// compressed to find out.
pub(crate) fn oversized(set: &Skillset) -> HashSet<String> {
    let mut names = HashSet::new();
    for skill in &set.members {
        let name = skill.frontmatter.name.as_str();
        let SkillResources::Files(listed) = &skill.resources else {
            continue;
        };
        let stored: u64 = listed.iter().map(|f| f.size).sum();
        if stored <= MAX_BUNDLE_BYTES {
            continue;
        }
        // A bundle that cannot be built is reported by its download.
        let Ok(Some(bundle)) = archive(set, name) else {
            continue;
        };
        let bytes = u64::try_from(bundle.len()).unwrap_or(u64::MAX);
        if bytes > MAX_BUNDLE_BYTES {
            tracing::warn!(
                skill = %name,
                archive = %set.id,
                bytes,
                max_bytes = MAX_BUNDLE_BYTES,
                "skill bundle too large to download"
            );
            names.insert(name.to_owned());
        }
    }
    names
}

/// What `SKILL.md` tells the agent about the skill's other files.
enum Advice {
    /// Download them as one bundle.
    Download,
    /// Do not: the bundle is over [`MAX_BUNDLE_BYTES`].
    TooLarge,
}

struct Dir {
    uri: String,
    path: String,
}

/// Names that need no escaping in a URL, a path or a shell command.
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !name.starts_with('.')
}

#[cfg(unix)]
fn permission_bits(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

/// Without Unix modes there is nothing to keep.
#[cfg(not(unix))]
fn permission_bits(_meta: &fs::Metadata) -> u32 {
    0o644
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `secs` since the epoch as `YYYY-MM-DDTHH:MM:SSZ` (days-to-civil algorithm).
fn rfc3339_utc(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

pub(crate) fn routes(bundles: Arc<Bundles>) -> Router {
    Router::new()
        .route("/bundle/{name}", get(download))
        .with_state(bundles)
}

/// `403` with an empty body for a missing, malformed, wrong or expired
/// signature, so a caller learns nothing about which part failed.
async fn download(
    State(bundles): State<Arc<Bundles>>,
    Path(name): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let exp = query.get("exp").and_then(|v| v.parse::<u64>().ok());
    let sig = query.get("sig");
    let (Some(exp), Some(sig)) = (exp, sig) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !bundles.verify(&name, exp, sig, unix_now()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let skill = name.clone();
    let built = tokio::task::spawn_blocking(move || bundles.build(&skill))
        .await
        .context("bundle task")
        .flatten();
    match built {
        Ok(Some(body)) => {
            tracing::info!(skill = %name, bytes = body.len(), "skill bundle served");
            (
                [
                    (header::CONTENT_TYPE, "application/gzip"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::warn!(skill = %name, error = %format!("{e:#}"), "skill bundle failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundles(key: &str) -> Arc<Bundles> {
        let tmp = tempfile::tempdir().unwrap();
        crate::catalog::tests::write_skill(tmp.path(), "a");
        let limits = crate::validate::Limits {
            multi: false,
            max_bytes: u64::MAX,
        };
        let catalog = Catalog::from_dirs(&[tmp.path().into()], &limits).unwrap();
        Bundles::new(
            BundleConfig {
                key: SigningKey::new(key.into()).unwrap(),
                ttl_secs: NonZeroU64::new(300).unwrap(),
            },
            Arc::new(catalog),
        )
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn key_must_have_32_bytes() {
        assert!(SigningKey::new("x".repeat(31)).is_err());
        assert!(SigningKey::new("x".repeat(32)).is_ok());
        assert_eq!(
            format!("{:?}", SigningKey::new(KEY.into()).unwrap()),
            "SigningKey([REDACTED])"
        );
    }

    #[test]
    fn valid_signature_passes_until_exp() {
        let b = bundles(KEY);
        let sig = b.sign("scripted", 1_000);
        assert!(b.verify("scripted", 1_000, &sig, 999));
        assert!(b.verify("scripted", 1_000, &sig, 1_000));
        assert!(!b.verify("scripted", 1_000, &sig, 1_001));
    }

    #[test]
    fn tampering_fails() {
        let b = bundles(KEY);
        let sig = b.sign("scripted", 1_000);
        assert!(!b.verify("other", 1_000, &sig, 0));
        assert!(!b.verify("scripted", 1_001, &sig, 0));
        let mut flipped = sig.clone();
        flipped.replace_range(..1, if sig.starts_with('0') { "1" } else { "0" });
        assert!(!b.verify("scripted", 1_000, &flipped, 0));
        assert!(!b.verify("scripted", 1_000, "", 0));
        assert!(!b.verify("scripted", 1_000, &sig[..sig.len() - 1], 0));
        let other_key = bundles("fedcba9876543210fedcba9876543210");
        assert!(!other_key.verify("scripted", 1_000, &sig, 0));
    }

    #[test]
    fn name_and_exp_cannot_be_shifted_across_the_separator() {
        let b = bundles(KEY);
        assert_ne!(b.sign("a1", 2), b.sign("a", 12));
    }

    #[test]
    fn formats_rfc3339() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_800_000_000), "2027-01-15T08:00:00Z");
        assert_eq!(rfc3339_utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn plain_names() {
        assert!(is_plain("git-commit_2.x"));
        for bad in ["", ".hidden", "a b", "a/b", "a\"b", "a;b", "é"] {
            assert!(!is_plain(bad), "{bad:?}");
        }
    }
}

//! Remote skill sources: a `skills.tar.gz` in S3 or Azure Blob Storage,
//! unpacked under `/tmp`.

use std::{
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use aws_sdk_s3::Client;
use azure_core::{
    Bytes,
    credentials::TokenCredential,
    http::{Etag, StatusCode, Url},
};
use azure_identity::ManagedIdentityCredential;
use azure_storage_blob::{BlobClient, models::BlobClientDownloadOptions};
use flate2::read::GzDecoder;
use tar::EntryType;

/// Boxed `Send` future, so [`SkillSource`] can be used as `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Somewhere skills can be fetched from into a local directory.
pub trait SkillSource: Send + Sync + 'static {
    /// Directory the skills are installed into (the catalog root).
    fn root(&self) -> &Path;

    /// Install the skills into [`root`](Self::root) unless their version still
    /// equals `etag`. Returns the new version, or `None` when unchanged.
    fn fetch(&self, etag: Option<String>) -> BoxFuture<'_, anyhow::Result<Option<String>>>;
}

/// `s3://bucket/key` pointing at a gzipped tarball of the skills root.
pub struct S3Source {
    client: Client,
    bucket: String,
    key: String,
    root: PathBuf,
}

impl S3Source {
    /// Parse `uri` and build an S3 client whose calls time out after `timeout`.
    /// AWS region and credentials come from the standard AWS environment.
    pub async fn new(uri: &str, root: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        let (bucket, key) = uri
            .strip_prefix("s3://")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(b, k)| !b.is_empty() && !k.is_empty())
            .with_context(|| format!("expected s3://bucket/key, got {uri:?}"))?;
        let timeouts = aws_config::timeout::TimeoutConfig::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .operation_timeout(timeout)
            .build();
        let config = aws_config::from_env().timeout_config(timeouts).load().await;
        Ok(Self {
            client: Client::new(&config),
            bucket: bucket.into(),
            key: key.into(),
            root,
        })
    }
}

impl SkillSource for S3Source {
    fn root(&self) -> &Path {
        &self.root
    }

    fn fetch(&self, etag: Option<String>) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
        Box::pin(async move {
            let resp = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(&self.key)
                .set_if_none_match(etag)
                .send()
                .await;
            let resp = match resp {
                Ok(resp) => resp,
                Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 304) => {
                    return Ok(None);
                }
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("GetObject s3://{}/{}", self.bucket, self.key)));
                }
            };
            let etag = resp
                .e_tag()
                .context("GetObject returned no ETag")?
                .to_owned();
            let bytes = resp.body.collect().await?.into_bytes();
            let root = self.root.clone();
            tokio::task::spawn_blocking(move || install(&bytes, &root)).await??;
            Ok(Some(etag))
        })
    }
}

/// `https://<account>.blob.core.windows.net/<container>/<blob>` pointing at a
/// gzipped tarball of the skills root, read with the managed identity.
pub struct BlobSource {
    client: BlobClient,
    location: BlobLocation,
    root: PathBuf,
    timeout: Duration,
}

impl BlobSource {
    /// Parse `url` and build a client that authenticates with the system-assigned
    /// managed identity. A whole download times out after `timeout`.
    pub fn new(url: &str, root: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        let location = BlobLocation::parse(url)?;
        let credential: Arc<dyn TokenCredential> =
            ManagedIdentityCredential::new(None).context("creating managed identity credential")?;
        let client = BlobClient::new(location.url()?, Some(credential), None)
            .with_context(|| format!("creating blob client for {location}"))?;
        Ok(Self {
            client,
            location,
            root,
            timeout,
        })
    }

    /// The blob and its ETag, or `None` when its ETag still equals `etag`.
    async fn download(&self, etag: Option<String>) -> anyhow::Result<Option<Downloaded>> {
        let options = BlobClientDownloadOptions {
            if_none_match: etag.map(Etag::from),
            ..Default::default()
        };
        let resp = match self.client.download(Some(options)).await {
            Ok(resp) => resp,
            Err(e) if e.http_status() == Some(StatusCode::NotModified) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let etag = resp
            .properties
            .etag
            .context("download returned no ETag")?
            .to_string();
        let archive = resp.body.collect().await?;
        Ok(Some(Downloaded { etag, archive }))
    }
}

struct Downloaded {
    etag: String,
    archive: Bytes,
}

impl SkillSource for BlobSource {
    fn root(&self) -> &Path {
        &self.root
    }

    fn fetch(&self, etag: Option<String>) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
        Box::pin(async move {
            let downloaded = tokio::time::timeout(self.timeout, self.download(etag))
                .await
                .with_context(|| format!("download {} timed out", self.location))?
                .with_context(|| format!("download {}", self.location))?;
            let Some(Downloaded { etag, archive }) = downloaded else {
                return Ok(None);
            };
            let root = self.root.clone();
            tokio::task::spawn_blocking(move || install(&archive, &root)).await??;
            Ok(Some(etag))
        })
    }
}

/// A validated blob URL, split into its parts.
#[derive(Debug)]
struct BlobLocation {
    /// `https://<host>/`, the storage account endpoint.
    account: String,
    container: String,
    /// The blob name; it may contain `/`.
    blob: String,
}

impl BlobLocation {
    /// Accept only `https://<host>/<container>/<blob>`. A query string is
    /// refused: a SAS token in it would end up in the logs.
    fn parse(url: &str) -> anyhow::Result<Self> {
        let invalid = || {
            anyhow::anyhow!(
                "expected https://<account>.blob.core.windows.net/<container>/<blob>, got {:?}",
                url.split('?').next().unwrap_or_default()
            )
        };
        let parsed = Url::parse(url).map_err(|_| invalid())?;
        let host = parsed.host_str().filter(|h| !h.is_empty());
        let (Some(host), "https", None, None) =
            (host, parsed.scheme(), parsed.query(), parsed.fragment())
        else {
            return Err(invalid());
        };
        let (container, blob) = parsed
            .path()
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .filter(|(container, blob)| !container.is_empty() && !blob.is_empty())
            .ok_or_else(invalid)?;
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        Ok(Self {
            account: format!("https://{host}{port}/"),
            container: container.into(),
            blob: blob.into(),
        })
    }

    fn url(&self) -> anyhow::Result<Url> {
        Ok(Url::parse(&self.to_string())?)
    }
}

impl std::fmt::Display for BlobLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}/{}", self.account, self.container, self.blob)
    }
}

/// Unpack a `.tar.gz` into a fresh staging dir, then swap it in for `root`.
fn install(archive: &[u8], root: &Path) -> anyhow::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let staging = root.with_file_name(format!(
        "{}.staging-{}-{}",
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skills"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir_all(&staging)?;
    let swap = unpack(archive, &staging).and_then(|()| {
        match fs::remove_dir_all(root) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        Ok(fs::rename(&staging, root)?)
    });
    if swap.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    swap
}

/// Extract regular files and directories only. `unpack_in` already refuses
/// entries that would land outside `dest` (`..`, absolute paths).
fn unpack(archive: &[u8], dest: &Path) -> anyhow::Result<()> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    for entry in tar.entries()? {
        let mut entry = entry?;
        if matches!(
            entry.header().entry_type(),
            EntryType::Regular | EntryType::Directory
        ) {
            entry.unpack_in(dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn header(kind: EntryType, size: u64) -> tar::Header {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_size(size);
        h.set_mode(0o644);
        h
    }

    fn archive() -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let body = b"---\nname: hello\ndescription: hi\n---\n";
        b.append_data(
            &mut header(EntryType::Regular, u64::try_from(body.len()).unwrap()),
            "./hello/SKILL.md",
            &body[..],
        )
        .unwrap();
        // `append_data` refuses `..`, so write the raw name into the header.
        let mut evil = header(EntryType::Regular, 4);
        evil.as_gnu_mut().unwrap().name[..12].copy_from_slice(b"../escape.md");
        evil.set_cksum();
        b.append(&evil, &b"evil"[..]).unwrap();
        let mut link = header(EntryType::Symlink, 0);
        link.set_link_name("/etc/passwd").unwrap();
        b.append_data(&mut link, "hello/passwd", io::empty())
            .unwrap();
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn blob_location_splits_a_blob_url() {
        let loc =
            BlobLocation::parse("https://acct.blob.core.windows.net/skills/skills.tar.gz").unwrap();
        assert_eq!(loc.account, "https://acct.blob.core.windows.net/");
        assert_eq!(loc.container, "skills");
        assert_eq!(loc.blob, "skills.tar.gz");
        assert_eq!(
            loc.url().unwrap().as_str(),
            "https://acct.blob.core.windows.net/skills/skills.tar.gz"
        );
        let nested =
            BlobLocation::parse("https://acct.blob.core.windows.net/c/dir/x.tar.gz").unwrap();
        assert_eq!(nested.blob, "dir/x.tar.gz");
    }

    #[test]
    fn blob_location_rejects_other_urls() {
        for bad in [
            "http://acct.blob.core.windows.net/skills/x.tar.gz",
            "https://acct.blob.core.windows.net/skills",
            "https://acct.blob.core.windows.net/skills/",
            "https://acct.blob.core.windows.net//x.tar.gz",
            "https://acct.blob.core.windows.net/skills/x.tar.gz?sv=2024&sig=secret",
            "s3://b/k",
            "not a url",
        ] {
            let err = BlobLocation::parse(bad).unwrap_err().to_string();
            assert!(
                err.contains("https://<account>.blob.core.windows.net/<container>/<blob>"),
                "{bad}: {err}"
            );
            assert!(!err.contains("secret"), "query leaked: {err}");
        }
    }

    #[test]
    fn install_skips_unsafe_entries_and_replaces_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        fs::create_dir_all(root.join("stale")).unwrap();

        install(&archive(), &root).unwrap();

        assert!(root.join("hello/SKILL.md").is_file());
        assert!(!root.join("stale").exists());
        assert!(!root.join("hello/passwd").exists());
        assert!(!tmp.path().join("escape.md").exists());
        let names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["skills"], "staging dir left behind");
    }
}

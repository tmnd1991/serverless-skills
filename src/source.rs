//! Remote skill sources: a `skills.tar.gz` in S3, streamed and unpacked into a
//! directory the caller chooses, and an S3 prefix that lists such tarballs.

use std::{
    fs,
    future::Future,
    io::{self, Read},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use aws_sdk_s3::{Client, primitives::ByteStream};
use flate2::read::GzDecoder;
use tar::EntryType;

const MIB: u64 = 1024 * 1024;

/// Boxed `Send` future, so [`SkillSource`] can be used as `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a fetch found.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    /// The version the caller already has is current; nothing was unpacked.
    Unchanged,
    /// A new version was unpacked into the directory the caller gave.
    Updated {
        /// The new version.
        etag: String,
        /// Bytes of regular files unpacked.
        bytes: u64,
    },
}

/// Somewhere skills can be fetched from into a local directory.
pub trait SkillSource: Send + Sync + 'static {
    /// How logs and errors name this source.
    fn id(&self) -> String;

    /// Unpack the skills into `dest`, a directory the caller owns and removes
    /// again when it does not use it, unless their version still equals
    /// `etag`. `max_bytes` bounds what may be unpacked.
    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>>;
}

/// Somewhere that names the archives to serve, asked again on each refresh.
pub trait Discovery: Send + Sync + 'static {
    /// How logs and errors name this place.
    fn id(&self) -> String;

    /// The archives there now, in a stable order. May stop once it has found
    /// more than `limit`, so the caller can refuse the answer.
    fn list(&self, limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>>;
}

/// `s3://bucket/key` pointing at a gzipped tarball of the skills root.
pub struct S3Source {
    client: Client,
    bucket: String,
    key: String,
}

impl S3Source {
    /// The AWS config every S3 call uses: region and credentials from the
    /// standard AWS environment, calls timing out after `timeout`. Load it
    /// once and share it between archives.
    pub async fn sdk_config(timeout: Duration) -> aws_config::SdkConfig {
        let timeouts = aws_config::timeout::TimeoutConfig::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .operation_timeout(timeout)
            .build();
        aws_config::from_env().timeout_config(timeouts).load().await
    }

    /// Parse `uri` and build an S3 client from `config`.
    pub fn with_config(config: &aws_config::SdkConfig, uri: &str) -> anyhow::Result<Self> {
        let (bucket, key) = split_uri(uri)
            .filter(|(_, k)| !k.is_empty())
            .with_context(|| format!("expected s3://bucket/key, got {uri:?}"))?;
        Ok(Self {
            client: Client::new(config),
            bucket: bucket.into(),
            key: key.into(),
        })
    }

    /// [`sdk_config`](Self::sdk_config) and [`with_config`](Self::with_config) in one.
    pub async fn new(uri: &str, timeout: Duration) -> anyhow::Result<Self> {
        Self::with_config(&Self::sdk_config(timeout).await, uri)
    }
}

/// `s3://bucket/prefix/`: every `*.tar.gz` directly under the prefix is one
/// archive.
pub struct S3Prefix {
    client: Client,
    bucket: String,
    prefix: String,
}

/// Archive keys must end with this.
const ARCHIVE_SUFFIX: &str = ".tar.gz";

impl S3Prefix {
    /// Parse `uri` and build an S3 client whose calls time out after `timeout`.
    /// A prefix without a trailing `/` gets one.
    pub async fn new(uri: &str, timeout: Duration) -> anyhow::Result<Self> {
        let (bucket, prefix) = split_uri(uri)
            .filter(|(_, p)| !p.is_empty() && *p != "/")
            .with_context(|| format!("expected s3://bucket/prefix/, got {uri:?}"))?;
        let prefix = if prefix.ends_with('/') {
            prefix.to_owned()
        } else {
            format!("{prefix}/")
        };
        Ok(Self {
            client: Client::new(&S3Source::sdk_config(timeout).await),
            bucket: bucket.into(),
            prefix,
        })
    }
}

impl Discovery for S3Prefix {
    fn id(&self) -> String {
        format!("s3://{}/{}", self.bucket, self.prefix)
    }

    /// The archives directly under the prefix, sorted by key.
    fn list(&self, limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>> {
        Box::pin(async move {
            let mut keys = Vec::new();
            let mut token = None;
            loop {
                let page = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(&self.prefix)
                    .delimiter("/")
                    .set_continuation_token(token)
                    .send()
                    .await
                    .with_context(|| format!("ListObjectsV2 {}", self.id()))?;
                keys.extend(
                    page.contents()
                        .iter()
                        .filter_map(|object| object.key())
                        .filter(|key| is_archive_key(key, &self.prefix))
                        .map(str::to_owned),
                );
                token = page.next_continuation_token().map(str::to_owned);
                if token.is_none() || keys.len() > limit {
                    break;
                }
            }
            keys.sort();
            Ok(keys
                .into_iter()
                .map(|key| -> Arc<dyn SkillSource> {
                    Arc::new(S3Source {
                        client: self.client.clone(),
                        bucket: self.bucket.clone(),
                        key,
                    })
                })
                .collect())
        })
    }
}

/// A `*.tar.gz` directly under `prefix`, with a name before the suffix.
fn is_archive_key(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(ARCHIVE_SUFFIX))
        .is_some_and(|stem| !stem.is_empty() && !stem.contains('/'))
}

/// `s3://bucket/rest` → `(bucket, rest)`, with a non-empty bucket.
fn split_uri(uri: &str) -> Option<(&str, &str)> {
    uri.strip_prefix("s3://")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(b, _)| !b.is_empty())
}

impl SkillSource for S3Source {
    fn id(&self) -> String {
        format!("s3://{}/{}", self.bucket, self.key)
    }

    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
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
                    return Ok(Fetched::Unchanged);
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
            // Unpack straight from the response stream: no tarball on disk.
            let reader = BodyReader {
                body: resp.body,
                handle: tokio::runtime::Handle::current(),
                chunk: Vec::new(),
                pos: 0,
            };
            let bytes =
                tokio::task::spawn_blocking(move || unpack(reader, &dest, max_bytes)).await??;
            Ok(Fetched::Updated { etag, bytes })
        })
    }
}

/// Blocking [`Read`] over an S3 response body. Only used on a blocking thread.
struct BodyReader {
    body: ByteStream,
    handle: tokio::runtime::Handle,
    chunk: Vec<u8>,
    pos: usize,
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.chunk.len() {
            match self.handle.block_on(self.body.try_next()) {
                Ok(Some(next)) => {
                    self.chunk = next.to_vec();
                    self.pos = 0;
                }
                Ok(None) => return Ok(0),
                Err(e) => return Err(io::Error::other(e)),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Extract regular files only, and the directories they need. Directory entries
/// are skipped: their mode could make a directory read-only, which blocks both
/// the files inside it and its later removal. `unpack_in` already refuses
/// entries that would land outside `dest` (`..`, absolute paths). Stops before
/// the file that would take the total past `max_bytes`. Returns the total.
fn unpack(archive: impl Read, dest: &Path, max_bytes: u64) -> anyhow::Result<u64> {
    fs::create_dir_all(dest)?;
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    let mut total: u64 = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind != EntryType::Regular {
            continue;
        }
        total = total.saturating_add(entry.size());
        anyhow::ensure!(
            total <= max_bytes,
            "skills tarball unpacks to more than the limit of {} MiB",
            max_bytes / MIB
        );
        entry.unpack_in(dest)?;
    }
    Ok(total)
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

    /// One `skill-<i>/SKILL.md` of `size` bytes for each entry of `sizes`.
    fn archive_of(sizes: &[usize]) -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (i, &size) in sizes.iter().enumerate() {
            let body = vec![b'x'; size];
            b.append_data(
                &mut header(EntryType::Regular, u64::try_from(size).unwrap()),
                format!("skill-{i}/SKILL.md"),
                &body[..],
            )
            .unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn only_tarballs_directly_under_the_prefix_are_archives() {
        let p = "skillsets/";
        assert!(is_archive_key("skillsets/aws.tar.gz", p));
        assert!(!is_archive_key("skillsets/.tar.gz", p));
        assert!(!is_archive_key("skillsets/nested/aws.tar.gz", p));
        assert!(!is_archive_key("skillsets/aws.tgz", p));
        assert!(!is_archive_key("skillsets/README.md", p));
        assert!(!is_archive_key("other/aws.tar.gz", p));
    }

    #[tokio::test]
    async fn prefix_uris_are_checked_and_get_a_trailing_slash() {
        let timeout = Duration::from_secs(1);
        let prefix = S3Prefix::new("s3://b/skillsets", timeout).await.unwrap();
        assert_eq!(prefix.id(), "s3://b/skillsets/");
        for bad in ["s3://b/", "s3://b//", "s3:///p/", "b/p/", "s3://b"] {
            assert!(S3Prefix::new(bad, timeout).await.is_err(), "{bad}");
        }
    }

    #[test]
    fn unpack_refuses_a_tarball_over_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let half = 512 * 1024 + 1;

        let err = unpack(&archive_of(&[half, half])[..], tmp.path(), MIB).unwrap_err();

        assert!(format!("{err:#}").contains("limit of 1 MiB"), "{err:#}");
    }

    #[test]
    fn unpack_accepts_a_tarball_exactly_at_the_limit_and_counts_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("new");

        let bytes = unpack(&archive_of(&[512 * 1024, 512 * 1024])[..], &dest, MIB).unwrap();

        assert_eq!(bytes, MIB);
        assert!(dest.join("skill-1/SKILL.md").is_file());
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

    #[cfg(unix)]
    #[test]
    fn unpack_accepts_read_only_directories() {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut dir = header(EntryType::Directory, 0);
        dir.set_mode(0o555);
        b.append_data(&mut dir, "hello", io::empty()).unwrap();
        b.append_data(
            &mut header(EntryType::Regular, 1),
            "hello/SKILL.md",
            &b"x"[..],
        )
        .unwrap();
        let archive = b.into_inner().unwrap().finish().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");

        unpack(&archive[..], &root, MIB).unwrap();

        assert!(root.join("hello/SKILL.md").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unpack_skips_unsafe_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");

        unpack(&archive()[..], &root, MIB).unwrap();

        assert!(root.join("hello/SKILL.md").is_file());
        assert!(!root.join("hello/passwd").exists());
        assert!(!tmp.path().join("escape.md").exists());
    }
}

//! Remote skill sources: a `skills.tar.gz` in S3, unpacked under `/tmp`.

use std::{
    fs,
    future::Future,
    io::{self, Read},
    num::NonZeroU64,
    path::{Path, PathBuf},
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::Context;
use aws_sdk_s3::Client;
use flate2::read::GzDecoder;
use tar::EntryType;
use tokio::io::AsyncWriteExt;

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

/// Most bytes of regular files one skills tarball may unpack to.
///
/// The catalog holds every file's bytes in memory, and a reload holds the old
/// and the new snapshot at once. This bound keeps a large or hostile tarball
/// from running the function out of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnpackLimit(NonZeroU64);

impl UnpackLimit {
    /// A limit of `mib` MiB.
    pub fn from_mib(mib: NonZeroU64) -> anyhow::Result<Self> {
        let bytes = mib
            .checked_mul(NonZeroU64::new(1024 * 1024).expect("1 MiB is not zero"))
            .context("unpack limit overflows u64 bytes")?;
        Ok(Self(bytes))
    }

    fn bytes(self) -> u64 {
        self.0.get()
    }
}

/// `s3://bucket/key` pointing at a gzipped tarball of the skills root.
pub struct S3Source {
    client: Client,
    bucket: String,
    key: String,
    root: PathBuf,
    limit: UnpackLimit,
}

impl S3Source {
    /// Parse `uri` and build an S3 client whose calls time out after `timeout`.
    /// A tarball over `limit` is refused. AWS region and credentials come from
    /// the standard AWS environment.
    pub async fn new(
        uri: &str,
        root: PathBuf,
        timeout: Duration,
        limit: UnpackLimit,
    ) -> anyhow::Result<Self> {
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
            limit,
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
            // Stream to disk: the archive never sits in memory next to the catalog.
            let download = Download::new(&self.root);
            let mut file = tokio::fs::File::create(&download.0)
                .await
                .with_context(|| format!("create {}", download.0.display()))?;
            let mut body = resp.body;
            while let Some(chunk) = body.try_next().await? {
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            drop(file);
            let root = self.root.clone();
            let limit = self.limit;
            tokio::task::spawn_blocking(move || {
                let archive = fs::File::open(&download.0)
                    .with_context(|| format!("open {}", download.0.display()))?;
                install(io::BufReader::new(archive), &root, limit)
            })
            .await??;
            Ok(Some(etag))
        })
    }
}

/// A path next to `root`, unique to this process and call.
fn sibling(root: &Path, kind: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    root.with_file_name(format!(
        "{}.{kind}-{}-{}",
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skills"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    ))
}

/// The downloaded archive, deleted on drop, so a failed or cancelled refresh
/// leaves nothing in `/tmp`.
struct Download(PathBuf);

impl Download {
    fn new(root: &Path) -> Self {
        Self(sibling(root, "download"))
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Unpack a `.tar.gz` into a fresh staging dir, then swap it in for `root`.
fn install(archive: impl Read, root: &Path, limit: UnpackLimit) -> anyhow::Result<()> {
    let staging = sibling(root, "staging");
    fs::create_dir_all(&staging)?;
    let swap = unpack(archive, &staging, limit).and_then(|()| {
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
/// entries that would land outside `dest` (`..`, absolute paths). Stops before
/// the file that would take the total past `limit`.
fn unpack(archive: impl Read, dest: &Path, limit: UnpackLimit) -> anyhow::Result<()> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    let mut total: u64 = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind == EntryType::Regular {
            total = total.saturating_add(entry.header().size()?);
            anyhow::ensure!(
                total <= limit.bytes(),
                "skills tarball unpacks to more than the limit of {} MiB",
                limit.bytes() / (1024 * 1024)
            );
        }
        if matches!(kind, EntryType::Regular | EntryType::Directory) {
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

    fn mib(n: u64) -> UnpackLimit {
        UnpackLimit::from_mib(NonZeroU64::new(n).unwrap()).unwrap()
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
    fn install_refuses_a_tarball_over_the_limit_and_keeps_the_old_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        fs::create_dir_all(root.join("old")).unwrap();
        let half = 512 * 1024 + 1;

        let err = install(&archive_of(&[half, half])[..], &root, mib(1)).unwrap_err();

        assert!(format!("{err:#}").contains("limit of 1 MiB"), "{err:#}");
        assert!(root.join("old").is_dir(), "old skills replaced");
        let names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["skills"], "staging dir left behind");
    }

    #[test]
    fn install_accepts_a_tarball_exactly_at_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");

        install(&archive_of(&[512 * 1024, 512 * 1024])[..], &root, mib(1)).unwrap();

        assert!(root.join("skill-1/SKILL.md").is_file());
    }

    #[test]
    fn download_file_is_removed_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let download = Download::new(&tmp.path().join("skills"));
        fs::write(&download.0, b"tgz").unwrap();
        let path = download.0.clone();

        drop(download);

        assert!(!path.exists());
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
    fn install_skips_unsafe_entries_and_replaces_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        fs::create_dir_all(root.join("stale")).unwrap();

        install(&archive()[..], &root, mib(1)).unwrap();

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

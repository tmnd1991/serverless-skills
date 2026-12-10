//! Remote skill sources: a `skills.tar.gz` in S3, streamed and unpacked under `/tmp`.

use std::{
    fs,
    future::Future,
    io::{self, Read},
    path::{Path, PathBuf},
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::Context;
use aws_sdk_s3::{Client, primitives::ByteStream};
use flate2::read::GzDecoder;
use tar::EntryType;

const MIB: u64 = 1024 * 1024;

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
    /// Most bytes of regular files a tarball may unpack to. The catalog holds
    /// them all in memory, twice during a reload.
    max_bytes: u64,
}

impl S3Source {
    /// Parse `uri` and build an S3 client whose calls time out after `timeout`.
    /// A tarball unpacking to more than `max_bytes` is refused. AWS region and
    /// credentials come from the standard AWS environment.
    pub async fn new(
        uri: &str,
        root: PathBuf,
        timeout: Duration,
        max_bytes: u64,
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
            max_bytes,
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
            // Unpack straight from the response stream: no tarball on disk, so
            // `/tmp` holds at most the old and the new tree.
            let reader = BodyReader {
                body: resp.body,
                handle: tokio::runtime::Handle::current(),
                chunk: Vec::new(),
                pos: 0,
            };
            let root = self.root.clone();
            let max_bytes = self.max_bytes;
            tokio::task::spawn_blocking(move || install(reader, &root, max_bytes)).await??;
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

/// Unpack a `.tar.gz` into a fresh staging dir, then swap it in for `root`.
fn install(archive: impl Read, root: &Path, max_bytes: u64) -> anyhow::Result<()> {
    let staging = sibling(root, "staging");
    fs::create_dir_all(&staging)?;
    let swap = unpack(archive, &staging, max_bytes).and_then(|()| {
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
/// the file that would take the total past `max_bytes`.
fn unpack(archive: impl Read, dest: &Path, max_bytes: u64) -> anyhow::Result<()> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    let mut total: u64 = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind == EntryType::Regular {
            total = total.saturating_add(entry.size());
            anyhow::ensure!(
                total <= max_bytes,
                "skills tarball unpacks to more than the limit of {} MiB",
                max_bytes / MIB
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

        let err = install(&archive_of(&[half, half])[..], &root, MIB).unwrap_err();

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

        install(&archive_of(&[512 * 1024, 512 * 1024])[..], &root, MIB).unwrap();

        assert!(root.join("skill-1/SKILL.md").is_file());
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

        install(&archive()[..], &root, MIB).unwrap();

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

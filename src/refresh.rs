//! Loads the archives at cold start and keeps them current.
//!
//! There is no timer: Lambda freezes between invocations. Instead each request
//! starts a refresh once `interval` has passed, waits up to `wait` for it, and
//! otherwise goes on with the current skills while the task keeps running
//! (and later requests wait on that same task rather than starting another).
//!
//! A round fetches every archive in parallel, builds the complete next
//! [`Snapshot`] off to the side, checks that its skill sets can be served
//! together, and swaps it in as a whole. A version that does not pass is never
//! recorded, so the archive is fetched again at the next round.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use tokio::{sync::watch, time::Instant};

use crate::{
    catalog::{Catalog, DirGuard, Origin, Pending, Skillset, Snapshot},
    source::{Fetched, SkillSource},
    validate::{self, Limits},
};

/// Timing knobs for [`Refresher`].
#[derive(Debug, Clone)]
pub struct RefreshConfig {
    /// Minimum time between two refresh starts. Zero checks on every request.
    pub interval: Duration,
    /// How long a request waits for an in-flight refresh before using the
    /// current skills.
    pub wait: Duration,
    /// How long one refresh waits for its archives (fetch + reload). One that
    /// is not done by then counts as failed and does not hold back the others.
    pub task_timeout: Duration,
    /// How long the cold start waits for its archives (fetch + load). One that
    /// is not done by then is left pending. Keep it below the Lambda timeout.
    pub start_timeout: Duration,
}

/// Where archives are unpacked and what they may take together.
#[derive(Debug, Clone)]
pub struct ArchiveConfig {
    /// Directory that holds one unpacked directory per archive and version.
    /// Cleared at start.
    pub work_root: PathBuf,
    /// Most bytes of files all archives may unpack to together. The catalog
    /// holds them in memory, twice during a refresh.
    pub max_bytes: u64,
    /// Several archives are configured: each needs a unique skillset name.
    pub multi: bool,
}

impl ArchiveConfig {
    fn limits(&self) -> Limits {
        Limits {
            multi: self.multi,
            max_bytes: self.max_bytes,
        }
    }
}

/// Keeps a [`Catalog`] in sync with its [`SkillSource`]s, driven by requests.
pub struct Refresher {
    catalog: Arc<Catalog>,
    sources: Vec<Arc<dyn SkillSource>>,
    archives: ArchiveConfig,
    config: RefreshConfig,
    state: Mutex<RefreshState>,
}

struct RefreshState {
    last_start: Instant,
    inflight: Option<watch::Receiver<bool>>,
}

/// One source's answer in a round, already loaded.
struct Archive {
    slot: usize,
    id: String,
    loaded: Loaded,
}

/// Names directories so that no two versions share one.
static GENERATION: AtomicU64 = AtomicU64::new(0);

impl Refresher {
    /// Fetch every archive and serve what loads.
    ///
    /// An archive that cannot be fetched, or is not loaded within
    /// `start_timeout`, is left pending and retried by later refreshes. An archive that fetches but is not valid, or archives that
    /// cannot be served together, fail the start. So does a start where no
    /// archive could be fetched.
    pub async fn start(
        sources: Vec<Arc<dyn SkillSource>>,
        archives: ArchiveConfig,
        config: RefreshConfig,
    ) -> anyhow::Result<(Arc<Catalog>, Arc<Self>)> {
        anyhow::ensure!(!sources.is_empty(), "no skill archive configured");
        let _ = fs::remove_dir_all(&archives.work_root);
        fs::create_dir_all(&archives.work_root)
            .with_context(|| format!("creating {}", archives.work_root.display()))?;

        let fetched = fetch_all(&sources, &archives, &[], config.start_timeout).await;
        let mut sets = Vec::new();
        let mut pending: Vec<Pending> = Vec::new();
        for Archive { slot, id, loaded } in fetched {
            match loaded {
                Loaded::Set(set) => sets.push(Arc::new(*set)),
                Loaded::Unfetched(error) => {
                    tracing::warn!(slot, archive = %id, %error, "skill archive not loaded yet");
                    pending.push(Pending { slot, id, error });
                }
                Loaded::Unchanged => pending.push(Pending {
                    slot,
                    id,
                    error: "the source reported no change before anything was loaded".into(),
                }),
                Loaded::Invalid(e) => return Err(e.context(format!("loading {id}"))),
            }
        }
        for (slot, source) in sources.iter().enumerate() {
            if !sets.iter().any(|s| s.slot == slot) && !pending.iter().any(|p| p.slot == slot) {
                pending.push(Pending {
                    slot,
                    id: source.id(),
                    error: "fetch task failed".into(),
                });
            }
        }
        anyhow::ensure!(
            !sets.is_empty(),
            "no skill archive could be fetched: {}",
            pending
                .iter()
                .map(|p| format!("{}: {}", p.id, p.error))
                .collect::<Vec<_>>()
                .join("; ")
        );
        validate::validate(&sets, &archives.limits())?;
        let catalog = Arc::new(Catalog::new(Snapshot::new(sets, pending)));
        log_loaded(&catalog.snapshot());
        let refresher = Arc::new(Self {
            catalog: catalog.clone(),
            sources,
            archives,
            config,
            state: Mutex::new(RefreshState {
                last_start: Instant::now(),
                inflight: None,
            }),
        });
        Ok((catalog, refresher))
    }

    /// Start a refresh if one is due, then wait (bounded) for the in-flight one.
    pub(crate) async fn maybe_refresh(self: &Arc<Self>) {
        let rx = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &state.inflight {
                Some(rx) => Some(rx.clone()),
                None if state.last_start.elapsed() >= self.config.interval => {
                    // Stamp the start, not the end, so a slow or failing
                    // source is retried once per interval, not per request.
                    state.last_start = Instant::now();
                    let (tx, rx) = watch::channel(false);
                    state.inflight = Some(rx.clone());
                    tokio::spawn(self.clone().run(tx));
                    Some(rx)
                }
                None => None,
            }
        };
        if let Some(mut rx) = rx {
            let _ = tokio::time::timeout(self.config.wait, rx.wait_for(|done| *done)).await;
        }
    }

    async fn run(self: Arc<Self>, done: watch::Sender<bool>) {
        self.round().await;
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .inflight = None;
        done.send_replace(true);
    }

    /// One refresh: fetch, load, check, swap.
    async fn round(&self) {
        let snapshot = self.catalog.snapshot();
        let live = &snapshot.sets;
        let timeout = self.config.task_timeout;
        let fetched = fetch_all(&self.sources, &self.archives, live, timeout).await;

        let mut updates = Vec::new();
        let mut errors: Vec<Pending> = Vec::new();
        for Archive { slot, id, loaded } in fetched {
            match loaded {
                Loaded::Set(set) => updates.push(*set),
                Loaded::Unfetched(error) => errors.push(Pending { slot, id, error }),
                Loaded::Unchanged => {}
                Loaded::Invalid(e) => errors.push(Pending {
                    slot,
                    id: id.clone(),
                    error: format!("{:#}", e.context(format!("loading {id}"))),
                }),
            }
        }
        let merged = merge(live, updates, &self.archives.limits());
        for rejection in merged.rejected {
            errors.push(Pending {
                slot: rejection.slot,
                id: self.sources[rejection.slot].id(),
                error: rejection.reason,
            });
        }
        for e in &errors {
            tracing::warn!(slot = e.slot, archive = %e.id, error = %e.error, "skills refresh failed");
        }

        let now_live: Vec<usize> = merged.sets.iter().map(|s| s.slot).collect();
        let pending: Vec<Pending> = (0..self.sources.len())
            .filter(|slot| !now_live.contains(slot))
            .map(|slot| {
                let error = errors
                    .iter()
                    .find(|e| e.slot == slot)
                    .map(|e| e.error.clone())
                    .or_else(|| {
                        snapshot
                            .pending
                            .iter()
                            .find(|p| p.slot == slot)
                            .map(|p| p.error.clone())
                    });
                Pending {
                    slot,
                    id: self.sources[slot].id(),
                    error: error.unwrap_or_else(|| "not fetched yet".into()),
                }
            })
            .collect();
        let pending_changed = pending.len() != snapshot.pending.len();
        if merged.changed || pending_changed {
            let next = Snapshot::new(merged.sets, pending);
            log_loaded_changes(&snapshot, &next);
            self.catalog.swap(next);
        } else {
            tracing::debug!("skills unchanged");
        }
    }
}

/// Fetch and load every source at once, each archive as soon as its own fetch
/// is done. `live` holds the skill sets being served, whose versions are sent
/// so an unchanged archive costs one `304`. An archive that is not done within
/// `timeout` is reported as unfetched.
async fn fetch_all(
    sources: &[Arc<dyn SkillSource>],
    archives: &ArchiveConfig,
    live: &[Arc<Skillset>],
    timeout: Duration,
) -> Vec<Archive> {
    let deadline = Instant::now().checked_add(timeout);
    let total = live.iter().fold(0u64, |sum, s| sum.saturating_add(s.bytes));
    // Detached tasks, not a JoinSet: when a round times out, a fetch may be
    // unpacking on a blocking thread that cannot be stopped. The task, and the
    // guard it holds, must outlive that unpack, so the directory is removed
    // after the last write, not before.
    let mut tasks = Vec::with_capacity(sources.len());
    for (slot, source) in sources.iter().enumerate() {
        let current = live.iter().find(|s| s.slot == slot);
        let etag = current.and_then(|s| s.etag.clone());
        // What the other live archives leave of the limit.
        let budget = archives
            .max_bytes
            .saturating_sub(total.saturating_sub(current.map_or(0, |s| s.bytes)));
        let dest = generation_dir(&archives.work_root, slot);
        // Before the fetch, so a fetch that is cut off still leaves nothing behind.
        let guard = DirGuard(dest.clone());
        let source = source.clone();
        tasks.push(tokio::spawn(async move {
            let outcome = source.fetch(etag, dest, budget).await;
            let id = source.id();
            let loaded = load(slot, id.clone(), guard, outcome).await;
            Archive { slot, id, loaded }
        }));
    }
    let mut out = Vec::with_capacity(sources.len());
    for (slot, task) in tasks.into_iter().enumerate() {
        let joined = match deadline {
            None => task.await,
            Some(at) => match tokio::time::timeout_at(at, task).await {
                Ok(joined) => joined,
                Err(_) => {
                    out.push(Archive {
                        slot,
                        id: sources[slot].id(),
                        loaded: Loaded::Unfetched("timed out".into()),
                    });
                    continue;
                }
            },
        };
        match joined {
            Ok(archive) => out.push(archive),
            Err(e) => tracing::error!(error = %e, "skill fetch task failed"),
        }
    }
    out
}

fn generation_dir(work_root: &Path, slot: usize) -> PathBuf {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    work_root.join(format!("{slot}-{generation}"))
}

/// What became of one fetch.
enum Loaded {
    /// A new version, loaded.
    Set(Box<Skillset>),
    /// The fetch failed.
    Unfetched(String),
    /// The archive has no new version.
    Unchanged,
    /// A new version that is not valid.
    Invalid(anyhow::Error),
}

async fn load(
    slot: usize,
    id: String,
    guard: DirGuard,
    outcome: anyhow::Result<Fetched>,
) -> Loaded {
    match outcome {
        Err(e) => Loaded::Unfetched(format!("{e:#}")),
        Ok(Fetched::Unchanged) => Loaded::Unchanged,
        Ok(Fetched::Updated { etag, bytes }) => {
            let dir = guard.0.clone();
            let origin = Origin {
                slot,
                id,
                etag: Some(etag),
                bytes,
                guard: Some(guard),
            };
            match tokio::task::spawn_blocking(move || Skillset::load(origin, &dir)).await {
                Ok(Ok(set)) => Loaded::Set(Box::new(set)),
                Ok(Err(e)) => Loaded::Invalid(e),
                Err(e) => Loaded::Invalid(anyhow::Error::new(e).context("load task")),
            }
        }
    }
}

/// An update that was not applied.
pub(crate) struct Rejection {
    pub(crate) slot: usize,
    pub(crate) reason: String,
}

/// The skill sets to serve after a round.
pub(crate) struct Merged {
    pub(crate) sets: Vec<Arc<Skillset>>,
    pub(crate) rejected: Vec<Rejection>,
    pub(crate) changed: bool,
}

/// Combine the skill sets being served with newly loaded ones.
///
/// Updates of served archives apply together or not at all. Archives that were
/// not served before are then admitted one at a time in slot order, each only
/// if it fits with what is already served: what is served is never evicted.
pub(crate) fn merge(live: &[Arc<Skillset>], updates: Vec<Skillset>, limits: &Limits) -> Merged {
    let (updated, mut late): (Vec<_>, Vec<_>) = updates
        .into_iter()
        .partition(|set| live.iter().any(|l| l.slot == set.slot));
    let mut sets = live.to_vec();
    let mut rejected = Vec::new();
    let mut changed = false;

    if !updated.is_empty() {
        let slots: Vec<usize> = updated.iter().map(|s| s.slot).collect();
        let mut next: Vec<Arc<Skillset>> = live
            .iter()
            .filter(|l| !slots.contains(&l.slot))
            .cloned()
            .collect();
        next.extend(updated.into_iter().map(Arc::new));
        match validate::validate(&next, limits) {
            Ok(()) => {
                sets = next;
                changed = true;
            }
            Err(problems) => rejected.extend(slots.into_iter().map(|slot| Rejection {
                slot,
                reason: problems.to_string(),
            })),
        }
    }

    late.sort_by_key(|set| set.slot);
    for set in late {
        let slot = set.slot;
        let mut next = sets.clone();
        next.push(Arc::new(set));
        match validate::validate(&next, limits) {
            Ok(()) => {
                sets = next;
                changed = true;
            }
            Err(problems) => rejected.push(Rejection {
                slot,
                reason: problems.to_string(),
            }),
        }
    }
    sets.sort_by_key(|set| set.slot);
    Merged {
        sets,
        rejected,
        changed,
    }
}

fn log_set(set: &Skillset, message: &str) {
    tracing::info!(
        slot = set.slot,
        archive = %set.id,
        skillset = set.name.as_deref(),
        version = set.version.as_deref(),
        etag = set.etag.as_deref(),
        skills = set.members.len(),
        "{message}"
    );
}

fn log_loaded(snapshot: &Snapshot) {
    for set in &snapshot.sets {
        log_set(set, "skills loaded");
    }
}

fn log_loaded_changes(before: &Snapshot, after: &Snapshot) {
    for set in after
        .sets
        .iter()
        .filter(|s| !before.sets.iter().any(|b| Arc::ptr_eq(b, s)))
    {
        log_set(set, "skills reloaded");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::source::BoxFuture;

    /// What a [`FakeSource`] serves.
    #[derive(Clone)]
    struct Version {
        etag: &'static str,
        skillset: &'static str,
        skills: Vec<&'static str>,
        filter: Option<&'static str>,
    }

    struct FakeSource {
        id: String,
        version: Mutex<Version>,
        fail: AtomicBool,
        hang: AtomicBool,
        delay_ms: AtomicU64,
        etags_seen: Mutex<Vec<Option<String>>>,
    }

    impl FakeSource {
        fn new(
            id: &str,
            etag: &'static str,
            skillset: &'static str,
            skills: &[&'static str],
        ) -> Arc<Self> {
            Arc::new(Self {
                id: id.into(),
                version: Mutex::new(Version {
                    etag,
                    skillset,
                    skills: skills.to_vec(),
                    filter: None,
                }),
                fail: AtomicBool::new(false),
                hang: AtomicBool::new(false),
                delay_ms: AtomicU64::new(0),
                etags_seen: Mutex::new(Vec::new()),
            })
        }

        fn set_delay(&self, delay: Duration) {
            let ms = u64::try_from(delay.as_millis()).unwrap();
            self.delay_ms.store(ms, Ordering::SeqCst);
        }

        fn publish(&self, etag: &'static str, skills: &[&'static str]) {
            let mut v = self.version.lock().unwrap();
            v.etag = etag;
            v.skills = skills.to_vec();
        }

        fn publish_filtered(
            &self,
            etag: &'static str,
            skills: &[&'static str],
            filter: &'static str,
        ) {
            self.publish(etag, skills);
            self.version.lock().unwrap().filter = Some(filter);
        }

        fn set_failing(&self, fail: bool) {
            self.fail.store(fail, Ordering::SeqCst);
        }

        fn fetches(&self) -> usize {
            self.etags_seen.lock().unwrap().len()
        }
    }

    impl SkillSource for FakeSource {
        fn id(&self) -> String {
            self.id.clone()
        }

        fn fetch(
            &self,
            etag: Option<String>,
            dest: PathBuf,
            _max_bytes: u64,
        ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
            Box::pin(async move {
                self.etags_seen.lock().unwrap().push(etag.clone());
                tokio::time::sleep(Duration::from_millis(self.delay_ms.load(Ordering::SeqCst)))
                    .await;
                anyhow::ensure!(!self.fail.load(Ordering::SeqCst), "boom");
                if self.hang.load(Ordering::SeqCst) {
                    // A fetch that is cut off half way through unpacking.
                    fs::create_dir_all(&dest).unwrap();
                    fs::write(dest.join("partial"), b"x").unwrap();
                    // Like S3Source: the unpack runs on a blocking thread
                    // that a timeout cannot stop.
                    let late = dest.clone();
                    tokio::task::spawn_blocking(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        fs::create_dir_all(&late).unwrap();
                        fs::write(late.join("late"), b"x").unwrap();
                    })
                    .await
                    .unwrap();
                }
                let v = self.version.lock().unwrap().clone();
                if etag.as_deref() == Some(v.etag) {
                    return Ok(Fetched::Unchanged);
                }
                for skill in &v.skills {
                    fs::create_dir_all(dest.join(skill)).unwrap();
                    fs::write(
                        dest.join(skill).join("SKILL.md"),
                        format!("---\nname: {skill}\ndescription: test\n---\n"),
                    )
                    .unwrap();
                }
                fs::create_dir_all(&dest).unwrap();
                if !v.skillset.is_empty() {
                    let filter = v.filter.map_or(String::new(), |f| format!("skills: {f}\n"));
                    fs::write(
                        dest.join("skillset.yaml"),
                        format!(
                            "manifestVersion: 1\nname: {}\nversion: {}\n{filter}",
                            v.skillset, v.etag
                        ),
                    )
                    .unwrap();
                }
                Ok(Fetched::Updated {
                    etag: v.etag.into(),
                    bytes: 10,
                })
            })
        }
    }

    const DUE: Duration = Duration::from_millis(1);

    struct Fixture {
        tmp: tempfile::TempDir,
        catalog: Arc<Catalog>,
        refresher: Arc<Refresher>,
    }

    impl Fixture {
        fn work_root(&self) -> PathBuf {
            self.tmp.path().join("skills")
        }

        fn dirs(&self) -> usize {
            fs::read_dir(self.work_root()).unwrap().count()
        }

        async fn refresh(&self) {
            tokio::time::sleep(DUE * 3).await;
            self.refresher.maybe_refresh().await;
        }

        fn served(&self) -> Vec<String> {
            let mut names: Vec<String> = self
                .catalog
                .snapshot()
                .members()
                .map(|(_, s)| s.frontmatter.name.to_string())
                .collect();
            names.sort();
            names
        }

        fn pending(&self) -> Vec<usize> {
            self.catalog
                .snapshot()
                .pending
                .iter()
                .map(|p| p.slot)
                .collect()
        }
    }

    fn dynamic(source: &Arc<FakeSource>) -> Arc<dyn SkillSource> {
        source.clone()
    }

    async fn try_start(
        sources: &[Arc<FakeSource>],
        multi: bool,
        max_bytes: u64,
    ) -> (
        tempfile::TempDir,
        anyhow::Result<(Arc<Catalog>, Arc<Refresher>)>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let sources: Vec<Arc<dyn SkillSource>> = sources.iter().map(dynamic).collect();
        let started = Refresher::start(
            sources,
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes,
                multi,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_secs(2),
                task_timeout: Duration::from_secs(5),
                start_timeout: Duration::from_secs(5),
            },
        )
        .await;
        (tmp, started)
    }

    async fn start(sources: &[Arc<FakeSource>], multi: bool) -> Fixture {
        let (tmp, started) = try_start(sources, multi, u64::MAX).await;
        let (catalog, refresher) = started.unwrap();
        Fixture {
            tmp,
            catalog,
            refresher,
        }
    }

    async fn start_error(sources: &[Arc<FakeSource>], multi: bool) -> String {
        let (_tmp, started) = try_start(sources, multi, u64::MAX).await;
        format!("{:#}", started.err().unwrap())
    }

    #[tokio::test]
    async fn fast_refresh_is_seen_by_the_same_request() {
        let source = FakeSource::new("s", "v1", "", &["old"]);
        let f = start(std::slice::from_ref(&source), false).await;
        assert_eq!(f.served(), ["old"]);
        source.publish("v2", &["new"]);
        f.refresh().await;
        assert_eq!(f.served(), ["new"]);
    }

    #[tokio::test]
    async fn slow_refresh_serves_old_then_next_request_joins_it() {
        let source = FakeSource::new("s", "v1", "", &["old"]);
        let tmp = tempfile::tempdir().unwrap();
        let (catalog, refresher) = Refresher::start(
            vec![source.clone()],
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes: u64::MAX,
                multi: false,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_millis(200),
                task_timeout: Duration::from_secs(5),
                start_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap();
        source.publish("v2", &["new"]);
        source.set_delay(Duration::from_millis(300));
        tokio::time::sleep(DUE * 3).await;
        let names = |c: &Catalog| -> Vec<String> {
            c.snapshot()
                .members()
                .map(|(_, s)| s.frontmatter.name.to_string())
                .collect()
        };

        refresher.maybe_refresh().await; // waits 200ms, the task needs 300ms
        assert_eq!(names(&catalog), ["old"]);

        refresher.maybe_refresh().await; // joins the in-flight task
        assert_eq!(names(&catalog), ["new"]);
        assert_eq!(source.fetches(), 2, "one cold start, one refresh");
    }

    #[tokio::test]
    async fn a_refresh_that_times_out_leaves_no_directory_behind_after_the_fetch_ends() {
        let source = FakeSource::new("s", "v1", "", &["old"]);
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("skills");
        let (_catalog, refresher) = Refresher::start(
            vec![source.clone()],
            ArchiveConfig {
                work_root: work.clone(),
                max_bytes: u64::MAX,
                multi: false,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_millis(300),
                task_timeout: Duration::from_millis(100),
                start_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap();
        source.hang.store(true, Ordering::SeqCst);
        source.publish("v2", &["new"]);
        tokio::time::sleep(DUE * 3).await;
        refresher.maybe_refresh().await;
        // The round has timed out; the fetch is still writing. Once it is done,
        // only the served directory may remain.
        let deadline = Instant::now() + Duration::from_secs(3);
        while fs::read_dir(&work).unwrap().count() != 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            fs::read_dir(&work).unwrap().count(),
            1,
            "partial directory left"
        );
    }

    #[tokio::test]
    async fn a_stalled_archive_does_not_hold_back_the_others() {
        let stalled = FakeSource::new("a", "v1", "one", &["x"]);
        let healthy = FakeSource::new("b", "v1", "two", &["y"]);
        let tmp = tempfile::tempdir().unwrap();
        let (catalog, refresher) = Refresher::start(
            vec![stalled.clone(), healthy.clone()],
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes: u64::MAX,
                multi: true,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_secs(2),
                task_timeout: Duration::from_millis(300),
                start_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap();
        stalled.set_delay(Duration::from_secs(60));
        healthy.publish("v2", &["y2"]);
        tokio::time::sleep(DUE * 3).await;
        refresher.maybe_refresh().await;
        let snapshot = catalog.snapshot();
        let names: Vec<&str> = snapshot
            .members()
            .map(|(_, s)| s.frontmatter.name.as_str())
            .collect();
        assert_eq!(names, ["x", "y2"]);
    }

    #[tokio::test]
    async fn failing_refresh_keeps_old_skills_and_retries() {
        let source = FakeSource::new("s", "v1", "", &["old"]);
        let f = start(std::slice::from_ref(&source), false).await;
        source.publish("v2", &["new"]);
        source.set_failing(true);
        f.refresh().await;
        assert_eq!(f.served(), ["old"]);
        source.set_failing(false);
        f.refresh().await;
        assert_eq!(f.served(), ["new"]);
    }

    #[tokio::test]
    async fn no_refresh_within_interval() {
        let source = FakeSource::new("s", "v1", "", &["a"]);
        let tmp = tempfile::tempdir().unwrap();
        let (_, refresher) = Refresher::start(
            vec![source.clone()],
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes: u64::MAX,
                multi: false,
            },
            RefreshConfig {
                interval: Duration::from_secs(3600),
                wait: Duration::from_millis(200),
                task_timeout: Duration::from_secs(5),
                start_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap();
        refresher.maybe_refresh().await;
        assert_eq!(source.fetches(), 1, "only the cold start fetched");
    }

    #[tokio::test]
    async fn cold_start_serves_the_archives_that_load_and_keeps_the_rest_pending() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["y"]);
        b.set_failing(true);
        let f = start(&[a, b.clone()], true).await;
        assert_eq!(f.served(), ["x"]);
        assert_eq!(f.pending(), [1]);

        b.set_failing(false);
        f.refresh().await;
        assert_eq!(f.served(), ["x", "y"]);
        assert!(f.pending().is_empty());
    }

    #[tokio::test]
    async fn cold_start_leaves_a_stalled_archive_pending_and_a_refresh_adds_it() {
        let healthy = FakeSource::new("a", "v1", "one", &["x"]);
        let stalled = FakeSource::new("b", "v1", "two", &["y"]);
        stalled.set_delay(Duration::from_secs(60));
        let tmp = tempfile::tempdir().unwrap();
        let (catalog, refresher) = Refresher::start(
            vec![healthy, stalled.clone()],
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes: u64::MAX,
                multi: true,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_secs(2),
                task_timeout: Duration::from_secs(5),
                start_timeout: Duration::from_millis(300),
            },
        )
        .await
        .unwrap();
        let f = Fixture {
            tmp,
            catalog,
            refresher,
        };
        assert_eq!(f.served(), ["x"]);
        assert_eq!(f.pending(), [1]);

        stalled.set_delay(Duration::ZERO);
        f.refresh().await;
        assert_eq!(f.served(), ["x", "y"]);
    }

    #[tokio::test]
    async fn cold_start_fails_when_no_archive_can_be_fetched() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        a.set_failing(true);
        let err = start_error(&[a], true).await;
        assert!(
            err.contains("no skill archive could be fetched") && err.contains("a: boom"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn cold_start_fails_on_an_invalid_archive_even_if_another_is_fine() {
        let good = FakeSource::new("good", "v1", "one", &["x"]);
        let empty = FakeSource::new("empty", "v1", "two", &[]);
        let err = start_error(&[good, empty], true).await;
        assert!(
            err.contains("loading empty") && err.contains("no skills"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn cold_start_fails_on_an_overlap_naming_both_archives() {
        let a = FakeSource::new("s3://b/a", "v1", "one", &["x"]);
        let b = FakeSource::new("s3://b/b", "v1", "two", &["x"]);
        let err = start_error(&[a, b], true).await;
        assert!(
            err.contains("skill \"x\" is in more than one skillset"),
            "{err}"
        );
        assert!(
            err.contains("s3://b/a") && err.contains("s3://b/b"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_late_archive_that_clashes_is_rejected_alone_and_admitted_later() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let late = FakeSource::new("late", "v1", "two", &["x", "z"]);
        let c = FakeSource::new("c", "v1", "three", &["w"]);
        late.set_failing(true);
        let f = start(&[a.clone(), late.clone(), c.clone()], true).await;
        assert_eq!(f.served(), ["w", "x"]);

        // The late archive appears, but clashes on `x`. A live update still applies.
        late.set_failing(false);
        c.publish("v2", &["w", "w2"]);
        f.refresh().await;
        assert_eq!(f.served(), ["w", "w2", "x"]);
        assert_eq!(f.pending(), [1]);
        assert_eq!(f.dirs(), 2, "the rejected archive left no directory");

        // The clash is fixed in the live archive. The late archive is admitted.
        a.publish("v2", &["other"]);
        f.refresh().await;
        assert_eq!(f.served(), ["other", "w", "w2", "x", "z"]);
        assert!(f.pending().is_empty());
    }

    #[tokio::test]
    async fn two_late_archives_that_clash_with_each_other_are_admitted_in_config_order() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["dup", "b"]);
        let c = FakeSource::new("c", "v1", "three", &["dup", "c"]);
        b.set_failing(true);
        c.set_failing(true);
        let f = start(&[a, b.clone(), c.clone()], true).await;
        b.set_failing(false);
        c.set_failing(false);
        f.refresh().await;
        assert_eq!(f.served(), ["b", "dup", "x"]);
        assert_eq!(f.pending(), [2]);
    }

    #[tokio::test]
    async fn an_update_that_overlaps_is_rejected_whole_and_its_etag_is_not_recorded() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["y"]);
        let f = start(&[a.clone(), b.clone()], true).await;
        a.publish("v2", &["x", "y"]);
        b.publish("v2", &["y", "q"]);
        f.refresh().await;
        // Neither update applies: both would serve `y`.
        assert_eq!(f.served(), ["x", "y"]);
        assert!(
            f.catalog
                .snapshot()
                .sets
                .iter()
                .all(|s| s.etag.as_deref() == Some("v1"))
        );
        assert_eq!(f.dirs(), 2);

        // The next round fetches again from the old ETag and the same clash holds.
        f.refresh().await;
        assert_eq!(
            a.etags_seen.lock().unwrap().last().unwrap().as_deref(),
            Some("v1")
        );
        a.publish("v3", &["x"]);
        f.refresh().await;
        assert_eq!(f.served(), ["q", "x", "y"]);
    }

    #[tokio::test]
    async fn a_skill_can_move_between_archives_in_either_publish_order() {
        for drop_first in [true, false] {
            let a = FakeSource::new("a", "v1", "one", &["x", "m"]);
            let b = FakeSource::new("b", "v1", "two", &["y"]);
            let f = start(&[a.clone(), b.clone()], true).await;
            if drop_first {
                a.publish("v2", &["x"]);
                f.refresh().await;
                b.publish("v2", &["y", "m"]);
                f.refresh().await;
            } else {
                b.publish("v2", &["y", "m"]);
                f.refresh().await;
                assert_eq!(f.served(), ["m", "x", "y"], "the clash must not apply");
                a.publish("v2", &["x"]);
                f.refresh().await;
            }
            assert_eq!(f.served(), ["m", "x", "y"], "drop_first={drop_first}");
            let snap = f.catalog.snapshot();
            let owner = snap.owner("skill://m/SKILL.md").unwrap();
            assert_eq!(
                snap.sets[owner].name.as_deref(),
                Some("two"),
                "drop_first={drop_first}"
            );
        }
    }

    #[tokio::test]
    async fn an_invalid_update_keeps_the_old_version() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let f = start(std::slice::from_ref(&a), true).await;
        a.publish_filtered("v2", &["x"], "[zzz]");
        f.refresh().await;
        assert_eq!(f.served(), ["x"]);
        assert_eq!(f.dirs(), 1);
    }

    #[tokio::test]
    async fn a_request_keeps_its_snapshot_and_the_old_directory_until_it_is_done() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let f = start(std::slice::from_ref(&a), true).await;
        let held = f.catalog.snapshot();
        let old_dir = held.sets[0].dir.clone();
        a.publish("v2", &["y"]);
        f.refresh().await;
        assert_eq!(f.served(), ["y"]);
        assert_eq!(held.members().count(), 1);
        assert!(
            old_dir.join("x/SKILL.md").is_file(),
            "readers lost their files"
        );
        drop(held);
        assert!(!old_dir.exists(), "old directory not removed");
        assert_eq!(f.dirs(), 1);
    }

    #[tokio::test]
    async fn the_size_limit_applies_to_all_archives_together() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["y"]);
        // Each fake archive is 10 bytes.
        let (_tmp, started) = try_start(&[a, b], true, 15).await;
        let err = format!("{:#}", started.err().unwrap());
        assert!(err.contains("together, over the limit"), "{err}");
    }

    #[tokio::test]
    async fn a_rename_of_the_skillset_is_applied_when_it_stays_unique() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["y"]);
        let f = start(&[a.clone(), b.clone()], true).await;
        a.version.lock().unwrap().skillset = "uno";
        a.publish("v2", &["x"]);
        f.refresh().await;
        assert_eq!(f.catalog.snapshot().set_named("uno"), Some(0));
        a.version.lock().unwrap().skillset = "two";
        a.publish("v3", &["x"]);
        f.refresh().await;
        assert_eq!(
            f.catalog.snapshot().set_named("uno"),
            Some(0),
            "duplicate name was applied"
        );
    }
}

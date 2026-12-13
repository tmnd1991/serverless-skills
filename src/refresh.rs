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
//!
//! With a [`Discovery`], each round first asks it which archives exist. A new
//! one is admitted like any late archive; one that is gone leaves the catalog.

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
    source::{Discovery, Fetched, SkillSource},
    validate::{self, Limits},
};

/// Most archives one server may serve: bounds the fan-out of a round.
pub const MAX_ARCHIVES: usize = 16;

/// Timing knobs for [`Refresher`].
#[derive(Debug, Clone)]
pub struct RefreshConfig {
    /// Minimum time between two refresh starts. Zero checks on every request.
    pub interval: Duration,
    /// How long a request waits for an in-flight refresh before using the
    /// current skills.
    pub wait: Duration,
    /// How long one refresh waits for its archives (list + fetch + reload). One that
    /// is not done by then counts as failed and does not hold back the others.
    pub task_timeout: Duration,
    /// How long the cold start waits for its archives (list + fetch + load). One that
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
    /// Lists the archives again before each round. `None`: they are fixed.
    discovery: Option<Arc<dyn Discovery>>,
    slots: Mutex<Slots>,
    archives: ArchiveConfig,
    config: RefreshConfig,
    state: Mutex<RefreshState>,
}

struct RefreshState {
    last_start: Instant,
    inflight: Option<watch::Receiver<bool>>,
}

/// A source and the slot that names it while it exists.
#[derive(Clone)]
struct Slotted {
    slot: usize,
    source: Arc<dyn SkillSource>,
}

/// The current sources, sorted by slot, and the next unused slot. A slot is
/// never reused, so a removed archive and a new one are never confused.
struct Slots {
    list: Vec<Slotted>,
    next: usize,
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
    /// `start_timeout`, is left pending and retried by later refreshes. An
    /// archive that fetches but is not valid, or archives that cannot be served
    /// together, fail the start. So does a start where no archive could be
    /// fetched.
    pub async fn start(
        sources: Vec<Arc<dyn SkillSource>>,
        archives: ArchiveConfig,
        config: RefreshConfig,
    ) -> anyhow::Result<(Arc<Catalog>, Arc<Self>)> {
        let deadline = deadline_in(config.start_timeout);
        Self::begin(sources, None, archives, config, deadline).await
    }

    /// Like [`Refresher::start`], with the archives `discovery` lists now, and
    /// lists again before each refresh. A listing that fails, is empty or has
    /// more than [`MAX_ARCHIVES`] fails the start.
    pub async fn discover(
        discovery: Arc<dyn Discovery>,
        archives: ArchiveConfig,
        config: RefreshConfig,
    ) -> anyhow::Result<(Arc<Catalog>, Arc<Self>)> {
        let deadline = deadline_in(config.start_timeout);
        let id = discovery.id();
        let sources = list(discovery.as_ref(), deadline)
            .await
            .with_context(|| format!("listing {id}"))?;
        anyhow::ensure!(!sources.is_empty(), "no skill archive found under {id}");
        anyhow::ensure!(
            sources.len() <= MAX_ARCHIVES,
            "{id} holds more than {MAX_ARCHIVES} skill archives"
        );
        Self::begin(sources, Some(discovery), archives, config, deadline).await
    }

    async fn begin(
        sources: Vec<Arc<dyn SkillSource>>,
        discovery: Option<Arc<dyn Discovery>>,
        archives: ArchiveConfig,
        config: RefreshConfig,
        deadline: Instant,
    ) -> anyhow::Result<(Arc<Catalog>, Arc<Self>)> {
        anyhow::ensure!(!sources.is_empty(), "no skill archive configured");
        let slots: Vec<Slotted> = sources
            .into_iter()
            .enumerate()
            .map(|(slot, source)| Slotted { slot, source })
            .collect();
        let _ = fs::remove_dir_all(&archives.work_root);
        fs::create_dir_all(&archives.work_root)
            .with_context(|| format!("creating {}", archives.work_root.display()))?;

        let fetched = fetch_all(&slots, &archives, &[], deadline).await;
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
        for Slotted { slot, source } in &slots {
            let slot = *slot;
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
            discovery,
            slots: Mutex::new(Slots {
                next: slots.len(),
                list: slots,
            }),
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

    /// The sources for this round: listed again when there is a discovery. A
    /// listing that fails, is not done by `deadline`, is empty or is too long
    /// keeps the current sources.
    async fn relist(&self, deadline: Instant) -> Vec<Slotted> {
        let current = self.lock_slots().list.clone();
        let Some(discovery) = &self.discovery else {
            return current;
        };
        let found = match list(discovery.as_ref(), deadline).await {
            Ok(found) if found.is_empty() => {
                tracing::warn!(
                    discovery = %discovery.id(),
                    "no skill archive listed; keeping the current ones"
                );
                return current;
            }
            Ok(found) if found.len() > MAX_ARCHIVES => {
                tracing::warn!(
                    discovery = %discovery.id(),
                    "more than {MAX_ARCHIVES} skill archives listed; keeping the current ones"
                );
                return current;
            }
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(
                    discovery = %discovery.id(),
                    error = format!("{e:#}"),
                    "listing skill archives failed; keeping the current ones"
                );
                return current;
            }
        };
        let mut slots = self.lock_slots();
        let mut list: Vec<Slotted> = Vec::with_capacity(found.len());
        for source in found {
            let id = source.id();
            if list.iter().any(|s| s.source.id() == id) {
                continue;
            }
            match current.iter().find(|s| s.source.id() == id) {
                Some(kept) => list.push(kept.clone()),
                None => {
                    let slot = slots.next;
                    slots.next += 1;
                    tracing::info!(slot, archive = %id, "skill archive found");
                    list.push(Slotted { slot, source });
                }
            }
        }
        for gone in current
            .iter()
            .filter(|c| !list.iter().any(|s| s.slot == c.slot))
        {
            tracing::info!(slot = gone.slot, archive = %gone.source.id(), "skill archive removed");
        }
        list.sort_by_key(|s| s.slot);
        slots.list.clone_from(&list);
        list
    }

    fn lock_slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One refresh: list, fetch, load, check, swap.
    async fn round(&self) {
        let snapshot = self.catalog.snapshot();
        let deadline = deadline_in(self.config.task_timeout);
        let slots = self.relist(deadline).await;
        let id_of = |slot: usize| {
            slots
                .iter()
                .find(|s| s.slot == slot)
                .map_or_else(String::new, |s| s.source.id())
        };
        // What is served, less the archives that are gone.
        let live: Vec<Arc<Skillset>> = snapshot
            .sets
            .iter()
            .filter(|set| slots.iter().any(|s| s.slot == set.slot))
            .cloned()
            .collect();
        let removed = live.len() != snapshot.sets.len();
        let fetched = fetch_all(&slots, &self.archives, &live, deadline).await;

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
        let merged = merge(&live, updates, &self.archives.limits());
        for rejection in merged.rejected {
            errors.push(Pending {
                slot: rejection.slot,
                id: id_of(rejection.slot),
                error: rejection.reason,
            });
        }
        for e in &errors {
            tracing::warn!(slot = e.slot, archive = %e.id, error = %e.error, "skills refresh failed");
        }

        let now_live: Vec<usize> = merged.sets.iter().map(|s| s.slot).collect();
        let pending: Vec<Pending> = slots
            .iter()
            .map(|s| s.slot)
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
                    id: id_of(slot),
                    error: error.unwrap_or_else(|| "not fetched yet".into()),
                }
            })
            .collect();
        let pending_changed = !pending
            .iter()
            .map(|p| p.slot)
            .eq(snapshot.pending.iter().map(|p| p.slot));
        if merged.changed || removed || pending_changed {
            let next = Snapshot::new(merged.sets, pending);
            log_loaded_changes(&snapshot, &next);
            self.catalog.swap(next);
        } else {
            tracing::debug!("skills unchanged");
        }
    }
}

/// `after` from now, or a year from now if that overflows.
fn deadline_in(after: Duration) -> Instant {
    const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    let now = Instant::now();
    now.checked_add(after).unwrap_or_else(|| now + YEAR)
}

/// The archives `discovery` lists, or an error when it is not done by `deadline`.
async fn list(
    discovery: &dyn Discovery,
    deadline: Instant,
) -> anyhow::Result<Vec<Arc<dyn SkillSource>>> {
    tokio::time::timeout_at(deadline, discovery.list(MAX_ARCHIVES))
        .await
        .context("timed out")?
}

/// Fetch and load every source at once, each archive as soon as its own fetch
/// is done. `live` holds the skill sets being served, whose versions are sent
/// so an unchanged archive costs one `304`. An archive that is not done by
/// `deadline` is reported as unfetched.
async fn fetch_all(
    sources: &[Slotted],
    archives: &ArchiveConfig,
    live: &[Arc<Skillset>],
    deadline: Instant,
) -> Vec<Archive> {
    let total = live.iter().fold(0u64, |sum, s| sum.saturating_add(s.bytes));
    // Detached tasks, not a JoinSet: when a round times out, a fetch may be
    // unpacking on a blocking thread that cannot be stopped. The task, and the
    // guard it holds, must outlive that unpack, so the directory is removed
    // after the last write, not before.
    let mut tasks = Vec::with_capacity(sources.len());
    for Slotted { slot, source } in sources {
        let slot = *slot;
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
    for (Slotted { slot, source }, task) in sources.iter().zip(tasks) {
        match tokio::time::timeout_at(deadline, task).await {
            Ok(Ok(archive)) => out.push(archive),
            Ok(Err(e)) => tracing::error!(error = %e, "skill fetch task failed"),
            Err(_) => out.push(Archive {
                slot: *slot,
                id: source.id(),
                loaded: Loaded::Unfetched("timed out".into()),
            }),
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

    /// Lists whatever sources the test puts in it.
    struct FakeDiscovery {
        sources: Mutex<Vec<Arc<FakeSource>>>,
        fail: AtomicBool,
        hang: AtomicBool,
    }

    impl FakeDiscovery {
        fn new(sources: &[Arc<FakeSource>]) -> Arc<Self> {
            Arc::new(Self {
                sources: Mutex::new(sources.to_vec()),
                fail: AtomicBool::new(false),
                hang: AtomicBool::new(false),
            })
        }

        fn set(&self, sources: &[Arc<FakeSource>]) {
            *self.sources.lock().unwrap() = sources.to_vec();
        }
    }

    impl Discovery for FakeDiscovery {
        fn id(&self) -> String {
            "s3://b/skillsets/".into()
        }

        fn list(&self, _limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>> {
            Box::pin(async move {
                if self.hang.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                anyhow::ensure!(!self.fail.load(Ordering::SeqCst), "access denied");
                Ok(self.sources.lock().unwrap().iter().map(dynamic).collect())
            })
        }
    }

    async fn try_discover(
        discovery: &Arc<FakeDiscovery>,
    ) -> (
        tempfile::TempDir,
        anyhow::Result<(Arc<Catalog>, Arc<Refresher>)>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let started = Refresher::discover(
            discovery.clone(),
            ArchiveConfig {
                work_root: tmp.path().join("skills"),
                max_bytes: u64::MAX,
                multi: true,
            },
            RefreshConfig {
                interval: DUE,
                wait: Duration::from_secs(2),
                task_timeout: Duration::from_secs(1),
                start_timeout: Duration::from_secs(1),
            },
        )
        .await;
        (tmp, started)
    }

    async fn discover(discovery: &Arc<FakeDiscovery>) -> Fixture {
        let (tmp, started) = try_discover(discovery).await;
        let (catalog, refresher) = started.unwrap();
        Fixture {
            tmp,
            catalog,
            refresher,
        }
    }

    fn slots(f: &Fixture) -> Vec<(usize, String)> {
        f.catalog
            .snapshot()
            .sets
            .iter()
            .map(|s| (s.slot, s.id.clone()))
            .collect()
    }

    #[tokio::test]
    async fn a_stalled_listing_fails_the_cold_start() {
        let discovery = FakeDiscovery::new(&[FakeSource::new("a", "v1", "one", &["x"])]);
        discovery.hang.store(true, Ordering::SeqCst);
        let (_tmp, started) = try_discover(&discovery).await;
        let err = format!("{:#}", started.err().unwrap());
        assert!(
            err.contains("listing s3://b/skillsets/: timed out"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_stalled_listing_keeps_the_archives_and_does_not_block_later_refreshes() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let discovery = FakeDiscovery::new(std::slice::from_ref(&a));
        let f = discover(&discovery).await;
        discovery.hang.store(true, Ordering::SeqCst);
        f.refresh().await;
        assert_eq!(f.served(), ["x"]);

        discovery.hang.store(false, Ordering::SeqCst);
        a.publish("v2", &["x2"]);
        f.refresh().await;
        assert_eq!(f.served(), ["x2"]);
    }

    #[tokio::test]
    async fn a_listed_archive_is_added_and_an_unlisted_one_removed() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let b = FakeSource::new("b", "v1", "two", &["y"]);
        let d = FakeDiscovery::new(&[a.clone(), b.clone()]);
        let f = discover(&d).await;
        assert_eq!(f.served(), ["x", "y"]);

        let c = FakeSource::new("c", "v1", "three", &["z"]);
        d.set(&[a.clone(), b.clone(), c.clone()]);
        f.refresh().await;
        assert_eq!(f.served(), ["x", "y", "z"]);
        assert_eq!(slots(&f)[2], (2, "c".into()));

        d.set(&[a.clone(), c.clone()]);
        f.refresh().await;
        assert_eq!(f.served(), ["x", "z"]);
        assert_eq!(f.dirs(), 2, "the removed archive's directory is gone");
        assert_eq!(b.fetches(), 2, "not fetched once it was gone");

        // A key that comes back is a new archive with a new slot.
        d.set(&[a, b, c]);
        f.refresh().await;
        assert_eq!(
            slots(&f),
            [(0, "a".into()), (2, "c".into()), (3, "b".into())]
        );
    }

    #[tokio::test]
    async fn a_removed_archive_frees_its_skills_for_a_new_one_in_the_same_round() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let old = FakeSource::new("old", "v1", "two", &["moved"]);
        let d = FakeDiscovery::new(&[a.clone(), old]);
        let f = discover(&d).await;
        let new = FakeSource::new("new", "v1", "three", &["moved"]);
        d.set(&[a, new]);
        f.refresh().await;
        assert_eq!(f.served(), ["moved", "x"]);
        assert!(f.pending().is_empty());
    }

    #[tokio::test]
    async fn a_removed_archive_that_was_pending_is_no_longer_pending() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let broken = FakeSource::new("broken", "v1", "two", &["y"]);
        broken.set_failing(true);
        let d = FakeDiscovery::new(&[a.clone(), broken]);
        let f = discover(&d).await;
        assert_eq!(f.pending(), [1]);
        d.set(&[a]);
        f.refresh().await;
        assert!(f.pending().is_empty());
    }

    #[tokio::test]
    async fn a_failed_or_empty_listing_keeps_the_current_archives() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let d = FakeDiscovery::new(std::slice::from_ref(&a));
        let f = discover(&d).await;

        d.fail.store(true, Ordering::SeqCst);
        a.publish("v2", &["x2"]);
        f.refresh().await;
        assert_eq!(f.served(), ["x2"], "the known archives are still refreshed");

        d.fail.store(false, Ordering::SeqCst);
        d.set(&[]);
        f.refresh().await;
        assert_eq!(f.served(), ["x2"]);
    }

    #[tokio::test]
    async fn too_many_listed_archives_keep_the_current_ones() {
        let a = FakeSource::new("a", "v1", "one", &["x"]);
        let d = FakeDiscovery::new(std::slice::from_ref(&a));
        let f = discover(&d).await;
        let many: Vec<Arc<FakeSource>> = (0..=MAX_ARCHIVES)
            .map(|i| FakeSource::new(&format!("k{i}"), "v1", "s", &["q"]))
            .collect();
        d.set(&many);
        f.refresh().await;
        assert_eq!(slots(&f), [(0, "a".into())]);
    }

    #[tokio::test]
    async fn cold_start_fails_on_a_failed_empty_or_too_long_listing() {
        let d = FakeDiscovery::new(&[]);
        d.fail.store(true, Ordering::SeqCst);
        let (_tmp, started) = try_discover(&d).await;
        let err = format!("{:#}", started.err().unwrap());
        assert!(
            err.contains("listing s3://b/skillsets/: access denied"),
            "{err}"
        );

        d.fail.store(false, Ordering::SeqCst);
        let (_tmp, started) = try_discover(&d).await;
        let err = format!("{:#}", started.err().unwrap());
        assert!(
            err.contains("no skill archive found under s3://b/skillsets/"),
            "{err}"
        );

        let many: Vec<Arc<FakeSource>> = (0..=MAX_ARCHIVES)
            .map(|i| FakeSource::new(&format!("k{i}"), "v1", "s", &["q"]))
            .collect();
        d.set(&many);
        let (_tmp, started) = try_discover(&d).await;
        let err = format!("{:#}", started.err().unwrap());
        assert!(err.contains("more than 16 skill archives"), "{err}");
    }
}

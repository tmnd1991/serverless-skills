//! The skill sets being served and the swap that replaces them.
//!
//! A [`Skillset`] is one archive (or directory) loaded: its skills, its
//! manifest and the directory its files live in. A [`Snapshot`] is the whole
//! served state: every loaded skill set plus the archives that are not loaded
//! yet. The [`Catalog`] holds the current snapshot. A refresh builds a new
//! snapshot off to the side and swaps it in as a whole, so a request that took
//! a snapshot sees one consistent state from start to finish.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

use anyhow::Context;
use rmcp::{handler::server::skill_catalog::SkillCatalog, model::Skill};

use crate::{
    bundle,
    keys::NameKey,
    skillset::{Manifest, Members},
    validate::{self, Limits},
};

/// Removes a directory when the last reader of its skill set is gone.
#[derive(Debug)]
pub(crate) struct DirGuard(pub(crate) PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        // Best effort: `/tmp` is reclaimed with the container anyway.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Where a skill set came from.
pub(crate) struct Origin {
    /// Position of the archive in the configuration.
    pub(crate) slot: usize,
    /// How messages name the archive: its S3 URI or directory.
    pub(crate) id: String,
    /// Version of the archive, when its source has one.
    pub(crate) etag: Option<String>,
    /// Bytes of files the archive unpacked to.
    pub(crate) bytes: u64,
    /// Removes the unpacked directory when the skill set is dropped.
    pub(crate) guard: Option<DirGuard>,
}

/// A skill's root URI (`skill://dir`) and whether the skill set serves it.
pub(crate) struct Root {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) member: bool,
}

/// One archive, loaded.
pub(crate) struct Skillset {
    pub(crate) slot: usize,
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) etag: Option<String>,
    pub(crate) bytes: u64,
    /// Where the skill files are on disk, for the bundle download.
    pub(crate) dir: PathBuf,
    /// Every skill of the archive, members or not.
    pub(crate) catalog: SkillCatalog,
    /// Every skill's root, so a hidden skill nested in a member stays hidden.
    pub(crate) roots: Vec<Root>,
    /// The skills the manifest puts in the skill set, ordered by URI.
    pub(crate) members: Vec<Skill>,
    /// Names of the members whose bundle is too large to download.
    pub(crate) oversized: HashSet<String>,
    _guard: Option<DirGuard>,
}

impl Skillset {
    /// Load the skills and the manifest under `dir`. Fails on an invalid
    /// manifest, a skill name twice among the members, or no member at all.
    pub(crate) fn load(origin: Origin, dir: &Path) -> anyhow::Result<Self> {
        let manifest = Manifest::load(dir)?;
        let catalog = SkillCatalog::from_dir(dir)?;
        let mut roots = Vec::new();
        let mut members = Vec::new();
        for skill in catalog.skills() {
            let name = skill.frontmatter.name.to_string();
            let member = manifest.members.allows(&name);
            let root = skill.uri.strip_suffix("/SKILL.md").unwrap_or(&skill.uri);
            roots.push(Root {
                uri: root.to_owned(),
                name,
                member,
            });
            if member {
                members.push(skill);
            }
        }
        validate::check_members(&members)?;
        anyhow::ensure!(
            !members.is_empty(),
            "no skills{}",
            match manifest.members {
                Members::All => "",
                Members::Matching(_) => " after filtering by skillset.yaml",
            }
        );
        let mut set = Self {
            slot: origin.slot,
            id: origin.id,
            name: manifest.name,
            version: manifest.version,
            etag: origin.etag,
            bytes: origin.bytes,
            dir: dir.to_path_buf(),
            catalog,
            roots,
            members,
            oversized: HashSet::new(),
            _guard: origin.guard,
        };
        set.oversized = bundle::oversized(&set);
        Ok(set)
    }

    /// `skillset "name" (id)`, or just the id without a manifest.
    pub(crate) fn label(&self) -> String {
        match &self.name {
            Some(name) => format!("skillset {name:?} ({})", self.id),
            None => self.id.clone(),
        }
    }
}

/// An archive that is configured but not served.
pub(crate) struct Pending {
    pub(crate) slot: usize,
    pub(crate) id: String,
    /// Why the last attempt failed, for the logs.
    pub(crate) error: String,
}

/// Position of a member skill in a snapshot.
struct MemberRef {
    set: usize,
    index: usize,
}

/// Everything a request reads, fixed at one moment.
pub(crate) struct Snapshot {
    pub(crate) sets: Vec<Arc<Skillset>>,
    pub(crate) pending: Vec<Pending>,
    /// Member root path (the URI without `skill://`) to the index of its skill set.
    routes: HashMap<String, usize>,
    /// Every member skill, ordered by URI.
    order: Vec<MemberRef>,
}

impl Snapshot {
    /// A snapshot of `sets`, which must already be valid together.
    pub(crate) fn new(mut sets: Vec<Arc<Skillset>>, pending: Vec<Pending>) -> Self {
        sets.sort_by_key(|set| set.slot);
        let mut routes = HashMap::new();
        let mut order = Vec::new();
        for (set_index, set) in sets.iter().enumerate() {
            for root in set.roots.iter().filter(|r| r.member) {
                let path = root.uri.strip_prefix("skill://").unwrap_or(&root.uri);
                routes.insert(path.to_owned(), set_index);
            }
            order.extend((0..set.members.len()).map(|index| MemberRef {
                set: set_index,
                index,
            }));
        }
        order.sort_by(|a, b| {
            sets[a.set].members[a.index]
                .uri
                .cmp(&sets[b.set].members[b.index].uri)
        });
        Self {
            sets,
            pending,
            routes,
            order,
        }
    }

    /// Index of the skill set that serves `uri`: the one whose member skill
    /// root is the longest prefix of it.
    pub(crate) fn owner(&self, uri: &str) -> Option<usize> {
        let mut path = uri.strip_prefix("skill://")?;
        loop {
            if let Some(&set) = self.routes.get(path) {
                return Some(set);
            }
            path = path.rsplit_once('/')?.0;
        }
    }

    /// Index of the skill set called `name`, compared by [`NameKey`].
    pub(crate) fn set_named(&self, name: &str) -> Option<usize> {
        let key = NameKey::new(name);
        self.sets
            .iter()
            .position(|set| set.name.as_deref().map(NameKey::new).as_ref() == Some(&key))
    }

    /// Every member skill with the index of its skill set, ordered by URI.
    pub(crate) fn members(&self) -> impl Iterator<Item = (usize, &Skill)> {
        self.order
            .iter()
            .map(|m| (m.set, &self.sets[m.set].members[m.index]))
    }

    /// Number of skills served.
    pub(crate) fn skill_count(&self) -> usize {
        self.order.len()
    }
}

/// The skills being served, kept current by a [`crate::Refresher`].
pub struct Catalog {
    current: RwLock<Arc<Snapshot>>,
}

impl Catalog {
    pub(crate) fn new(snapshot: Snapshot) -> Self {
        Self {
            current: RwLock::new(Arc::new(snapshot)),
        }
    }

    /// The state to serve one request from.
    pub(crate) fn snapshot(&self) -> Arc<Snapshot> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Serve `snapshot` from now on. Requests in flight keep the old one.
    pub(crate) fn swap(&self, snapshot: Snapshot) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(snapshot);
    }

    /// Number of skills served, across all skill sets.
    pub fn skill_count(&self) -> usize {
        self.snapshot().skill_count()
    }

    /// Number of archives that are configured but not served.
    pub fn pending_count(&self) -> usize {
        self.snapshot().pending.len()
    }

    /// Load the skills under one directory, as a single skill set.
    pub(crate) fn from_dirs(dirs: &[PathBuf], limits: &Limits) -> anyhow::Result<Self> {
        let mut sets = Vec::with_capacity(dirs.len());
        for (slot, dir) in dirs.iter().enumerate() {
            let id = dir.display().to_string();
            let origin = Origin {
                slot,
                id: id.clone(),
                etag: None,
                bytes: 0,
                guard: None,
            };
            let set = Skillset::load(origin, dir).with_context(|| format!("loading {id}"))?;
            sets.push(Arc::new(set));
        }
        validate::validate(&sets, limits)?;
        Ok(Self::new(Snapshot::new(sets, Vec::new())))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn write_skill(root: &Path, name: &str) {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(
            root.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test\n---\n"),
        )
        .unwrap();
    }

    pub(crate) fn write_manifest(root: &Path, name: &str, skills: Option<&str>) {
        let skills = skills.map_or(String::new(), |s| format!("skills: {s}\n"));
        fs::write(
            root.join("skillset.yaml"),
            format!("manifestVersion: 1\nname: {name}\nversion: v\n{skills}"),
        )
        .unwrap();
    }

    pub(crate) fn limits(multi: bool) -> Limits {
        Limits {
            multi,
            max_bytes: u64::MAX,
        }
    }

    fn names(catalog: &Catalog) -> Vec<String> {
        catalog
            .snapshot()
            .members()
            .map(|(_, s)| s.frontmatter.name.to_string())
            .collect()
    }

    #[test]
    fn without_manifest_every_skill_is_a_member() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(tmp.path(), "b");
        let catalog = Catalog::from_dirs(&[tmp.path().into()], &limits(false)).unwrap();
        assert_eq!(names(&catalog), ["a", "b"]);
        assert_eq!(catalog.skill_count(), 2);
    }

    #[test]
    fn manifest_narrows_members_but_roots_keep_hidden_skills() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(tmp.path(), "b");
        write_manifest(tmp.path(), "s", Some("[a]"));
        let catalog = Catalog::from_dirs(&[tmp.path().into()], &limits(false)).unwrap();
        assert_eq!(names(&catalog), ["a"]);
        let snap = catalog.snapshot();
        assert_eq!(snap.sets[0].roots.len(), 2);
        assert_eq!(snap.owner("skill://a/SKILL.md"), Some(0));
        assert_eq!(snap.owner("skill://b/SKILL.md"), None);
    }

    #[test]
    fn load_fails_on_an_invalid_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_manifest(tmp.path(), "s", Some("[]"));
        let err = Catalog::from_dirs(&[tmp.path().into()], &limits(false))
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("`skills` is empty"), "{err:#}");
    }

    #[test]
    fn a_skillset_without_skills_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let err = Catalog::from_dirs(&[tmp.path().into()], &limits(false))
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("no skills"), "{err:#}");

        write_skill(tmp.path(), "a");
        write_manifest(tmp.path(), "s", Some("[zzz]"));
        let err = Catalog::from_dirs(&[tmp.path().into()], &limits(false))
            .err()
            .unwrap();
        assert!(
            format!("{err:#}").contains("no skills after filtering by skillset.yaml"),
            "{err:#}"
        );
    }

    #[test]
    fn two_skillsets_serve_the_union_ordered_by_uri() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_skill(a.path(), "git");
        write_skill(a.path(), "zeta");
        write_manifest(a.path(), "one", None);
        write_skill(b.path(), "aws");
        write_manifest(b.path(), "two", None);
        let dirs = [a.path().into(), b.path().into()];
        let catalog = Catalog::from_dirs(&dirs, &limits(true)).unwrap();
        assert_eq!(names(&catalog), ["aws", "git", "zeta"]);
        let snap = catalog.snapshot();
        assert_eq!(snap.owner("skill://aws/SKILL.md"), Some(1));
        assert_eq!(snap.owner("skill://git/x/y"), Some(0));
        assert_eq!(snap.set_named("TWO"), Some(1));
    }

    #[test]
    fn a_hidden_skill_may_share_its_name_with_a_member_of_another_skillset() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_skill(a.path(), "x");
        write_skill(a.path(), "y");
        write_manifest(a.path(), "one", Some("['!x']"));
        write_skill(b.path(), "x");
        write_manifest(b.path(), "two", None);
        let dirs = [a.path().into(), b.path().into()];
        let catalog = Catalog::from_dirs(&dirs, &limits(true)).unwrap();
        assert_eq!(catalog.snapshot().owner("skill://x/SKILL.md"), Some(1));
    }
}

//! The skills under one root and the skill set that narrows them, loaded and
//! reloaded together.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

use rmcp::handler::server::skill_catalog::SkillCatalog;

use crate::skillset::Members;

/// Every skill under a root, and which of them `skillset.yaml` puts in the
/// skill set. Skills outside the skill set are served as if they did not exist.
pub struct Catalog {
    skills: Arc<SkillCatalog>,
    root: PathBuf,
    members: RwLock<Arc<Members>>,
}

impl Catalog {
    /// Load the skills and the skill set under `root`.
    pub(crate) fn load(root: &Path) -> anyhow::Result<Self> {
        let members = Members::load(root)?;
        let skills = Arc::new(SkillCatalog::from_dir(root)?);
        Ok(Self {
            skills,
            root: root.to_path_buf(),
            members: RwLock::new(Arc::new(members)),
        })
    }

    /// Read the root again. An invalid manifest fails before the skills
    /// change, so the old skills and skill set keep serving.
    pub(crate) fn reload(&self) -> anyhow::Result<()> {
        let members = Members::load(&self.root)?;
        self.skills.reload()?;
        // Until this swap, a request may see the new skills with the old
        // skill set. The skill set only narrows what clients see.
        *self.members.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(members);
        Ok(())
    }

    /// Every skill under the root, in the skill set or not.
    pub(crate) fn unfiltered(&self) -> &Arc<SkillCatalog> {
        &self.skills
    }

    /// Which skills are in the skill set.
    pub(crate) fn members(&self) -> Arc<Members> {
        self.members
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Number of skills in the skill set.
    pub fn skill_count(&self) -> usize {
        let members = self.members();
        self.skills
            .skills()
            .iter()
            .filter(|s| members.allows(&s.frontmatter.name))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write_skill(root: &Path, name: &str) {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(
            root.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test\n---\n"),
        )
        .unwrap();
    }

    fn write_manifest(root: &Path, skills: &str) {
        fs::write(
            root.join("skillset.yaml"),
            format!("manifestVersion: 1\nname: s\nversion: v\nskills: {skills}\n"),
        )
        .unwrap();
    }

    fn members_of(catalog: &Catalog) -> Vec<String> {
        let members = catalog.members();
        let mut names: Vec<String> = catalog
            .unfiltered()
            .skills()
            .into_iter()
            .map(|s| s.frontmatter.name.to_string())
            .filter(|n| members.allows(n))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn without_manifest_every_skill_is_a_member() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(tmp.path(), "b");
        let catalog = Catalog::load(tmp.path()).unwrap();
        assert_eq!(members_of(&catalog), ["a", "b"]);
        assert_eq!(catalog.skill_count(), 2);
    }

    #[test]
    fn load_fails_on_an_invalid_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_manifest(tmp.path(), "[]");
        assert!(Catalog::load(tmp.path()).is_err());
    }

    #[test]
    fn reload_swaps_skills_and_skill_set_together() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(tmp.path(), "b");
        write_manifest(tmp.path(), "[a]");
        let catalog = Catalog::load(tmp.path()).unwrap();
        assert_eq!(members_of(&catalog), ["a"]);

        write_skill(tmp.path(), "c");
        write_manifest(tmp.path(), "['!a']");
        catalog.reload().unwrap();
        assert_eq!(members_of(&catalog), ["b", "c"]);
    }

    #[test]
    fn invalid_manifest_on_reload_keeps_old_skills_and_skill_set() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(tmp.path(), "b");
        write_manifest(tmp.path(), "[a]");
        let catalog = Catalog::load(tmp.path()).unwrap();

        write_skill(tmp.path(), "c");
        fs::write(tmp.path().join("skillset.yaml"), "manifestVersion: 2\n").unwrap();
        assert!(catalog.reload().is_err());
        assert_eq!(members_of(&catalog), ["a"]);
        assert_eq!(catalog.unfiltered().skills().len(), 2);
    }
}

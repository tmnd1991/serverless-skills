//! The optional `skillset.yaml` at the skills root. It names the skill set,
//! gives its version, and may narrow which skills of the root belong to it.
//!
//! Name and version are validated but not used yet.

use std::{io, path::Path};

use anyhow::Context;
use serde::Deserialize;

use crate::filter::SkillFilter;

/// File name of the manifest, at the skills root.
const MANIFEST: &str = "skillset.yaml";
/// The only `manifestVersion` this server reads.
const MANIFEST_VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ManifestDto {
    manifest_version: u32,
    name: String,
    version: String,
    skills: Option<Vec<String>>,
}

/// Which skills of the root belong to the skill set.
#[derive(Debug)]
pub(crate) enum Members {
    /// No manifest, or a manifest without `skills`: every skill.
    All,
    /// The skills whose names the manifest's `skills` patterns allow.
    Matching(SkillFilter),
}

impl Members {
    /// Read `skillset.yaml` under `root`. A missing file means every skill.
    pub(crate) fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join(MANIFEST);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::All),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("invalid {}", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let dto: ManifestDto = yaml_serde::from_str(text)?;
        anyhow::ensure!(
            dto.manifest_version == MANIFEST_VERSION,
            "unsupported manifestVersion {}, this server reads {MANIFEST_VERSION}",
            dto.manifest_version
        );
        anyhow::ensure!(!dto.name.trim().is_empty(), "`name` is empty");
        anyhow::ensure!(!dto.version.trim().is_empty(), "`version` is empty");
        match dto.skills {
            None => Ok(Self::All),
            Some(patterns) => {
                // An empty list would mean every skill, like no list: refuse it
                // so that `skills: []` is not read as "no skills".
                anyhow::ensure!(
                    !patterns.is_empty(),
                    "`skills` is empty; omit it to include every skill"
                );
                let filter = SkillFilter::from_patterns(patterns.iter().map(String::as_str))
                    .context("invalid pattern in `skills`")?;
                Ok(Self::Matching(filter))
            }
        }
    }

    /// Whether the skill called `name` is in the skill set.
    pub(crate) fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Matching(filter) => filter.allows(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> anyhow::Result<Members> {
        Members::parse(text)
    }

    fn error(text: &str) -> String {
        format!("{:#}", parse(text).unwrap_err())
    }

    #[test]
    fn skills_patterns_select_members() {
        let m = parse(
            "manifestVersion: 1\nname: backend\nversion: 1.4.0\nskills:\n  - git-*\n  - aws-*\n  - '!aws-legacy'\n",
        )
        .unwrap();
        assert!(m.allows("git-commit"));
        assert!(m.allows("aws-lambda"));
        assert!(!m.allows("aws-legacy"));
        assert!(!m.allows("hello"));
    }

    #[test]
    fn a_pattern_may_contain_a_comma() {
        let m =
            parse("manifestVersion: 1\nname: s\nversion: v\nskills: ['{git,aws}-*']\n").unwrap();
        assert!(m.allows("git-commit"));
        assert!(m.allows("aws-lambda"));
        assert!(!m.allows("hello"));
    }

    #[test]
    fn omitted_skills_means_every_skill() {
        let m = parse("manifestVersion: 1\nname: s\nversion: 2026-12-12\n").unwrap();
        assert!(matches!(m, Members::All));
    }

    #[test]
    fn missing_manifest_means_every_skill() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(Members::load(tmp.path()).unwrap(), Members::All));
    }

    #[test]
    fn load_names_the_file_on_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(MANIFEST), "manifestVersion: 2\n").unwrap();
        let err = format!("{:#}", Members::load(tmp.path()).unwrap_err());
        assert!(err.contains("skillset.yaml"), "{err}");
    }

    #[test]
    fn unknown_manifest_version_is_refused() {
        let err = error("manifestVersion: 2\nname: s\nversion: v\n");
        assert!(err.contains("unsupported manifestVersion 2"), "{err}");
    }

    #[test]
    fn missing_required_fields_are_refused() {
        assert!(error("name: s\nversion: v\n").contains("manifestVersion"));
        assert!(error("manifestVersion: 1\nversion: v\n").contains("name"));
        assert!(error("manifestVersion: 1\nname: s\n").contains("version"));
    }

    #[test]
    fn blank_name_or_version_is_refused() {
        assert!(error("manifestVersion: 1\nname: ' '\nversion: v\n").contains("`name` is empty"));
        assert!(error("manifestVersion: 1\nname: s\nversion: ''\n").contains("`version` is empty"));
    }

    #[test]
    fn unquoted_numeric_version_keeps_its_text() {
        // Versions compare as text, so `1.10` must not become the number 1.1.
        let dto: ManifestDto =
            yaml_serde::from_str("manifestVersion: 1\nname: s\nversion: 1.10\n").unwrap();
        assert_eq!(dto.version, "1.10");
    }

    #[test]
    fn unknown_field_is_refused() {
        assert!(error("manifestVersion: 1\nname: s\nversion: v\nextra: x\n").contains("extra"));
    }

    #[test]
    fn empty_skills_list_is_refused() {
        let err = error("manifestVersion: 1\nname: s\nversion: v\nskills: []\n");
        assert!(err.contains("`skills` is empty"), "{err}");
    }

    #[test]
    fn invalid_pattern_is_refused() {
        let err = error("manifestVersion: 1\nname: s\nversion: v\nskills: ['[']\n");
        assert!(err.contains("invalid pattern in `skills`"), "{err}");
    }
}

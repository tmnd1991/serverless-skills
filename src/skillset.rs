//! The optional `skillset.yaml` at the skills root. It names the skill set,
//! gives its version, and may narrow which skills of the root belong to it.
//!
//! The format is defined by `schemas/skillset.v1.schema.json`; `build.rs`
//! generates [`manifest`] from it. The name identifies the skill set when
//! several archives are served; the version is reported by `/version`.

use std::{io, path::Path};

use anyhow::Context;

use crate::filter::SkillFilter;

/// Types generated from `schemas/skillset.v1.schema.json`.
#[expect(
    clippy::disallowed_types,
    clippy::unwrap_used,
    reason = "typify checks `pattern` with a LazyLock regex built by unwrap() on a constant"
)]
mod manifest {
    include!(concat!(env!("OUT_DIR"), "/skillset_manifest.rs"));
}

/// File name of the manifest, at the skills root.
const MANIFEST: &str = "skillset.yaml";

/// Which skills of the root belong to the skill set.
#[derive(Debug)]
pub(crate) enum Members {
    /// No manifest, or a manifest without `skills`: every skill.
    All,
    /// The skills whose names the manifest's `skills` patterns allow.
    Matching(SkillFilter),
}

/// What `skillset.yaml` says, or the defaults when there is none.
#[derive(Debug)]
pub(crate) struct Manifest {
    /// The skill set's name. `None` without a manifest.
    pub(crate) name: Option<String>,
    /// The skill set's version. `None` without a manifest.
    pub(crate) version: Option<String>,
    /// Which skills of the root belong to the skill set.
    pub(crate) members: Members,
}

impl Manifest {
    /// Read `skillset.yaml` under `root`. A missing file means every skill.
    pub(crate) fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join(MANIFEST);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    name: None,
                    version: None,
                    members: Members::All,
                });
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("invalid {}", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        // The path names the field, since the generated checks do not.
        let manifest: manifest::SkillsetManifest =
            serde_path_to_error::deserialize(yaml_serde::Deserializer::from_str(text))?;
        let members = match manifest.skills {
            None => Members::All,
            Some(manifest::SkillPatterns(patterns)) => {
                // The schema's `minItems: 1`, which the generated type does not
                // check. An empty list would mean every skill, like no list.
                anyhow::ensure!(
                    !patterns.is_empty(),
                    "`skills` is empty; omit it to include every skill"
                );
                let filter = SkillFilter::from_patterns(patterns.iter().map(|p| p.as_str()))
                    .context("invalid pattern in `skills`")?;
                Members::Matching(filter)
            }
        };
        Ok(Self {
            name: Some(manifest.name.as_str().to_owned()),
            version: Some(manifest.version.as_str().to_owned()),
            members,
        })
    }
}

impl Members {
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
        Manifest::parse(text).map(|m| m.members)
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
        let manifest = Manifest::load(tmp.path()).unwrap();
        assert!(matches!(manifest.members, Members::All));
        assert_eq!(manifest.name, None);
    }

    #[test]
    fn load_names_the_file_on_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(MANIFEST), "manifestVersion: 2\n").unwrap();
        let err = format!("{:#}", Manifest::load(tmp.path()).unwrap_err());
        assert!(err.contains("skillset.yaml"), "{err}");
    }

    #[test]
    fn unknown_manifest_version_is_refused() {
        let err = error("manifestVersion: 2\nname: s\nversion: v\n");
        assert!(err.contains("manifestVersion: invalid value"), "{err}");
    }

    #[test]
    fn missing_required_fields_are_refused() {
        assert!(error("name: s\nversion: v\n").contains("manifestVersion"));
        assert!(error("manifestVersion: 1\nversion: v\n").contains("name"));
        assert!(error("manifestVersion: 1\nname: s\n").contains("version"));
    }

    #[test]
    fn blank_name_or_version_is_refused() {
        let err = error("manifestVersion: 1\nname: ' '\nversion: v\n");
        assert!(err.contains("name: doesn't match pattern"), "{err}");
        let err = error("manifestVersion: 1\nname: s\nversion: ''\n");
        assert!(err.contains("version: doesn't match pattern"), "{err}");
    }

    #[test]
    fn manifest_reports_name_and_version() {
        let m = Manifest::parse("manifestVersion: 1\nname: backend\nversion: 1.10\n").unwrap();
        assert_eq!(m.name.as_deref(), Some("backend"));
        assert_eq!(m.version.as_deref(), Some("1.10"));
    }

    #[test]
    fn unquoted_numeric_version_keeps_its_text() {
        // Versions compare as text, so `1.10` must not become the number 1.1.
        let m: manifest::SkillsetManifest =
            yaml_serde::from_str("manifestVersion: 1\nname: s\nversion: 1.10\n").unwrap();
        assert_eq!(m.version.as_str(), "1.10");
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
    fn blank_pattern_is_refused() {
        // It would select nothing to include, which means every skill.
        for blank in ["''", "' '", "'!'", "'! '"] {
            let text = format!("manifestVersion: 1\nname: s\nversion: v\nskills: [{blank}]\n");
            let err = error(&text);
            assert!(err.contains("skills[0]"), "{blank}: {err}");
        }
    }

    #[test]
    fn invalid_pattern_is_refused() {
        let err = error("manifestVersion: 1\nname: s\nversion: v\nskills: ['[']\n");
        assert!(err.contains("invalid pattern in `skills`"), "{err}");
    }
}

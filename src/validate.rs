//! The rules that let several archives be served together.
//!
//! After each archive's manifest has filtered it, no skill may be served by
//! more than one archive. Skills a manifest filters out are not looked at.

use std::{collections::HashMap, fmt, sync::Arc};

use rmcp::model::Skill;

use crate::{catalog::Skillset, keys::NameKey};

const MIB: u64 = 1024 * 1024;

/// Most problems a message lists before it says "and N more".
const MAX_LISTED: usize = 20;

/// Characters a skillset name may not contain when several archives are
/// served, so `skills=@<name>` can select it exactly.
const SELECTOR_UNSAFE: &[char] = &[',', '!', '@', '*', '?', '[', ']', '{', '}', '\\'];

/// What the archives must satisfy together.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Several archives are configured: each needs a unique, selectable name.
    pub(crate) multi: bool,
    /// Most bytes of files all the archives may unpack to together.
    pub(crate) max_bytes: u64,
}

/// Every reason a set of archives cannot be served together.
#[derive(Debug)]
pub(crate) struct Problems(Vec<String>);

impl fmt::Display for Problems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the skill archives cannot be served together")?;
        for problem in self.0.iter().take(MAX_LISTED) {
            write!(f, "\n- {problem}")?;
        }
        if let Some(more) = self.0.len().checked_sub(MAX_LISTED).filter(|n| *n > 0) {
            write!(f, "\n- and {more} more")?;
        }
        Ok(())
    }
}

impl std::error::Error for Problems {}

/// Refuse a skill name or URI used twice among the skills of one archive.
pub(crate) fn check_members(members: &[Skill]) -> anyhow::Result<()> {
    let mut seen: HashMap<NameKey, &Skill> = HashMap::new();
    let mut problems = Vec::new();
    for skill in members {
        if let Some(first) = seen.insert(NameKey::new(&skill.frontmatter.name), skill) {
            problems.push(format!(
                "skill {:?} appears twice: {} and {}",
                skill.frontmatter.name.as_str(),
                first.uri,
                skill.uri
            ));
        }
    }
    anyhow::ensure!(problems.is_empty(), "{}", problems.join("; "));
    Ok(())
}

/// Check that `sets` can be served together.
pub(crate) fn validate(sets: &[Arc<Skillset>], limits: &Limits) -> Result<(), Problems> {
    let mut problems = Vec::new();
    names(sets, limits, &mut problems);
    skills(sets, &mut problems);
    nesting(sets, &mut problems);
    let bytes = sets.iter().fold(0u64, |sum, s| sum.saturating_add(s.bytes));
    if bytes > limits.max_bytes {
        problems.push(format!(
            "the archives unpack to {} MiB together, over the limit of {} MiB",
            bytes.div_ceil(MIB),
            limits.max_bytes / MIB
        ));
    }
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Problems(problems))
    }
}

/// Skillset names: present, selectable and unique.
fn names(sets: &[Arc<Skillset>], limits: &Limits, problems: &mut Vec<String>) {
    let mut by_key: HashMap<NameKey, Vec<&Skillset>> = HashMap::new();
    for set in sets {
        let Some(name) = &set.name else {
            if limits.multi {
                problems.push(format!(
                    "{} has no skillset.yaml; every archive needs one when several are configured",
                    set.id
                ));
            }
            continue;
        };
        let unselectable = |c: char| c.is_whitespace() || SELECTOR_UNSAFE.contains(&c);
        if limits.multi && name.contains(unselectable) {
            problems.push(format!(
                "{}: the name cannot contain whitespace or any of , ! @ * ? [ ] {{ }} \\ when several archives are configured",
                set.label()
            ));
        }
        by_key.entry(NameKey::new(name)).or_default().push(set);
    }
    for same in by_key.values().filter(|same| same.len() > 1) {
        let listed: Vec<String> = same.iter().map(|s| s.id.clone()).collect();
        problems.push(format!(
            "two archives are named {:?}: {}",
            same[0].name.as_deref().unwrap_or_default(),
            listed.join(", ")
        ));
    }
}

/// A skill name served by two archives.
fn skills(sets: &[Arc<Skillset>], problems: &mut Vec<String>) {
    let mut by_key: HashMap<NameKey, Vec<(&Skillset, &str)>> = HashMap::new();
    for set in sets {
        for skill in &set.members {
            let name = skill.frontmatter.name.as_str();
            by_key
                .entry(NameKey::new(name))
                .or_default()
                .push((set, name));
        }
    }
    for same in by_key.values().filter(|same| same.len() > 1) {
        let spelling = same[0].1;
        if same.iter().all(|(_, name)| *name == spelling) {
            let labels: Vec<String> = same.iter().map(|(set, _)| set.label()).collect();
            problems.push(format!(
                "skill {spelling:?} is in more than one skillset: {}. Filter it out of all but one with \"!{spelling}\" in skillset.yaml",
                labels.join(", ")
            ));
        } else {
            let each: Vec<String> = same
                .iter()
                .map(|(set, name)| format!("{name:?} in {}", set.label()))
                .collect();
            problems.push(format!(
                "skills that differ only by case or Unicode form would collide on a case-insensitive file system: {}",
                each.join(", ")
            ));
        }
    }
}

/// A member skill root inside the root of another archive's member skill.
fn nesting(sets: &[Arc<Skillset>], problems: &mut Vec<String>) {
    let mut roots: HashMap<NameKey, Vec<(&Skillset, &str)>> = HashMap::new();
    for set in sets {
        for root in set.roots.iter().filter(|r| r.member) {
            roots
                .entry(NameKey::of_uri(&root.uri))
                .or_default()
                .push((set, root.uri.as_str()));
        }
    }
    for (key, same) in &roots {
        // The loader ties a skill's name to its directory, so this cannot happen
        // today. Two archives on one URI would be routed to one of them.
        for (a, (first, uri)) in same.iter().enumerate() {
            for (second, _) in &same[a + 1..] {
                if first.slot != second.slot {
                    problems.push(format!(
                        "skill root {uri} is in both {} and {}",
                        first.label(),
                        second.label()
                    ));
                }
            }
        }
        let inner = same;
        for outer_key in key.ancestors() {
            let Some(outer) = roots.get(&outer_key) else {
                continue;
            };
            for (outer_set, outer_uri) in outer {
                for (inner_set, inner_uri) in inner {
                    if outer_set.slot != inner_set.slot {
                        problems.push(format!(
                            "skill root {inner_uri} ({}) is inside {outer_uri} ({})",
                            inner_set.label(),
                            outer_set.label()
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        Catalog,
        tests::{limits, write_manifest, write_skill},
    };

    /// One directory per archive: `(name, skills, manifest filter)`.
    fn build(
        archives: &[(&str, &[&str], Option<&str>)],
    ) -> (Vec<tempfile::TempDir>, Vec<std::path::PathBuf>) {
        let dirs: Vec<_> = archives
            .iter()
            .map(|(name, skills, filter)| {
                let dir = tempfile::tempdir().unwrap();
                for skill in *skills {
                    write_skill(dir.path(), skill);
                }
                write_manifest(dir.path(), name, *filter);
                dir
            })
            .collect();
        let paths = dirs.iter().map(|d| d.path().to_path_buf()).collect();
        (dirs, paths)
    }

    fn load(archives: &[(&str, &[&str], Option<&str>)]) -> String {
        let (_keep, paths) = build(archives);
        match Catalog::from_dirs(&paths, &limits(true)) {
            Ok(_) => String::new(),
            Err(e) => format!("{e:#}"),
        }
    }

    #[test]
    fn disjoint_archives_pass() {
        assert_eq!(load(&[("a", &["x"], None), ("b", &["y"], None)]), "");
    }

    #[test]
    fn a_skill_in_two_member_sets_is_refused_naming_both() {
        let err = load(&[("a", &["x"], None), ("b", &["x"], None)]);
        assert!(
            err.contains("skill \"x\" is in more than one skillset"),
            "{err}"
        );
        assert!(
            err.contains("skillset \"a\"") && err.contains("skillset \"b\""),
            "{err}"
        );
        assert!(err.contains("\"!x\""), "{err}");
    }

    #[test]
    fn a_skill_filtered_out_of_one_archive_is_fine() {
        assert_eq!(
            load(&[("a", &["x", "y"], Some("['!x']")), ("b", &["x"], None)]),
            ""
        );
    }

    #[test]
    fn duplicate_skillset_names_are_refused_even_by_case() {
        let err = load(&[("Ops", &["x"], None), ("ops", &["y"], None)]);
        assert!(err.contains("two archives are named"), "{err}");
    }

    #[test]
    fn multi_mode_needs_a_manifest_in_every_archive() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "x");
        let err = Catalog::from_dirs(&[dir.path().into()], &limits(true))
            .err()
            .unwrap();
        assert!(
            format!("{err:#}").contains("has no skillset.yaml"),
            "{err:#}"
        );
    }

    #[test]
    fn multi_mode_refuses_names_clients_could_not_select() {
        for name in ["a,b", "a*", "a b", "@a", "a!"] {
            let dir = tempfile::tempdir().unwrap();
            write_skill(dir.path(), "x");
            write_manifest(dir.path(), &format!("'{name}'"), None);
            let err = Catalog::from_dirs(&[dir.path().into()], &limits(true))
                .err()
                .unwrap();
            assert!(
                format!("{err:#}").contains("cannot contain"),
                "{name}: {err:#}"
            );
            // The same name is fine for a single archive.
            assert!(Catalog::from_dirs(&[dir.path().into()], &limits(false)).is_ok());
        }
    }

    #[test]
    fn cross_archive_nesting_is_refused_but_nesting_inside_one_archive_is_not() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_skill(a.path(), "outer");
        write_manifest(a.path(), "a", None);
        write_skill(&a.path().join("outer"), "inner");
        write_skill(b.path(), "y");
        write_manifest(b.path(), "b", None);
        let one = Catalog::from_dirs(&[a.path().into(), b.path().into()], &limits(true));
        assert!(one.is_ok(), "{:#}", one.err().unwrap());

        // Move `inner` into archive b under a directory called `outer`.
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_skill(a.path(), "outer");
        write_manifest(a.path(), "a", None);
        let nested = b.path().join("outer");
        std::fs::create_dir_all(&nested).unwrap();
        write_skill(&nested, "inner");
        write_manifest(b.path(), "b", None);
        let err = Catalog::from_dirs(&[a.path().into(), b.path().into()], &limits(true))
            .err()
            .unwrap();
        let text = format!("{err:#}");
        assert!(
            text.contains("skill://outer/inner") && text.contains("is inside"),
            "{text}"
        );
    }

    #[test]
    fn a_name_inside_one_archive_twice_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "x");
        write_skill(&dir.path().join("sub"), "x");
        write_manifest(dir.path(), "a", None);
        let err = Catalog::from_dirs(&[dir.path().into()], &limits(false))
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("appears twice"), "{err:#}");
    }

    #[test]
    fn every_problem_is_listed_sorted_and_capped() {
        let problems = Problems((0..25).map(|i| format!("p{i:02}")).collect());
        let text = problems.to_string();
        assert!(text.contains("p00") && text.contains("p19"));
        assert!(!text.contains("p20"));
        assert!(text.ends_with("and 5 more"), "{text}");
    }
}

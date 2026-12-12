//! Per-request skill filter from the `?skills=` query parameter.
//!
//! A comma-separated list of globs matched against skill names; a `!` prefix
//! excludes. A skill is visible when it matches some include (or there are no
//! includes) and no exclude. A token `@<skillset>` first selects skill sets by
//! exact name. This narrows what a client sees; it is not authorization,
//! since anyone holding the token can drop the parameter.

use std::{collections::HashMap, sync::Arc};

use axum::{extract::Query, http::request::Parts};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rmcp::{
    ErrorData,
    model::{ReadResourceDirectoryResult, ReadResourceResult, Resource, Skill},
};

use crate::{catalog::Snapshot, keys::is_selectable};

const PARAM: &str = "skills";

/// Include and exclude globs over skill names.
#[derive(Debug)]
pub(crate) struct SkillFilter {
    include: Option<GlobSet>,
    exclude: GlobSet,
}

impl SkillFilter {
    /// Build from patterns that are already split, such as a YAML list, so a
    /// comma inside one pattern (`{a,b}`) stays part of it.
    pub(crate) fn from_patterns<'a>(
        patterns: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, globset::Error> {
        let (mut include, mut exclude) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        let mut any_include = false;
        for pat in patterns
            .into_iter()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            match pat.strip_prefix('!') {
                Some(pat) => exclude.add(Glob::new(pat.trim())?),
                None => {
                    any_include = true;
                    include.add(Glob::new(pat)?)
                }
            };
        }
        Ok(Self {
            include: any_include.then(|| include.build()).transpose()?,
            exclude: exclude.build()?,
        })
    }

    /// Whether the skill called `name` is visible.
    pub(crate) fn allows(&self, name: &str) -> bool {
        self.include.as_ref().is_none_or(|i| i.is_match(name)) && !self.exclude.is_match(name)
    }
}

/// What a client asks for with `?skills=`: optional skillset names, written
/// `@<skillset>`, and the skill patterns that apply inside them.
#[derive(Debug)]
pub(crate) struct RequestFilter {
    skillsets: Vec<String>,
    patterns: SkillFilter,
}

impl RequestFilter {
    /// Parse `@backend,@ops,git-*,!legacy`. A skillset is an exact name.
    pub(crate) fn parse(spec: &str) -> Result<Self, String> {
        let mut skillsets = Vec::new();
        let mut patterns = Vec::new();
        for token in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if token
                .strip_prefix('!')
                .is_some_and(|rest| rest.trim_start().starts_with('@'))
            {
                return Err(format!(
                    "{token:?}: a skillset cannot be excluded; leave it out of the @ list"
                ));
            }
            match token.strip_prefix('@') {
                Some(name) => {
                    let name = name.trim();
                    if name.is_empty() {
                        return Err("\"@\" needs a skillset name".into());
                    }
                    if !is_selectable(name) {
                        return Err(format!(
                            "{token:?}: a skillset is selected by its exact name, which has no whitespace or any of , ! @ * ? [ ] {{ }} \\"
                        ));
                    }
                    skillsets.push(name.to_owned());
                }
                None => patterns.push(token),
            }
        }
        let patterns = SkillFilter::from_patterns(patterns).map_err(|e| e.to_string())?;
        Ok(Self {
            skillsets,
            patterns,
        })
    }

    /// The filter carried by an HTTP request, if any.
    pub(crate) fn from_parts(parts: &Parts) -> Result<Option<Self>, ErrorData> {
        let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(&parts.uri) else {
            return Err(ErrorData::invalid_params("malformed query string", None));
        };
        query
            .get(PARAM)
            .map(|spec| Self::parse(spec))
            .transpose()
            .map_err(|e| ErrorData::invalid_params(format!("invalid `{PARAM}` filter: {e}"), None))
    }
}

/// The skills a request may see, and which resource URIs belong to them.
pub(crate) struct Visible {
    snapshot: Arc<Snapshot>,
    /// Per skill set: whether the request selected it.
    selected: Vec<bool>,
    patterns: Option<SkillFilter>,
    /// The visible skills, ordered by URI.
    pub(crate) skills: Vec<Skill>,
}

impl Visible {
    /// A skill is visible when it is in a selected skill set, in the skill
    /// set's manifest, and passes the request's patterns.
    pub(crate) fn new(
        snapshot: Arc<Snapshot>,
        filter: Option<RequestFilter>,
    ) -> Result<Self, ErrorData> {
        let (selected, patterns) = match filter {
            None => (vec![true; snapshot.sets.len()], None),
            Some(f) => (select(&snapshot, &f.skillsets)?, Some(f.patterns)),
        };
        let mut visible = Self {
            snapshot,
            selected,
            patterns,
            skills: Vec::new(),
        };
        visible.skills = visible
            .snapshot
            .members()
            .filter(|(set, skill)| visible.allows_name(*set, &skill.frontmatter.name))
            .map(|(_, skill)| skill.clone())
            .collect();
        Ok(visible)
    }

    fn allows_name(&self, set: usize, name: &str) -> bool {
        self.selected[set] && self.patterns.as_ref().is_none_or(|p| p.allows(name))
    }

    /// The state this request reads from.
    pub(crate) fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Whether `uri` lies in a visible skill. With nested skills the
    /// innermost (longest) root of the owning skill set owns the URI.
    pub(crate) fn allows_uri(&self, uri: &str) -> bool {
        self.owner_of(uri).is_some()
    }

    /// Index of the skill set that serves `uri`, if the request may see it.
    fn owner_of(&self, uri: &str) -> Option<usize> {
        let set = self.snapshot.owner(uri)?;
        let root = self.snapshot.sets[set]
            .roots
            .iter()
            .filter(|root| {
                uri.strip_prefix(root.uri.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .max_by_key(|root| root.uri.len())?;
        (root.member && self.allows_name(set, &root.name)).then_some(set)
    }

    /// Name of the skill set that serves `uri`.
    pub(crate) fn skillset_of(&self, uri: &str) -> Option<&str> {
        let set = self.snapshot.owner(uri)?;
        self.snapshot.sets[set].name.as_deref()
    }

    /// `resources/read` for a file of a visible skill.
    pub(crate) fn read_resource(&self, uri: &str) -> Option<ReadResourceResult> {
        let set = self.owner_of(uri)?;
        self.snapshot.sets[set].catalog.read_resource(uri)
    }

    /// `resources/directory/read` for a directory of a visible skill.
    pub(crate) fn read_directory(
        &self,
        uri: &str,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        let Some(set) = self.owner_of(uri) else {
            return Err(ErrorData::invalid_params(
                format!("not a directory: {uri}"),
                None,
            ));
        };
        let mut dir = self.snapshot.sets[set]
            .catalog
            .read_resource_directory(uri)?;
        // A skill directory may contain a nested (possibly hidden) skill.
        dir.resources.retain(|r| self.owner_of(&r.uri) == Some(set));
        Ok(dir)
    }

    /// The `SKILL.md` resource of every visible skill, ordered by URI.
    pub(crate) fn resources(&self) -> Vec<Resource> {
        let mut all: Vec<Resource> = Vec::new();
        for (index, set) in self.snapshot.sets.iter().enumerate() {
            all.extend(
                set.catalog
                    .resources()
                    .into_iter()
                    .filter(|r| self.owner_of(&r.uri) == Some(index)),
            );
        }
        all.sort_by(|a, b| a.uri.cmp(&b.uri));
        all
    }
}

/// Which skill sets a request selected. Without `@` tokens, all of them.
fn select(snapshot: &Snapshot, names: &[String]) -> Result<Vec<bool>, ErrorData> {
    if names.is_empty() {
        return Ok(vec![true; snapshot.sets.len()]);
    }
    let mut selected = vec![false; snapshot.sets.len()];
    for name in names {
        let Some(index) = snapshot.set_named(name) else {
            let loaded: Vec<&str> = snapshot
                .sets
                .iter()
                .filter_map(|s| s.name.as_deref())
                .collect();
            let not_yet = match snapshot.pending.len() {
                0 => String::new(),
                n => format!("; {n} archive(s) not loaded yet"),
            };
            return Err(ErrorData::invalid_params(
                format!(
                    "unknown skillset {name:?}; loaded: {}{not_yet}",
                    if loaded.is_empty() {
                        "none with a name".to_owned()
                    } else {
                        loaded.join(", ")
                    }
                ),
                None,
            ));
        };
        selected[index] = true;
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        Catalog,
        tests::{limits, write_manifest, write_skill},
    };

    fn patterns(spec: &str) -> SkillFilter {
        RequestFilter::parse(spec).unwrap().patterns
    }

    #[test]
    fn include_exclude_semantics() {
        let f = patterns("git-*, aws-*, !aws-legacy");
        assert!(f.allows("git-commit"));
        assert!(f.allows("aws-lambda"));
        assert!(!f.allows("aws-legacy"));
        assert!(!f.allows("hello"));

        let only_exclude = patterns("!secret-*");
        assert!(only_exclude.allows("hello"));
        assert!(!only_exclude.allows("secret-x"));

        assert!(patterns("").allows("anything"));
        assert!(RequestFilter::parse("[").is_err());
    }

    #[test]
    fn skillset_tokens_are_separated_from_patterns() {
        let f = RequestFilter::parse("@backend, @Ops ,git-*,!old").unwrap();
        assert_eq!(f.skillsets, ["backend", "Ops"]);
        assert!(f.patterns.allows("git-x"));
        assert!(!f.patterns.allows("old"));
    }

    #[test]
    fn skillset_selectors_are_exact_names_only() {
        for bad in [
            "@", "@ ", "@back*", "@a?b", "@{a,b}", "@[a]", "!@a", "! @a", "@@a",
        ] {
            assert!(RequestFilter::parse(bad).is_err(), "{bad} was accepted");
        }
    }

    /// Two skill sets: `one` has `git`, `aws`; `two` has `hello`, `aws-x`.
    fn two() -> (Vec<tempfile::TempDir>, Catalog) {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["git", "aws"] {
            write_skill(a.path(), name);
        }
        write_manifest(a.path(), "one", None);
        for name in ["hello", "aws-x"] {
            write_skill(b.path(), name);
        }
        write_manifest(b.path(), "two", None);
        let dirs = [a.path().into(), b.path().into()];
        let catalog = Catalog::from_dirs(&dirs, &limits(true)).unwrap();
        (vec![a, b], catalog)
    }

    fn names(catalog: &Catalog, spec: Option<&str>) -> Result<Vec<String>, ErrorData> {
        let filter = spec.map(|s| RequestFilter::parse(s).unwrap());
        let visible = Visible::new(catalog.snapshot(), filter)?;
        Ok(visible
            .skills
            .iter()
            .map(|s| s.frontmatter.name.to_string())
            .collect())
    }

    #[test]
    fn skillset_selection_narrows_before_patterns() {
        let (_keep, catalog) = two();
        assert_eq!(
            names(&catalog, None).unwrap(),
            ["aws-x", "aws", "git", "hello"]
        );
        assert_eq!(names(&catalog, Some("@one")).unwrap(), ["aws", "git"]);
        assert_eq!(names(&catalog, Some("@TWO,@one")).unwrap().len(), 4);
        assert_eq!(names(&catalog, Some("@one,aws*")).unwrap(), ["aws"]);
        assert_eq!(names(&catalog, Some("@two,!aws-*")).unwrap(), ["hello"]);
        assert_eq!(names(&catalog, Some("aws*")).unwrap(), ["aws-x", "aws"]);
    }

    #[test]
    fn unknown_skillset_names_the_loaded_ones() {
        let (_keep, catalog) = two();
        let err = names(&catalog, Some("@nope")).unwrap_err();
        assert!(
            err.message.contains("unknown skillset \"nope\""),
            "{}",
            err.message
        );
        assert!(err.message.contains("one, two"), "{}", err.message);
    }

    #[test]
    fn uris_are_routed_to_the_selected_skillset_only() {
        let (_keep, catalog) = two();
        let all = Visible::new(catalog.snapshot(), None).unwrap();
        assert!(all.allows_uri("skill://git/SKILL.md"));
        assert!(all.allows_uri("skill://hello"));
        assert!(!all.allows_uri("skill://other/SKILL.md"));
        assert!(all.read_resource("skill://hello/SKILL.md").is_some());
        assert_eq!(all.skillset_of("skill://hello/SKILL.md"), Some("two"));

        let filter = RequestFilter::parse("@one").unwrap();
        let one = Visible::new(catalog.snapshot(), Some(filter)).unwrap();
        assert!(one.allows_uri("skill://git/SKILL.md"));
        assert!(!one.allows_uri("skill://hello/SKILL.md"));
        assert!(one.read_resource("skill://hello/SKILL.md").is_none());
        assert!(one.read_directory("skill://hello").is_err());
        let uris: Vec<String> = one.resources().into_iter().map(|r| r.uri).collect();
        assert_eq!(uris, ["skill://aws/SKILL.md", "skill://git/SKILL.md"]);
    }

    #[test]
    fn a_hidden_nested_skill_stays_hidden_inside_a_member() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "a");
        write_skill(&tmp.path().join("a"), "b");
        write_manifest(tmp.path(), "s", Some("['!b']"));
        let catalog = Catalog::from_dirs(&[tmp.path().into()], &limits(false)).unwrap();
        let v = Visible::new(catalog.snapshot(), None).unwrap();
        assert!(v.allows_uri("skill://a"));
        assert!(v.allows_uri("skill://a/SKILL.md"));
        assert!(!v.allows_uri("skill://a/b/SKILL.md"));
        assert!(!v.allows_uri("skill://ab/SKILL.md"));
        let listed: Vec<String> = v
            .read_directory("skill://a")
            .unwrap()
            .resources
            .into_iter()
            .map(|r| r.uri)
            .collect();
        assert_eq!(listed, ["skill://a/SKILL.md"]);
    }

    #[test]
    fn a_filtered_out_twin_never_leaks_through_the_other_skillset() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_skill(a.path(), "x");
        write_skill(a.path(), "y");
        write_manifest(a.path(), "one", Some("['!x']"));
        write_skill(b.path(), "x");
        write_manifest(b.path(), "two", None);
        let dirs = [a.path().into(), b.path().into()];
        let catalog = Catalog::from_dirs(&dirs, &limits(true)).unwrap();
        let v = Visible::new(catalog.snapshot(), None).unwrap();
        assert_eq!(v.skillset_of("skill://x/SKILL.md"), Some("two"));
        assert_eq!(v.resources().len(), 2);
    }
}

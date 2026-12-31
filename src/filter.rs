//! Per-request skill filter from the `?skills=` query parameter.
//!
//! A comma-separated list of tokens. `@<skillset>` adds every skill of a skill
//! set (exact name); a bare name or glob adds the matching skills of all skill
//! sets; a `!` prefix subtracts, and applies last. Without any adding token the
//! base is every skill, so `!legacy` means "all but `legacy`". Without the
//! parameter a client sees everything. This chooses what a client sees; it is
//! not authorization, since anyone holding the token can drop the parameter.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use axum::{extract::Query, http::request::Parts};
use globset::{Glob, GlobSet, GlobSetBuilder};
use percent_encoding::percent_decode_str;
use rmcp::{
    ErrorData,
    model::{
        DIRECTORY_MIME_TYPE, ReadResourceDirectoryResult, ReadResourceResult, Resource, Skill,
    },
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

/// What a client asks for with `?skills=`: skill sets (`@<skillset>`) and
/// skill globs to add, and the same two kinds of token to subtract.
#[derive(Debug)]
pub(crate) struct RequestFilter {
    add_sets: Vec<String>,
    add: Option<GlobSet>,
    /// Added names without a wildcard; one that no skill has is logged and ignored.
    literals: Vec<String>,
    exclude_sets: Vec<String>,
    exclude: GlobSet,
}

/// Whether `pattern` is a plain skill name.
fn is_literal(pattern: &str) -> bool {
    !pattern.contains(['*', '?', '[', ']', '{', '}', '\\'])
}

fn skillset_name(token: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("\"@\" needs a skillset name".into());
    }
    if !is_selectable(name) {
        return Err(format!(
            "{token:?}: a skillset is selected by its exact name, which has no whitespace or any of , ! @ * ? [ ] {{ }} \\"
        ));
    }
    Ok(name.to_owned())
}

impl RequestFilter {
    /// Parse `@lab,simplify,glab,!old`. A skillset is an exact name.
    pub(crate) fn parse(spec: &str) -> Result<Self, String> {
        let mut filter = Self {
            add_sets: Vec::new(),
            add: None,
            literals: Vec::new(),
            exclude_sets: Vec::new(),
            exclude: GlobSet::empty(),
        };
        let (mut add, mut exclude) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        let mut any_add = false;
        for token in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (subtract, rest) = match token.strip_prefix('!') {
                Some(rest) => (true, rest.trim()),
                None => (false, token),
            };
            if rest.is_empty() {
                return Err(format!("{token:?}: nothing after \"!\""));
            }
            if let Some(name) = rest.strip_prefix('@') {
                let name = skillset_name(token, name)?;
                if subtract {
                    filter.exclude_sets.push(name);
                } else {
                    filter.add_sets.push(name);
                }
            } else if subtract {
                exclude.add(Glob::new(rest).map_err(|e| e.to_string())?);
            } else {
                any_add = true;
                add.add(Glob::new(rest).map_err(|e| e.to_string())?);
                if is_literal(rest) {
                    filter.literals.push(rest.to_owned());
                }
            }
        }
        if !filter.add_sets.is_empty() && any_add {
            tracing::warn!(
                "skills filter mixes @skillset and skill names; both add (a glob no longer narrows a skillset)"
            );
        }
        filter.add = any_add
            .then(|| add.build())
            .transpose()
            .map_err(|e| e.to_string())?;
        filter.exclude = exclude.build().map_err(|e| e.to_string())?;
        Ok(filter)
    }

    /// Whether the request adds anything; if not, its base is every skill.
    fn adds(&self) -> bool {
        !self.add_sets.is_empty() || self.add.is_some()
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

/// A parsed request resolved against one snapshot.
#[derive(Debug)]
struct Choice {
    filter: RequestFilter,
    /// Per skill set: whether the request added it.
    added: Vec<bool>,
    /// Per skill set: whether the request subtracted it.
    removed: Vec<bool>,
}

/// The skills a request may see, and which resource URIs belong to them.
pub(crate) struct Visible {
    snapshot: Arc<Snapshot>,
    choice: Option<Choice>,
    /// The visible skills, ordered by URI.
    pub(crate) skills: Vec<Skill>,
}

impl Visible {
    /// A skill is visible when it is in the skill set's manifest, is added by
    /// the request (or the request adds nothing) and is not subtracted.
    pub(crate) fn new(
        snapshot: Arc<Snapshot>,
        filter: Option<RequestFilter>,
    ) -> Result<Self, ErrorData> {
        let choice = filter.map(|f| resolve(&snapshot, f)).transpose()?;
        let mut visible = Self {
            snapshot,
            choice,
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
        let Some(c) = &self.choice else {
            return true;
        };
        let f = &c.filter;
        let base = !f.adds() || c.added[set] || f.add.as_ref().is_some_and(|a| a.is_match(name));
        base && !c.removed[set] && !f.exclude.is_match(name)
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

    /// `resources/directory/read` for a directory of a visible skill, or for
    /// a level above visible skills, up to the root `skill://`.
    pub(crate) fn read_directory(
        &self,
        uri: &str,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        let Some(set) = self.owner_of(uri) else {
            return self.read_prefix(uri);
        };
        let mut dir = self.snapshot.sets[set]
            .catalog
            .read_resource_directory(uri)?;
        // A skill directory may contain a nested (possibly hidden) skill.
        dir.resources.retain(|r| self.owner_of(&r.uri) == Some(set));
        Ok(dir)
    }

    /// The directories directly under `uri` that lead to a visible skill. No
    /// skill set's catalog has these levels, since they span all of them.
    fn read_prefix(&self, uri: &str) -> Result<ReadResourceDirectoryResult, ErrorData> {
        const ROOT: &str = "skill://";
        let prefix = if uri == ROOT {
            ROOT.to_owned()
        } else {
            format!("{uri}/")
        };
        let children: BTreeSet<&str> = self
            .skills
            .iter()
            .filter_map(|skill| skill.uri.strip_suffix("/SKILL.md")?.strip_prefix(&prefix))
            .filter_map(|rest| rest.split('/').next())
            .collect();
        // The root exists even when the request sees no skill.
        if children.is_empty() && uri != ROOT {
            return Err(ErrorData::invalid_params(
                format!("not a directory: {uri}"),
                None,
            ));
        }
        let resources = children
            .into_iter()
            .map(|segment| {
                let name = percent_decode_str(segment).decode_utf8_lossy();
                Resource::new(format!("{prefix}{segment}"), name)
                    .with_mime_type(DIRECTORY_MIME_TYPE)
            })
            .collect();
        Ok(ReadResourceDirectoryResult::with_all_items(resources))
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

/// Index of each named skill set, or an error that lists the loaded ones.
fn indices(snapshot: &Snapshot, names: &[String]) -> Result<Vec<usize>, ErrorData> {
    names
        .iter()
        .map(|name| {
            snapshot.set_named(name).ok_or_else(|| {
                let loaded: Vec<&str> = snapshot
                    .sets
                    .iter()
                    .filter_map(|s| s.name.as_deref())
                    .collect();
                let not_yet = match snapshot.pending.len() {
                    0 => String::new(),
                    n => format!("; {n} archive(s) not loaded yet"),
                };
                ErrorData::invalid_params(
                    format!(
                        "unknown skillset {name:?}; loaded: {}{not_yet}",
                        if loaded.is_empty() {
                            "none with a name".to_owned()
                        } else {
                            loaded.join(", ")
                        }
                    ),
                    None,
                )
            })
        })
        .collect()
}

/// Resolve a request's tokens against the skill sets and skills of `snapshot`.
fn resolve(snapshot: &Snapshot, f: RequestFilter) -> Result<Choice, ErrorData> {
    let mut added = vec![false; snapshot.sets.len()];
    let mut removed = vec![false; snapshot.sets.len()];
    for i in indices(snapshot, &f.add_sets)? {
        added[i] = true;
    }
    for i in indices(snapshot, &f.exclude_sets)? {
        removed[i] = true;
    }
    // A plain name that no loaded skill has matches nothing. It must not fail
    // the request: the skill may be renamed or its archive still pending.
    if !f.literals.is_empty() {
        let served: std::collections::HashSet<&str> = snapshot
            .members()
            .map(|(_, s)| s.frontmatter.name.as_str())
            .collect();
        for name in f.literals.iter().filter(|n| !served.contains(n.as_str())) {
            tracing::warn!(
                skill = %name,
                pending = snapshot.pending.len(),
                "requested skill is not served; ignoring"
            );
        }
    }
    Ok(Choice {
        filter: f,
        added,
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        Catalog,
        tests::{limits, write_manifest, write_skill},
    };

    #[test]
    fn tokens_are_sorted_into_adds_and_subtractions() {
        let f = RequestFilter::parse("@backend, @Ops ,git-*,simplify,!old,!@legacy").unwrap();
        assert_eq!(f.add_sets, ["backend", "Ops"]);
        assert_eq!(f.exclude_sets, ["legacy"]);
        assert_eq!(f.literals, ["simplify"]);
        assert!(f.adds());
        assert!(f.add.as_ref().unwrap().is_match("git-x"));
        assert!(f.exclude.is_match("old"));
        assert!(!RequestFilter::parse("!old").unwrap().adds());
        assert!(!RequestFilter::parse("").unwrap().adds());
        assert!(RequestFilter::parse("[").is_err());
        assert!(RequestFilter::parse("![").is_err());
    }

    #[test]
    fn skillset_selectors_are_exact_names_only() {
        for bad in ["@", "@ ", "@back*", "@a?b", "@{a,b}", "@[a]", "!@", "@@a"] {
            assert!(RequestFilter::parse(bad).is_err(), "{bad} was accepted");
        }
        assert!(RequestFilter::parse("!@a").is_ok());
        assert!(RequestFilter::parse("! @a").is_ok());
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
    fn tokens_add_and_bang_subtracts() {
        let (_keep, catalog) = two();
        let n = |spec| names(&catalog, spec).unwrap();
        assert_eq!(n(None), ["aws-x", "aws", "git", "hello"]);
        assert_eq!(n(Some("")), ["aws-x", "aws", "git", "hello"]);
        assert_eq!(n(Some("@one")), ["aws", "git"]);
        assert_eq!(n(Some("@TWO,@one")).len(), 4);
        // A skill set plus a skill of another one.
        assert_eq!(n(Some("@one,hello")), ["aws", "git", "hello"]);
        // A glob adds from every skill set; it no longer narrows `@one`.
        assert_eq!(n(Some("@one,aws*")), ["aws-x", "aws", "git"]);
        assert_eq!(n(Some("aws*")), ["aws-x", "aws"]);
        // The same skill twice is listed once.
        assert_eq!(n(Some("@one,git")), ["aws", "git"]);
        // Subtraction applies last, whatever the order.
        assert_eq!(n(Some("@two,!aws-*")), ["hello"]);
        assert_eq!(n(Some("!aws-*,@two")), ["hello"]);
        // Only subtractions start from every skill.
        assert_eq!(n(Some("!aws-*")), ["aws", "git", "hello"]);
        assert_eq!(n(Some("!@one")), ["aws-x", "hello"]);
        assert_eq!(n(Some("@one,!@one")), Vec::<String>::new());
        // A glob that matches nothing is not an error.
        assert_eq!(n(Some("zzz*")), Vec::<String>::new());
    }

    #[test]
    fn an_unknown_plain_name_matches_nothing() {
        let (_keep, catalog) = two();
        assert_eq!(
            names(&catalog, Some("@one,simplfy")).unwrap(),
            names(&catalog, Some("@one")).unwrap()
        );
        assert!(names(&catalog, Some("simplfy")).unwrap().is_empty());
        assert!(names(&catalog, Some("simplfy*")).unwrap().is_empty());
        assert!(names(&catalog, Some("!simplfy")).is_ok());
    }

    #[test]
    fn an_empty_subtraction_is_refused() {
        assert!(RequestFilter::parse("!").is_err());
        assert!(RequestFilter::parse("! ").is_err());
        assert!(RequestFilter::parse("a,!").is_err());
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

    fn listed(visible: &Visible, uri: &str) -> Vec<String> {
        let dir = visible.read_directory(uri).unwrap();
        dir.resources.into_iter().map(|r| r.uri).collect()
    }

    #[test]
    fn the_root_lists_the_visible_skills_of_every_skillset() {
        let (_keep, catalog) = two();
        let all = Visible::new(catalog.snapshot(), None).unwrap();
        assert_eq!(
            listed(&all, "skill://"),
            [
                "skill://aws",
                "skill://aws-x",
                "skill://git",
                "skill://hello"
            ]
        );
        let filter = RequestFilter::parse("@one,!git").unwrap();
        let one = Visible::new(catalog.snapshot(), Some(filter)).unwrap();
        assert_eq!(listed(&one, "skill://"), ["skill://aws"]);
        let filter = RequestFilter::parse("zzz*").unwrap();
        let none = Visible::new(catalog.snapshot(), Some(filter)).unwrap();
        assert!(listed(&none, "skill://").is_empty());
    }

    #[test]
    fn a_prefix_of_visible_skills_is_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(&tmp.path().join("team"), "a");
        write_skill(&tmp.path().join("team"), "b");
        write_skill(&tmp.path().join("other"), "c");
        write_manifest(tmp.path(), "s", Some("['!c']"));
        let catalog = Catalog::from_dirs(&[tmp.path().into()], &limits(false)).unwrap();
        let v = Visible::new(catalog.snapshot(), None).unwrap();
        assert_eq!(listed(&v, "skill://"), ["skill://team"]);
        assert_eq!(
            listed(&v, "skill://team"),
            ["skill://team/a", "skill://team/b"]
        );
        for uri in ["skill://other", "skill://tea", "skill://team/", "bundle://"] {
            assert!(v.read_directory(uri).is_err(), "{uri} was listed");
        }
    }
}

//! Per-request skill filter from the `?skills=` query parameter.
//!
//! A comma-separated list of globs matched against skill names; a `!` prefix
//! excludes. A skill is visible when it matches some include (or there are no
//! includes) and no exclude. This narrows what a client sees; it is not
//! authorization, since anyone holding the token can drop the parameter.

use std::collections::HashMap;

use axum::{extract::Query, http::request::Parts};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rmcp::{ErrorData, model::Skill};

use crate::skillset::Members;

const PARAM: &str = "skills";

/// Include and exclude globs over skill names.
#[derive(Debug)]
pub(crate) struct SkillFilter {
    include: Option<GlobSet>,
    exclude: GlobSet,
}

impl SkillFilter {
    /// Parse a pattern list such as `git-*,aws-*,!aws-legacy`.
    pub(crate) fn parse(spec: &str) -> Result<Self, globset::Error> {
        Self::from_patterns(spec.split(','))
    }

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

    /// Whether the skill called `name` is visible.
    pub(crate) fn allows(&self, name: &str) -> bool {
        self.include.as_ref().is_none_or(|i| i.is_match(name)) && !self.exclude.is_match(name)
    }
}

/// The skills a request may see, and which resource URIs belong to them.
pub(crate) struct Visible {
    /// Every skill's root, visible or not.
    roots: Vec<Root>,
    /// The visible skills.
    pub(crate) skills: Vec<Skill>,
}

/// A skill's root URI (`skill://dir`) and whether the request may see it.
struct Root {
    uri: String,
    visible: bool,
}

impl Visible {
    /// A skill is visible when it is in the skill set and passes the
    /// request's filter.
    pub(crate) fn new(all: Vec<Skill>, members: &Members, filter: Option<&SkillFilter>) -> Self {
        let mut roots = Vec::with_capacity(all.len());
        let mut skills = Vec::with_capacity(all.len());
        for skill in all {
            let name = &skill.frontmatter.name;
            let visible = members.allows(name) && filter.is_none_or(|f| f.allows(name));
            let root = skill.uri.strip_suffix("/SKILL.md").unwrap_or(&skill.uri);
            roots.push(Root {
                uri: root.to_owned(),
                visible,
            });
            if visible {
                skills.push(skill);
            }
        }
        Self { roots, skills }
    }

    /// Whether `uri` lies in a visible skill. With nested skills the
    /// innermost (longest) root owns the URI.
    pub(crate) fn allows_uri(&self, uri: &str) -> bool {
        self.roots
            .iter()
            .filter(|root| {
                uri.strip_prefix(root.uri.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .max_by_key(|root| root.uri.len())
            .is_some_and(|root| root.visible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_exclude_semantics() {
        let f = SkillFilter::parse("git-*, aws-*, !aws-legacy").unwrap();
        assert!(f.allows("git-commit"));
        assert!(f.allows("aws-lambda"));
        assert!(!f.allows("aws-legacy"));
        assert!(!f.allows("hello"));

        let only_exclude = SkillFilter::parse("!secret-*").unwrap();
        assert!(only_exclude.allows("hello"));
        assert!(!only_exclude.allows("secret-x"));

        assert!(SkillFilter::parse("").unwrap().allows("anything"));
        assert!(SkillFilter::parse("[").is_err());
    }

    #[test]
    fn uri_ownership_prefers_innermost_skill() {
        let v = Visible {
            roots: vec![
                Root {
                    uri: "skill://a".into(),
                    visible: true,
                },
                Root {
                    uri: "skill://a/b".into(),
                    visible: false,
                },
            ],
            skills: vec![],
        };
        assert!(v.allows_uri("skill://a"));
        assert!(v.allows_uri("skill://a/SKILL.md"));
        assert!(!v.allows_uri("skill://a/b/SKILL.md"));
        assert!(!v.allows_uri("skill://ab/SKILL.md"));
        assert!(!v.allows_uri("skill://other"));
    }
}

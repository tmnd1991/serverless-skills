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

pub const PARAM: &str = "skills";

#[derive(Debug)]
pub struct SkillFilter {
    include: Option<GlobSet>,
    exclude: GlobSet,
}

impl SkillFilter {
    /// Parse a pattern list such as `git-*,aws-*,!aws-legacy`.
    pub fn parse(spec: &str) -> Result<Self, globset::Error> {
        let (mut include, mut exclude) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        let mut any_include = false;
        for pat in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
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
    pub fn from_parts(parts: &Parts) -> Result<Option<Self>, ErrorData> {
        let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(&parts.uri) else {
            return Err(ErrorData::invalid_params("malformed query string", None));
        };
        query
            .get(PARAM)
            .map(|spec| Self::parse(spec))
            .transpose()
            .map_err(|e| ErrorData::invalid_params(format!("invalid `{PARAM}` filter: {e}"), None))
    }

    pub fn allows(&self, name: &str) -> bool {
        self.include.as_ref().is_none_or(|i| i.is_match(name)) && !self.exclude.is_match(name)
    }
}

/// The skills a request may see, and which resource URIs belong to them.
pub struct Visible {
    /// Every skill's root URI (`skill://dir`), paired with its visibility.
    roots: Vec<(String, bool)>,
    pub skills: Vec<Skill>,
}

impl Visible {
    pub fn new(all: Vec<Skill>, filter: Option<&SkillFilter>) -> Self {
        let mut roots = Vec::with_capacity(all.len());
        let mut skills = Vec::with_capacity(all.len());
        for skill in all {
            let visible = filter.is_none_or(|f| f.allows(&skill.frontmatter.name));
            let root = skill.uri.strip_suffix("/SKILL.md").unwrap_or(&skill.uri);
            roots.push((root.to_owned(), visible));
            if visible {
                skills.push(skill);
            }
        }
        Self { roots, skills }
    }

    /// Whether `uri` lies in a visible skill. With nested skills the
    /// innermost (longest) root owns the URI.
    pub fn allows_uri(&self, uri: &str) -> bool {
        self.roots
            .iter()
            .filter(|(root, _)| {
                uri.strip_prefix(root.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .max_by_key(|(root, _)| root.len())
            .is_some_and(|(_, visible)| *visible)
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
            roots: vec![("skill://a".into(), true), ("skill://a/b".into(), false)],
            skills: vec![],
        };
        assert!(v.allows_uri("skill://a"));
        assert!(v.allows_uri("skill://a/SKILL.md"));
        assert!(!v.allows_uri("skill://a/b/SKILL.md"));
        assert!(!v.allows_uri("skill://ab/SKILL.md"));
        assert!(!v.allows_uri("skill://other"));
    }
}

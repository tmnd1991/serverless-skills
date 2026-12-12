//! Comparison keys for skill and skillset names.
//!
//! Two names that differ only by Unicode form or case are the same skill:
//! clients unpack a bundle to `.tmp-skills/skills/<name>`, and on a
//! case-insensitive file system those would overwrite each other. The key is
//! used for comparison only. Messages print the original spelling.

use percent_encoding::percent_decode_str;
use unicode_normalization::UnicodeNormalization;

/// Characters that make a skillset name unselectable by `skills=@<name>`:
/// the token separator, the exclusion and selector markers, and glob syntax.
const SELECTOR_UNSAFE: &[char] = &[',', '!', '@', '*', '?', '[', ']', '{', '}', '\\'];

/// Whether `skills=@<name>` can select a skill set called `name` exactly.
pub(crate) fn is_selectable(name: &str) -> bool {
    !name.contains(|c: char| c.is_whitespace() || SELECTOR_UNSAFE.contains(&c))
}

/// A name in comparison form: NFKC, then lowercase.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct NameKey(String);

impl NameKey {
    /// The key of a skill or skillset name.
    pub(crate) fn new(name: &str) -> Self {
        Self(name.nfkc().collect::<String>().to_lowercase())
    }

    /// The key of a skill root URI such as `skill://a/b`: percent-decoded,
    /// without the scheme, then like [`NameKey::new`].
    pub(crate) fn of_uri(uri: &str) -> Self {
        let path = uri.strip_prefix("skill://").unwrap_or(uri);
        let decoded = percent_decode_str(path).decode_utf8_lossy();
        Self::new(&decoded)
    }

    /// The keys of every proper path ancestor of `self`, nearest first.
    pub(crate) fn ancestors(&self) -> impl Iterator<Item = Self> + '_ {
        let mut rest = self.0.as_str();
        std::iter::from_fn(move || {
            let (parent, _) = rest.rsplit_once('/')?;
            rest = parent;
            Some(Self(parent.to_owned()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_and_unicode_form_do_not_matter() {
        assert_eq!(NameKey::new("Git-Commit"), NameKey::new("git-commit"));
        // U+FB01 is the "fi" ligature; NFKC turns it into "fi".
        assert_eq!(NameKey::new("\u{FB01}le"), NameKey::new("file"));
        assert_ne!(NameKey::new("git-commit"), NameKey::new("git-commit "));
    }

    #[test]
    fn uri_keys_decode_and_drop_the_scheme() {
        assert_eq!(NameKey::of_uri("skill://a/B%20c"), NameKey::new("a/b c"));
    }

    #[test]
    fn ancestors_are_whole_path_segments() {
        let keys: Vec<_> = NameKey::of_uri("skill://a/b/c").ancestors().collect();
        assert_eq!(keys, [NameKey::new("a/b"), NameKey::new("a")]);
    }
}

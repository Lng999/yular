//! Path globs in rules: `*`, `**` and `?`.
//!
//! A pattern is split in two: the **base**, its leading names without
//! wildcards, which is an ordinary path and is resolved through the file
//! system like every requested path; and the **rest**, matched name by name
//! against what lies beneath the base. Resolving the base is what makes
//! `/tmp/x/**` match on macOS, where `/tmp` is a link to `/private/tmp`, and
//! a rule about `secrets/**` hold when `secrets` is a link.
//!
//! The matcher is written here rather than taken from a glob crate because
//! it works on [`PathKey`] names, so that it shares one notion of case,
//! separators and Windows prefixes with everything else in the engine.

use std::path::{Component, Path, PathBuf};

use crate::path::{Case, Located, PathKey, locate};

/// Characters that other glob dialects give a meaning this one does not
/// support. They are rejected rather than taken literally, so that a rule
/// written for another dialect fails loudly instead of matching nothing.
const UNSUPPORTED: &[char] = &['[', ']', '{', '}'];

/// One name of a pattern after the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    /// `**`: any number of names, including none.
    AnyDepth,
    /// One name, possibly with `*` (any characters) and `?` (one character).
    Name(String),
}

/// A compiled path pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathPattern {
    /// The absolute path before the first wildcard, not yet resolved.
    base: PathBuf,
    /// The names after it.
    rest: Vec<Segment>,
}

/// Whether a rule restricts or permits; see [`Case`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Deny and ask rules, protected paths, secret file names: match the
    /// path however it is read, ignoring case where the platform does.
    Restriction,
    /// Allow rules and grants: match only where the path really leads,
    /// with exact case.
    Permission,
}

impl PathPattern {
    /// Compiles a pattern. Relative patterns are relative to
    /// `project_root`; `~/` stands for `home`.
    pub(crate) fn parse(
        text: &str,
        project_root: &Path,
        home: Option<&Path>,
    ) -> Result<PathPattern, String> {
        if text.trim().is_empty() {
            return Err("the path pattern is empty".to_owned());
        }
        if let Some(bad) = text.chars().find(|c| UNSUPPORTED.contains(c)) {
            return Err(format!(
                "the path pattern `{text}` contains `{bad}`; only `*`, `**` and `?` are supported"
            ));
        }
        let home_relative =
            text == "~" || text.starts_with("~/") || (cfg!(windows) && text.starts_with("~\\"));
        let (mut base, rest_text) = if home_relative {
            let home = home.ok_or_else(|| {
                format!("the path pattern `{text}` starts with `~`, but there is no home directory")
            })?;
            (home.to_path_buf(), text.get(2..).unwrap_or(""))
        } else if text.starts_with('~') {
            return Err(format!(
                "the path pattern `{text}` starts with `~`; only `~/` (your own home directory) is supported"
            ));
        } else if Path::new(text).is_absolute() {
            (PathBuf::new(), text)
        } else {
            (project_root.to_path_buf(), text)
        };
        let anchored = !base.as_os_str().is_empty();
        let mut rest = Vec::new();
        for component in Path::new(rest_text).components() {
            match component {
                Component::Prefix(_) | Component::RootDir if !anchored => {
                    base.push(component.as_os_str());
                }
                Component::Prefix(_) | Component::RootDir => {
                    return Err(format!(
                        "the path pattern `{text}` is neither relative nor absolute"
                    ));
                }
                Component::CurDir => {}
                Component::ParentDir if rest.is_empty() => base.push(".."),
                Component::ParentDir => {
                    return Err(format!(
                        "the path pattern `{text}` has `..` after a wildcard"
                    ));
                }
                Component::Normal(name) => {
                    // The pattern is a `str`, so every part of it is too.
                    let name = name.to_str().unwrap_or_default();
                    let wild = name.contains(['*', '?']);
                    if rest.is_empty() && !wild {
                        base.push(name);
                    } else if name == "**" {
                        rest.push(Segment::AnyDepth);
                    } else if name.contains("**") {
                        return Err(format!(
                            "the path pattern `{text}` has `**` inside a name; `**` must be a whole path component"
                        ));
                    } else {
                        rest.push(Segment::Name(name.to_owned()));
                    }
                }
            }
        }
        Ok(PathPattern { base, rest })
    }

    /// The path before the first wildcard, not yet resolved.
    pub(crate) fn base(&self) -> &Path {
        &self.base
    }

    /// The part after the base.
    pub(crate) fn rest(&self) -> &[Segment] {
        &self.rest
    }

    /// Whether `path` matches, for a rule with this purpose.
    pub(crate) fn matches(&self, path: &Located, purpose: Purpose) -> bool {
        // The base is resolved now rather than when the rule was loaded:
        // the model may create or replace links in the meantime.
        let base = locate(&self.base);
        match purpose {
            Purpose::Permission => match &base {
                Ok(base) => {
                    self.matches_key(&path.resolved, &base.resolved, Case::Sensitive, purpose)
                }
                Err(_) => false,
            },
            Purpose::Restriction => {
                let mut bases: Vec<PathKey> = Vec::with_capacity(2);
                match base {
                    Ok(base) => {
                        bases.push(base.resolved);
                        bases.push(base.lexical);
                    }
                    // A base that cannot be resolved is still compared as
                    // written, so a broken link cannot switch a rule off.
                    Err(_) => bases.extend(PathKey::from_path(&self.base)),
                }
                let case = Case::for_restrictions();
                path.keys().iter().any(|key| {
                    bases
                        .iter()
                        .any(|base| self.matches_key(key, base, case, purpose))
                })
            }
        }
    }

    /// Whether `key` lies under `base` and the names below match the rest.
    ///
    /// A restriction without wildcards also covers what lies beneath its
    /// path: denying `secrets` should deny the files in it, and matching
    /// too much is the safe mistake for a restriction. A permission without
    /// wildcards covers exactly its path.
    fn matches_key(&self, key: &PathKey, base: &PathKey, case: Case, purpose: Purpose) -> bool {
        if !key.starts_with(base, case) {
            return false;
        }
        if self.rest.is_empty() && purpose == Purpose::Restriction {
            return true;
        }
        match_segments(&self.rest, &key.names()[base.names().len()..], case)
    }
}

/// Matches pattern segments against path names.
fn match_segments(segments: &[Segment], names: &[String], case: Case) -> bool {
    match segments.split_first() {
        None => names.is_empty(),
        Some((Segment::AnyDepth, tail)) => {
            (0..=names.len()).any(|skip| match_segments(tail, &names[skip..], case))
        }
        Some((Segment::Name(pattern), tail)) => match names.split_first() {
            Some((name, names)) => {
                match_name(pattern, name, case) && match_segments(tail, names, case)
            }
            None => false,
        },
    }
}

/// Matches one name against a pattern with `*` and `?`.
///
/// `*` also matches a leading dot: a rule about `*.key` should cover
/// `.key` too, and a restriction that silently skipped hidden files would
/// be a trap.
pub(crate) fn match_name(pattern: &str, name: &str, case: Case) -> bool {
    let pattern: Vec<char> = case.fold(pattern).chars().collect();
    let name: Vec<char> = case.fold(name).chars().collect();
    // The usual linear wildcard match: on a mismatch, go back to the last
    // `*` and let it swallow one more character.
    let (mut p, mut n) = (0, 0);
    let mut last_star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == '*' {
            last_star = Some((p, n));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((star, swallowed)) = last_star {
            p = star + 1;
            n = swallowed + 1;
            last_star = Some((star, swallowed + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_stars_and_question_marks() {
        let case = Case::Sensitive;
        assert!(match_name("*.rs", "main.rs", case));
        assert!(match_name("*.rs", ".rs", case));
        assert!(!match_name("*.rs", "main.rsx", case));
        assert!(match_name("a?c", "abc", case));
        assert!(!match_name("a?c", "ac", case));
        assert!(match_name("*", "", case));
        assert!(match_name("*a*b*", "xxaxxbxx", case));
        assert!(!match_name("*a*b*", "xxbxxaxx", case));
        assert!(match_name("id_rsa*", "id_rsa.pub", case));
        assert!(!match_name("A.rs", "a.rs", case));
        assert!(match_name("A.rs", "a.rs", Case::Insensitive));
    }

    #[test]
    fn unsupported_syntax_is_rejected() {
        let root = Path::new("/project");
        for text in [
            "src/[ab].rs",
            "src/{a,b}.rs",
            "",
            "  ",
            "~other/x",
            "a/**b/c",
            "a/*/../b",
        ] {
            assert!(PathPattern::parse(text, root, None).is_err(), "{text}");
        }
        assert!(PathPattern::parse("~/x", root, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn patterns_split_into_base_and_rest() {
        let root = Path::new("/project");
        let pattern = PathPattern::parse("migrations/**/*.sql", root, None).unwrap();
        assert_eq!(pattern.base(), Path::new("/project/migrations"));
        assert_eq!(
            pattern.rest(),
            [Segment::AnyDepth, Segment::Name("*.sql".to_owned())]
        );
        let pattern = PathPattern::parse("/etc/passwd", root, None).unwrap();
        assert_eq!(pattern.base(), Path::new("/etc/passwd"));
        assert!(pattern.rest().is_empty());
        let pattern = PathPattern::parse("~/.ssh/*", root, Some(Path::new("/home/me"))).unwrap();
        assert_eq!(pattern.base(), Path::new("/home/me/.ssh"));
    }
}

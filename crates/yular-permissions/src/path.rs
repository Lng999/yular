//! Turning paths into something that can be compared safely.
//!
//! Two steps happen before any path is compared with another:
//!
//! 1. [`locate`] resolves the path through the file system: every symbolic
//!    link on the way is followed (also a dangling one, because writing
//!    through it creates its target), `..` is applied after the links before
//!    it, and the part that does not exist yet is appended as written. The
//!    result is where a read or write would really end up.
//! 2. [`PathKey`] splits a path into its root and a list of names, so that
//!    comparisons work component by component (never by string prefix, so
//!    `/a/project-evil` is not inside `/a/project`) and ignore trailing
//!    separators, `\\?\` prefixes, the case of drive letters and the
//!    direction of slashes on Windows.
//!
//! How letter case is compared is decided by [`Case`]: see its documentation.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// How many symbolic links resolving one path may pass through. Linux gives
/// up after 40 as well; more than that is a loop or an attack.
const MAX_LINKS: u32 = 40;

/// How letter case is compared when matching paths.
///
/// The rule is chosen so that case can never be used to escape a restriction
/// and never widens a permission:
///
/// - **Restrictions** (protected paths, deny and ask rules, secret-looking
///   file names) compare case-insensitively on macOS and Windows, whose
///   file systems ignore case by default: `/Project/.ENV` is the same file
///   as `/project/.env` there. On other systems they compare exactly.
/// - **Permissions** (allow rules, grants, "inside the project root")
///   always compare exactly. On a case-insensitive file system this can
///   only mean that a path spelled with different case than the existing
///   file is asked about once more. Resolution already replaces the
///   spelling of every existing component with the one on disk where the
///   operating system reports it (it always does on Windows).
///
/// On a case-sensitive volume on macOS (rare, but possible) restrictions
/// therefore also cover paths that differ only in case, which errs on the
/// safe side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Case {
    /// `A` and `a` are different.
    Sensitive,
    /// `A` and `a` are the same.
    Insensitive,
}

impl Case {
    /// The case rule for restrictions on this platform.
    pub(crate) fn for_restrictions() -> Case {
        if cfg!(any(windows, target_os = "macos")) {
            Case::Insensitive
        } else {
            Case::Sensitive
        }
    }

    /// Whether two file names are the same under this rule.
    pub(crate) fn same(self, a: &str, b: &str) -> bool {
        match self {
            Case::Sensitive => a == b,
            Case::Insensitive => a == b || a.to_lowercase() == b.to_lowercase(),
        }
    }

    /// A name prepared for comparison under this rule.
    pub(crate) fn fold(self, name: &str) -> String {
        match self {
            Case::Sensitive => name.to_owned(),
            Case::Insensitive => name.to_lowercase(),
        }
    }
}

/// An absolute path split into a root and names, for comparisons.
///
/// `.` and empty components are dropped and `..` removes the name before
/// it, purely as text. That is only correct for a path that was resolved
/// first (see [`locate`]); for an unresolved path it gives the "lexical"
/// reading, which restrictions also check so that they catch a path either
/// way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathKey {
    /// `/` on Unix; on Windows a lower-case drive (`c:`), a UNC share
    /// (`\\server\share`) or another volume name.
    root: String,
    /// The names below the root, in order.
    names: Vec<String>,
}

impl PathKey {
    /// The key of an absolute path on this platform, or `None` if the path
    /// is not absolute or not valid Unicode.
    pub(crate) fn from_path(path: &Path) -> Option<PathKey> {
        let text = path.to_str()?;
        if cfg!(windows) {
            PathKey::parse_windows(text)
        } else {
            PathKey::parse_unix(text)
        }
    }

    /// The key of an absolute Unix path. Only `/` separates names; a
    /// backslash is an ordinary character in a Unix file name.
    pub(crate) fn parse_unix(text: &str) -> Option<PathKey> {
        let rest = text.strip_prefix('/')?;
        let mut names = Vec::new();
        for name in rest.split('/') {
            push_name(&mut names, name);
        }
        Some(PathKey {
            root: "/".to_owned(),
            names,
        })
    }

    /// The key of an absolute Windows path.
    ///
    /// Written as plain string handling, not with `std::path`, so that the
    /// Windows rules can be tested on every platform. It accepts both
    /// separators, `C:\` and `c:/` alike, `\\?\C:\` and `\\.\C:\` (which
    /// name the same file as `C:\`), UNC shares in both the `\\server\share`
    /// and the `\\?\UNC\server\share` form, and it applies what Windows does
    /// to each name: trailing dots and spaces are dropped (`secret.env.`
    /// opens `secret.env`) and an alternate data stream suffix
    /// (`.env::$DATA`, `notes.txt:hidden`) refers to the file itself.
    pub(crate) fn parse_windows(text: &str) -> Option<PathKey> {
        let text = text.replace('/', "\\");
        let (root, rest) = split_windows_root(&text)?;
        let mut names = Vec::new();
        for name in rest.split('\\') {
            push_name(&mut names, windows_name(name));
        }
        Some(PathKey { root, names })
    }

    /// The names below the root.
    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    /// The last name, if the path is not a root.
    pub(crate) fn file_name(&self) -> Option<&str> {
        self.names.last().map(String::as_str)
    }

    /// Whether this path is `base` or lies beneath it, comparing whole
    /// names, never string prefixes.
    pub(crate) fn starts_with(&self, base: &PathKey, case: Case) -> bool {
        // Roots are already normalised (lower-case drive letters), and are
        // compared exactly: a different drive is a different place.
        self.root == base.root
            && self.names.len() >= base.names.len()
            && self
                .names
                .iter()
                .zip(&base.names)
                .all(|(name, base_name)| case.same(name, base_name))
    }

    /// Whether two keys name the same path.
    pub(crate) fn same_as(&self, other: &PathKey, case: Case) -> bool {
        self.names.len() == other.names.len() && self.starts_with(other, case)
    }
}

/// Adds one path component to `names`, applying `.` and `..` as text.
fn push_name(names: &mut Vec<String>, name: &str) {
    match name {
        "" | "." => {}
        // `..` at the root stays at the root, as the operating system does.
        ".." => {
            names.pop();
        }
        _ => names.push(name.to_owned()),
    }
}

/// What Windows makes of one name in a path.
fn windows_name(name: &str) -> &str {
    if name == "." || name == ".." {
        return name;
    }
    // `name:stream` and `name:stream:$DATA` are parts of the file `name`.
    let name = match name.find(':') {
        Some(colon) => &name[..colon],
        None => name,
    };
    // Win32 drops trailing dots and spaces. A name that consists only of
    // them disappears, like `.`.
    name.trim_end_matches(['.', ' '])
}

/// Splits a Windows path (with `\` separators only) into its normalised
/// root and the rest, or `None` if it is not absolute.
fn split_windows_root(text: &str) -> Option<(String, &str)> {
    // `\\?\` and `\\.\` turn off Win32 path parsing, but the path behind
    // them is the same file as without them.
    let device = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix(r"\\.\"));
    if let Some(rest) = device {
        if rest
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case(r"UNC\"))
        {
            return split_unc(&rest[4..]);
        }
        if let Some(split) = split_drive(rest, true) {
            return Some(split);
        }
        // Another device or volume (`\\?\Volume{...}\`): its first name is
        // the root.
        let (volume, rest) = rest.split_once('\\').unwrap_or((rest, ""));
        if volume.is_empty() {
            return None;
        }
        return Some((format!(r"\\?\{}", volume.to_lowercase()), rest));
    }
    if let Some(unc) = text.strip_prefix(r"\\") {
        return split_unc(unc);
    }
    split_drive(text, false)
}

/// Splits `C:\rest`. `C:rest` (relative to the current directory of drive
/// C) is not absolute, except after `\\?\`, where `C:` is the root itself.
fn split_drive(text: &str, verbatim: bool) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let root = text[..2].to_ascii_lowercase();
    match bytes.get(2) {
        Some(b'\\') => Some((root, &text[3..])),
        None if verbatim => Some((root, "")),
        _ => None,
    }
}

/// Splits `server\share\rest` (after the leading `\\`).
fn split_unc(text: &str) -> Option<(String, &str)> {
    let mut parts = text.splitn(3, '\\');
    let server = parts.next().filter(|part| !part.is_empty())?;
    let share = parts.next().filter(|part| !part.is_empty())?;
    let rest = parts.next().unwrap_or("");
    // Server and share names are case-insensitive on every system.
    Some((
        format!(r"\\{}\{}", server.to_lowercase(), share.to_lowercase()),
        rest,
    ))
}

/// Why a path cannot be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocateError {
    /// The path is relative; the engine cannot know what it is relative to.
    NotAbsolute,
    /// The path is not valid Unicode, or resolves to one that is not.
    NotUnicode,
    /// Resolving the path passed through too many symbolic links.
    TooManyLinks,
    /// A symbolic link on the way could not be read.
    UnreadableLink(PathBuf),
}

impl std::fmt::Display for LocateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LocateError::NotAbsolute => f.write_str("the path is not absolute"),
            LocateError::NotUnicode => f.write_str("the path is not valid Unicode"),
            LocateError::TooManyLinks => {
                f.write_str("the path passes through too many symbolic links")
            }
            LocateError::UnreadableLink(link) => {
                write!(f, "the symbolic link {} cannot be read", link.display())
            }
        }
    }
}

/// A path as the engine compares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located {
    /// Where the path really leads, with every symbolic link resolved.
    pub(crate) resolved_path: PathBuf,
    /// The key of `resolved_path`.
    pub(crate) resolved: PathKey,
    /// The key of the path as written, with `..` applied as text.
    pub(crate) lexical: PathKey,
}

impl Located {
    /// Both readings, for restrictions, which must catch a path whichever
    /// way it is read.
    pub(crate) fn keys(&self) -> [&PathKey; 2] {
        [&self.resolved, &self.lexical]
    }
}

/// Resolves an absolute path as far as the file system allows. See the
/// module documentation.
pub(crate) fn locate(path: &Path) -> Result<Located, LocateError> {
    if !path.is_absolute() {
        return Err(LocateError::NotAbsolute);
    }
    let lexical = PathKey::from_path(path).ok_or(LocateError::NotUnicode)?;
    let mut walker = Walker { links: 0 };
    let (mut resolved_path, pending) = walker.walk(path)?;
    for name in pending {
        resolved_path.push(name);
    }
    let resolved = PathKey::from_path(&resolved_path).ok_or(LocateError::NotUnicode)?;
    Ok(Located {
        resolved_path,
        resolved,
        lexical,
    })
}

/// Follows one path through the file system, counting symbolic links.
struct Walker {
    links: u32,
}

impl Walker {
    /// Returns the deepest existing directory or file the path reaches,
    /// with every link resolved, and the names below it that do not exist.
    ///
    /// Names are checked one at a time rather than canonicalising the
    /// longest existing ancestor in one call, because `..` can lead back
    /// out of a part that does not exist into one that does, and a link
    /// may wait there (`/project/new/../link/file`).
    fn walk(&mut self, path: &Path) -> Result<(PathBuf, Vec<OsString>), LocateError> {
        if !path.is_absolute() {
            return Err(LocateError::NotAbsolute);
        }
        let mut base = PathBuf::new();
        let mut pending: Vec<OsString> = Vec::new();
        for component in path.components() {
            match component {
                Component::Prefix(_) | Component::RootDir => base.push(component.as_os_str()),
                Component::CurDir => {}
                // `base` contains no links, so its parent is the real parent.
                // At the root, `pop` does nothing, like the system does.
                Component::ParentDir => {
                    if pending.pop().is_none() {
                        base.pop();
                    }
                }
                Component::Normal(name) => {
                    if !pending.is_empty() {
                        // Nothing can exist beneath a name that does not.
                        pending.push(name.to_owned());
                        continue;
                    }
                    let candidate = base.join(name);
                    match fs::symlink_metadata(&candidate) {
                        Err(_) => pending.push(name.to_owned()),
                        Ok(metadata) if metadata.file_type().is_symlink() => {
                            self.links += 1;
                            if self.links > MAX_LINKS {
                                return Err(LocateError::TooManyLinks);
                            }
                            let target = fs::read_link(&candidate)
                                .map_err(|_| LocateError::UnreadableLink(candidate.clone()))?;
                            // `join` replaces `base` if the target is
                            // absolute, and keeps the drive for a target like
                            // `\dir` on Windows, as the system does.
                            let (next_base, next_pending) = self.walk(&base.join(target))?;
                            base = next_base;
                            pending = next_pending;
                        }
                        Ok(_) => {
                            // Canonicalising an existing name gives its
                            // spelling on disk: the real case where the system
                            // reports it, and the long form of an 8.3 short
                            // name (`PROGRA~1`) on Windows.
                            base = fs::canonicalize(&candidate).unwrap_or(candidate);
                        }
                    }
                }
            }
        }
        Ok((base, pending))
    }
}

/// The text of a resolved path as a user would write it: without the `\\?\`
/// prefix Windows adds when canonicalising.
pub(crate) fn display_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if cfg!(windows) {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return Some(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return Some(rest.to_owned());
        }
    }
    Some(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(text: &str) -> PathKey {
        PathKey::parse_unix(text).unwrap()
    }

    fn windows(text: &str) -> PathKey {
        PathKey::parse_windows(text).unwrap()
    }

    #[test]
    fn unix_keys_ignore_trailing_and_repeated_separators() {
        assert_eq!(unix("/a/b/"), unix("/a/b"));
        assert_eq!(unix("/a//b/./"), unix("/a/b"));
        assert_eq!(unix("/a/b/../c"), unix("/a/c"));
        assert_eq!(unix("/../../a"), unix("/a"));
        assert_eq!(PathKey::parse_unix("a/b"), None);
    }

    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_inside() {
        let root = unix("/a/project");
        assert!(!unix("/a/project-evil/x").starts_with(&root, Case::Sensitive));
        assert!(!unix("/a/projectx").starts_with(&root, Case::Insensitive));
        assert!(unix("/a/project").starts_with(&root, Case::Sensitive));
        assert!(unix("/a/project/x/y").starts_with(&root, Case::Sensitive));
        assert!(!unix("/a").starts_with(&root, Case::Sensitive));
    }

    #[test]
    fn case_is_compared_as_asked() {
        let root = unix("/a/Project");
        assert!(!unix("/a/project/x").starts_with(&root, Case::Sensitive));
        assert!(unix("/a/project/x").starts_with(&root, Case::Insensitive));
    }

    #[test]
    fn windows_drive_letters_and_separators_are_normalised() {
        let expected = windows(r"c:\Users\me\project");
        assert_eq!(windows(r"C:\Users\me\project"), expected);
        assert_eq!(windows("C:/Users/me/project/"), expected);
        assert_eq!(windows(r"C:\Users/me\.\project\"), expected);
        assert_eq!(windows(r"C:\Users\me\other\..\project"), expected);
    }

    #[test]
    fn windows_verbatim_and_device_prefixes_name_the_same_file() {
        let expected = windows(r"C:\Users\me\project");
        assert_eq!(windows(r"\\?\C:\Users\me\project"), expected);
        assert_eq!(windows(r"\\?\c:\Users\me\project\"), expected);
        assert_eq!(windows(r"\\.\C:\Users\me\project"), expected);
        assert_eq!(windows(r"\\?\C:"), windows(r"C:\"));
    }

    #[test]
    fn windows_unc_paths_have_their_share_as_root() {
        let expected = windows(r"\\Server\Share\dir\file");
        assert_eq!(windows(r"\\?\UNC\server\share\dir\file"), expected);
        assert_eq!(windows("//server/share/dir/file"), expected);
        // `..` cannot climb out of the share.
        assert_eq!(windows(r"\\server\share\..\..\dir\file"), expected);
        assert_ne!(windows(r"\\server\other\dir\file"), expected);
        assert_eq!(PathKey::parse_windows(r"\\server"), None);
    }

    #[test]
    fn windows_relative_forms_are_not_absolute() {
        assert_eq!(PathKey::parse_windows(r"C:relative\file"), None);
        assert_eq!(PathKey::parse_windows(r"\rooted\but\no\drive"), None);
        assert_eq!(PathKey::parse_windows(r"relative\file"), None);
        assert_eq!(PathKey::parse_windows("C:"), None);
    }

    #[test]
    fn windows_names_lose_trailing_dots_spaces_and_streams() {
        assert_eq!(windows(r"C:\p\.env."), windows(r"C:\p\.env"));
        assert_eq!(windows(r"C:\p\.env . ."), windows(r"C:\p\.env"));
        assert_eq!(windows(r"C:\p\.env::$DATA"), windows(r"C:\p\.env"));
        assert_eq!(
            windows(r"C:\p\notes.txt:hidden"),
            windows(r"C:\p\notes.txt")
        );
        assert_eq!(windows(r"C:\p\...\x"), windows(r"C:\p\x"));
    }

    #[test]
    fn different_drives_are_different_places() {
        assert!(!windows(r"D:\p\x").starts_with(&windows(r"C:\p"), Case::Insensitive));
        assert!(windows(r"c:\P\x").starts_with(&windows(r"C:\p"), Case::Insensitive));
        assert!(!windows(r"c:\P\x").starts_with(&windows(r"C:\p"), Case::Sensitive));
    }

    #[test]
    fn relative_paths_cannot_be_located() {
        assert_eq!(
            locate(Path::new("relative/file")),
            Err(LocateError::NotAbsolute)
        );
    }

    #[test]
    fn located_paths_resolve_dot_dot_and_missing_parts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        let located = locate(&root.join("src/../missing/new/../file.txt")).unwrap();
        let canonical_root = fs::canonicalize(&root).unwrap();
        assert_eq!(
            located.resolved_path,
            canonical_root.join("missing/file.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn located_paths_follow_links_after_dot_dot_out_of_a_missing_part() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let located = locate(&root.join("missing/../link/file")).unwrap();
        assert_eq!(
            located.resolved_path,
            fs::canonicalize(&outside).unwrap().join("file")
        );
    }

    #[cfg(unix)]
    #[test]
    fn dangling_links_resolve_to_their_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("not-yet/created");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let located = locate(&link).unwrap();
        assert_eq!(
            located.resolved_path,
            fs::canonicalize(dir.path())
                .unwrap()
                .join("not-yet/created")
        );
    }

    #[cfg(unix)]
    #[test]
    fn link_loops_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join("b"), dir.path().join("a")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("b")).unwrap();
        assert_eq!(
            locate(&dir.path().join("a/file")),
            Err(LocateError::TooManyLinks)
        );
    }
}

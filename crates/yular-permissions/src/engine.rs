//! The engine: loading rules, checking requests, offering and remembering
//! choices.

use std::path::{Path, PathBuf};

use crate::command;
use crate::grants;
use crate::path::{Case, Located, PathKey, display_path, locate};
use crate::pattern::{PathPattern, Purpose, Segment, match_name};
use crate::rules::{self, Effect, LoadedRule, Rule, TargetMatch, ToolMatch};
use crate::{
    Access, EngineConfig, PermissionError, RememberOption, Request, Scope, Source, Verdict, Warning,
};

/// File names that look like they hold secrets. Reading them asks even
/// inside the project.
const SECRET_NAMES: &[&str] = &[".env", ".env.*", "*.pem", "*.key", "id_rsa*", "id_ed25519*"];

/// Characters that cannot appear in a path offered as a rule, because the
/// glob would read them as wildcards or reject them.
const GLOB_CHARACTERS: &[char] = &['*', '?', '[', ']', '{', '}'];

/// The permission engine. See the crate documentation for how it decides.
#[derive(Debug, Clone)]
pub struct Engine {
    /// The project root as configured (absolute, not resolved).
    project_root: PathBuf,
    /// The user's home directory, for `~/` in globs.
    home: Option<PathBuf>,
    /// Paths that may never be read or written: the configured ones plus
    /// the user's rules file and the grants file.
    protected: Vec<PathBuf>,
    /// The `--yes` flag.
    allow_all: bool,
    /// The repository's rules file; writing it always asks.
    project_rules_file: Option<PathBuf>,
    /// Where project-scope choices are written.
    grants_file: Option<PathBuf>,
    /// Deny and ask rules from the user's and the project's rules files.
    restrictions: Vec<LoadedRule>,
    /// Allow rules from the user's rules file.
    user_allows: Vec<LoadedRule>,
    /// Choices remembered for this session.
    session: Vec<LoadedRule>,
    /// Choices remembered for this project.
    grants: Vec<LoadedRule>,
}

impl Engine {
    /// Reads the rule files and the grants file.
    ///
    /// Missing files have no rules. Allow rules in the project's rules file
    /// are dropped with a [`Warning`]. Every other problem in a file is an
    /// error.
    pub fn load(config: EngineConfig) -> Result<(Engine, Vec<Warning>), PermissionError> {
        let EngineConfig {
            project_root,
            user_rules_file,
            project_rules_file,
            grants_file,
            protected_paths,
            allow_all,
        } = config;
        let named_paths = std::iter::once(("the project root", &project_root))
            .chain(
                protected_paths
                    .iter()
                    .map(|path| ("a protected path", path)),
            )
            .chain(
                user_rules_file
                    .iter()
                    .map(|path| ("the user's rules file", path)),
            )
            .chain(
                project_rules_file
                    .iter()
                    .map(|path| ("the project's rules file", path)),
            )
            .chain(grants_file.iter().map(|path| ("the grants file", path)));
        for (what, path) in named_paths {
            // A relative path would be checked against the current
            // directory, which is not what the caller meant.
            if !path.is_absolute() {
                return Err(PermissionError::InvalidConfig(format!(
                    "{what} must be an absolute path, not {}",
                    path.display()
                )));
            }
        }

        let home = dirs::home_dir();
        let mut protected = protected_paths;
        // The model must not be able to grant itself permissions by editing
        // the files that hold them.
        protected.extend(user_rules_file.iter().cloned());
        if let Some(file) = &grants_file {
            protected.push(file.clone());
            protected.push(grants::lock_path(file));
        }

        let mut warnings = Vec::new();
        let mut restrictions = Vec::new();
        let mut user_allows = Vec::new();
        if let Some(file) = &user_rules_file {
            for rule in rules::load(file, &project_root, home.as_deref())? {
                match rule.rule.effect {
                    Effect::Allow => user_allows.push(rule),
                    Effect::Ask | Effect::Deny => restrictions.push(rule),
                }
            }
        }
        if let Some(file) = &project_rules_file {
            for (index, rule) in rules::load(file, &project_root, home.as_deref())?
                .into_iter()
                .enumerate()
            {
                match rule.rule.effect {
                    Effect::Allow => warnings.push(Warning {
                        file: file.clone(),
                        message: format!(
                            "rule {} ({}) is ignored: a project's rules can only restrict, \
                             not allow; put allow rules in your own rules file",
                            index + 1,
                            rule.rule
                        ),
                    }),
                    Effect::Ask | Effect::Deny => restrictions.push(rule),
                }
            }
        }
        let grants = match &grants_file {
            Some(file) => match rules::read_text(file)? {
                Some(text) => parse_grants(file, &text, &project_root, home.as_deref())?,
                None => Vec::new(),
            },
            None => Vec::new(),
        };

        let engine = Engine {
            project_root,
            home,
            protected,
            allow_all,
            project_rules_file,
            grants_file,
            restrictions,
            user_allows,
            session: Vec::new(),
            grants,
        };
        Ok((engine, warnings))
    }

    /// Decides one tool call. See the crate documentation for the order.
    pub fn check(&self, request: &Request<'_>) -> Verdict {
        let located = match request.access {
            Access::Read { path } | Access::Write { path } => match locate(path) {
                Ok(located) => Some(located),
                Err(err) => {
                    return Verdict::Deny {
                        source: Source::Default,
                        reason: format!("cannot check {}: {err}", path.display()),
                    };
                }
            },
            Access::Execute { .. } | Access::Unknown => None,
        };
        let located = located.as_ref();

        // 1. Protected paths.
        if let Some(path) = located {
            if let Some(protected) = self.protected.iter().find(|p| is_within(path, p)) {
                return Verdict::Deny {
                    source: Source::Protected,
                    reason: format!(
                        "{} is inside {}, which yular never reads or writes",
                        path.resolved_path.display(),
                        protected.display()
                    ),
                };
            }
        }

        // 2. Deny rules.
        if let Some(rule) = self.restrictions.iter().find(|rule| {
            rule.rule.effect == Effect::Deny
                && matches(rule, request, located, Purpose::Restriction)
        }) {
            let file = rule.file.clone().unwrap_or_default();
            return Verdict::Deny {
                reason: format!("denied by a rule in {}: {}", file.display(), rule.rule),
                source: Source::RuleFile(file),
            };
        }

        // 3. `--yes`.
        if self.allow_all {
            return Verdict::Allow {
                source: Source::AllowAll,
            };
        }

        // 4. Ask rules. No options: remembering an allow would not stop
        // these questions, since ask rules beat allows.
        let asked_by_rule = self.restrictions.iter().any(|rule| {
            rule.rule.effect == Effect::Ask && matches(rule, request, located, Purpose::Restriction)
        });
        if asked_by_rule || self.writes_guarded_path(request, located) {
            return Verdict::Ask {
                options: Vec::new(),
            };
        }

        // 5. Allows.
        let permitted = |list: &[LoadedRule]| {
            list.iter()
                .find(|rule| matches(rule, request, located, Purpose::Permission))
                .cloned()
        };
        if permitted(&self.session).is_some() {
            return Verdict::Allow {
                source: Source::Session,
            };
        }
        if permitted(&self.grants).is_some() {
            return Verdict::Allow {
                source: Source::ProjectGrant,
            };
        }
        if let Some(rule) = permitted(&self.user_allows) {
            return Verdict::Allow {
                source: Source::RuleFile(rule.file.unwrap_or_default()),
            };
        }

        // 6. Defaults.
        if let (Access::Read { .. }, Some(path)) = (request.access, located) {
            if self.is_in_project(path) && !looks_secret(path) {
                return Verdict::Allow {
                    source: Source::Default,
                };
            }
        }
        Verdict::Ask {
            options: self.options(request, located),
        }
    }

    /// Remembers a choice the user made from an [`Verdict::Ask`].
    ///
    /// A [`Scope::Session`] choice lasts as long as this value. A
    /// [`Scope::Project`] choice is also added to the grants file, safely
    /// even when other yular processes do the same at the same moment.
    ///
    /// Only rules as narrow as the ones the engine offers are accepted: an
    /// allow for one named tool and one exact command, a prefix of at least
    /// two plain words, one path, the files directly in one directory (for
    /// this session only), or every file under the project root. Anything
    /// touching a protected path, and anything broader, is rejected.
    pub fn remember(&mut self, option: &RememberOption) -> Result<(), PermissionError> {
        let loaded = self
            .validate(&option.rule, option.scope)
            .map_err(PermissionError::Rejected)?;
        match option.scope {
            Scope::Session => {
                if !self.session.iter().any(|rule| rule.rule == loaded.rule) {
                    self.session.push(loaded);
                }
            }
            Scope::Project => {
                // `validate` has made sure there is a grants file.
                let Some(file) = self.grants_file.clone() else {
                    return Err(PermissionError::Rejected(
                        "there is no grants file for this project".to_owned(),
                    ));
                };
                let (root, home) = (&self.project_root, self.home.as_deref());
                grants::append(&file, &loaded.rule, |text| {
                    let rules = parse_grants(&file, text, root, home)?;
                    Ok(rules.into_iter().map(|rule| rule.rule).collect())
                })?;
                if !self.grants.iter().any(|rule| rule.rule == loaded.rule) {
                    self.grants.push(LoadedRule {
                        file: Some(file),
                        ..loaded
                    });
                }
            }
        }
        Ok(())
    }

    /// Whether a path is inside the project root, for permissions.
    fn is_in_project(&self, path: &Located) -> bool {
        locate(&self.project_root)
            .is_ok_and(|root| path.resolved.starts_with(&root.resolved, Case::Sensitive))
    }

    /// Whether a request writes the project's rules file or the project's
    /// `.git` directory, which always ask.
    ///
    /// The rules file holds the repository's restrictions. `.git` holds
    /// hooks and configuration (`core.fsmonitor`, `core.pager`) that make
    /// even `git status` run any program, so a write there combined with an
    /// allowed git command would amount to running arbitrary code.
    fn writes_guarded_path(&self, request: &Request<'_>, path: Option<&Located>) -> bool {
        let (Access::Write { .. }, Some(path)) = (request.access, path) else {
            return false;
        };
        is_within(path, &self.project_root.join(".git"))
            || self
                .project_rules_file
                .as_deref()
                .is_some_and(|file| is_within(path, file))
    }

    /// Whether a protected path lies inside `dir`, or `dir` inside one.
    fn overlaps_protected(&self, dir: &Located) -> bool {
        self.protected.iter().any(|protected| {
            is_within(dir, protected)
                || match locate(protected) {
                    Ok(protected) => is_within(&protected, &dir.resolved_path),
                    // A protected path that cannot be resolved might be
                    // anywhere; refuse rather than guess.
                    Err(_) => true,
                }
        })
    }

    /// The choices offered when a request falls through to the defaults.
    ///
    /// Each candidate is checked by the same validation as
    /// [`Engine::remember`] and must allow the request it is offered for, so
    /// the engine never offers something it would refuse or that would not
    /// help.
    fn options(&self, request: &Request<'_>, path: Option<&Located>) -> Vec<RememberOption> {
        let tool = request.tool;
        let mut candidates: Vec<(&str, String, Scope, TargetMatch)> = Vec::new();
        match (request.access, path) {
            (Access::Execute { command }, _) => {
                let command = command::trim(command);
                if !command.is_empty() {
                    let exact = TargetMatch::Command(command.to_owned());
                    candidates.push((
                        "command-session",
                        "Allow this exact command for this session".to_owned(),
                        Scope::Session,
                        exact.clone(),
                    ));
                    candidates.push((
                        "command-project",
                        "Always allow this exact command in this project".to_owned(),
                        Scope::Project,
                        exact,
                    ));
                    if let Some(prefix) = command::offered_prefix(command) {
                        candidates.push((
                            "command-prefix-project",
                            format!(
                                "Always allow commands starting with `{prefix}` in this project"
                            ),
                            Scope::Project,
                            TargetMatch::CommandPrefix(prefix),
                        ));
                    }
                }
            }
            (Access::Write { .. }, Some(path)) => {
                if let Some(file) = literal(&path.resolved_path) {
                    candidates.push((
                        "file-session",
                        format!("Allow `{tool}` on this file for this session"),
                        Scope::Session,
                        TargetMatch::Path(file),
                    ));
                }
                if self.is_in_project(path) {
                    candidates.push((
                        "project-files-session",
                        format!("Allow `{tool}` on any file in this project for this session"),
                        Scope::Session,
                        TargetMatch::Path("**".to_owned()),
                    ));
                    candidates.push((
                        "project-files-project",
                        format!("Always allow `{tool}` on any file in this project"),
                        Scope::Project,
                        TargetMatch::Path("**".to_owned()),
                    ));
                }
            }
            (Access::Read { .. }, Some(path)) => {
                if let Some(file) = literal(&path.resolved_path) {
                    candidates.push((
                        "file-session",
                        format!("Allow `{tool}` on this file for this session"),
                        Scope::Session,
                        TargetMatch::Path(file),
                    ));
                }
                // Allowing a whole directory because one secret-looking file
                // in it was asked about would also allow its neighbours,
                // which are likely secrets too.
                if !looks_secret(path) {
                    if let Some(dir) = path.resolved_path.parent().and_then(directory_files) {
                        candidates.push((
                            "directory-session",
                            format!(
                                "Allow `{tool}` on any file in this directory for this session"
                            ),
                            Scope::Session,
                            TargetMatch::Path(dir),
                        ));
                    }
                }
            }
            _ => {}
        }
        candidates
            .into_iter()
            .filter_map(|(id, label, scope, target)| {
                let rule = Rule {
                    effect: Effect::Allow,
                    tool: ToolMatch::Named(tool.to_owned()),
                    target,
                };
                let loaded = self.validate(&rule, scope).ok()?;
                matches(&loaded, request, path, Purpose::Permission).then(|| RememberOption {
                    id: id.to_owned(),
                    label,
                    scope,
                    rule,
                })
            })
            .collect()
    }

    /// Checks that a rule is one the engine could have offered, and
    /// compiles it. The error says why not.
    fn validate(&self, rule: &Rule, scope: Scope) -> Result<LoadedRule, String> {
        if scope == Scope::Project && self.grants_file.is_none() {
            return Err("there is no grants file for this project".to_owned());
        }
        if rule.effect != Effect::Allow {
            return Err("only allow rules can be remembered".to_owned());
        }
        if rule.tool == ToolMatch::Any {
            return Err("the rule must name one tool".to_owned());
        }
        let loaded = LoadedRule::new(rule.clone(), None, &self.project_root, self.home.as_deref())?;
        match (&rule.target, &loaded.pattern) {
            (TargetMatch::Any, _) => {
                Err("the rule must be limited to a command or a path".to_owned())
            }
            (TargetMatch::Command(_), _) => Ok(()),
            (TargetMatch::CommandPrefix(prefix), _) => {
                if command::is_safe_prefix(prefix) {
                    Ok(())
                } else {
                    Err(format!(
                        "the command prefix `{prefix}` is too broad: it must be at least two \
                         plain words separated by single spaces, none of them an option"
                    ))
                }
            }
            (TargetMatch::Path(_), Some(pattern)) => self.validate_pattern(pattern, scope),
            (TargetMatch::Path(_), None) => Err("the path pattern was not compiled".to_owned()),
        }?;
        Ok(loaded)
    }

    /// Checks that a path pattern is one file, the files directly in one
    /// directory, or the whole project, and touches no protected path.
    fn validate_pattern(&self, pattern: &PathPattern, scope: Scope) -> Result<(), String> {
        let base = locate(pattern.base()).map_err(|err| err.to_string())?;
        let root = locate(&self.project_root).map_err(|err| err.to_string())?;
        match pattern.rest() {
            [] => {
                if self
                    .protected
                    .iter()
                    .any(|protected| is_within(&base, protected))
                {
                    return Err("the path is protected".to_owned());
                }
                if scope == Scope::Project && !self.is_in_project(&base) {
                    return Err(
                        "only paths inside the project can be allowed for the project".to_owned(),
                    );
                }
                Ok(())
            }
            [Segment::Name(name)] if name == "*" => {
                if scope == Scope::Project {
                    return Err("a directory can only be allowed for this session".to_owned());
                }
                if base.resolved.names().is_empty() {
                    return Err("the root directory is too broad".to_owned());
                }
                let home = self.home.as_deref().and_then(|home| locate(home).ok());
                if home.is_some_and(|home| base.resolved.same_as(&home.resolved, Case::Sensitive)) {
                    return Err("the home directory is too broad".to_owned());
                }
                if self.overlaps_protected(&base) {
                    return Err("the directory contains a protected path".to_owned());
                }
                Ok(())
            }
            [Segment::AnyDepth] => {
                if !base.resolved.same_as(&root.resolved, Case::Sensitive) {
                    return Err("`**` can only be allowed from the project root".to_owned());
                }
                if self.overlaps_protected(&base) {
                    return Err("the project contains a protected path".to_owned());
                }
                Ok(())
            }
            _ => Err(
                "the path pattern is broader than one file, one directory's files \
                      or the project"
                    .to_owned(),
            ),
        }
    }
}

/// Parses the grants file, which may only contain allow rules.
fn parse_grants(
    file: &Path,
    text: &str,
    project_root: &Path,
    home: Option<&Path>,
) -> Result<Vec<LoadedRule>, PermissionError> {
    let rules = rules::parse(file, text, project_root, home)?;
    if let Some(index) = rules
        .iter()
        .position(|rule| rule.rule.effect != Effect::Allow)
    {
        return Err(PermissionError::InvalidFile {
            path: file.to_path_buf(),
            message: format!(
                "rule {}: the grants file may only contain allow rules",
                index + 1
            ),
        });
    }
    Ok(rules)
}

/// Whether a rule matches a request.
fn matches(
    rule: &LoadedRule,
    request: &Request<'_>,
    path: Option<&Located>,
    purpose: Purpose,
) -> bool {
    if let ToolMatch::Named(name) = &rule.rule.tool {
        if name != request.tool {
            return false;
        }
    }
    match (&rule.rule.target, request.access) {
        (TargetMatch::Any, _) => true,
        (TargetMatch::Path(_), Access::Read { .. } | Access::Write { .. }) => {
            match (&rule.pattern, path) {
                (Some(pattern), Some(path)) => pattern.matches(path, purpose),
                _ => false,
            }
        }
        (TargetMatch::Command(text), Access::Execute { command }) => {
            command::matches_exact(text, command)
        }
        (TargetMatch::CommandPrefix(prefix), Access::Execute { command }) => {
            command::matches_prefix(prefix, command)
        }
        _ => false,
    }
}

/// Whether `path` is `dir` or lies beneath it, read as a restriction: either
/// reading of the path against either reading of `dir`, ignoring case where
/// the platform does.
fn is_within(path: &Located, dir: &Path) -> bool {
    let dirs: Vec<PathKey> = match locate(dir) {
        Ok(dir) => vec![dir.resolved, dir.lexical],
        // An unresolvable directory is still compared as written.
        Err(_) => PathKey::from_path(dir).into_iter().collect(),
    };
    let case = Case::for_restrictions();
    path.keys()
        .iter()
        .any(|key| dirs.iter().any(|dir| key.starts_with(dir, case)))
}

/// Whether a path's name, as written or as resolved, looks like a secret.
fn looks_secret(path: &Located) -> bool {
    let case = Case::for_restrictions();
    path.keys()
        .iter()
        .filter_map(|key| key.file_name())
        .any(|name| {
            SECRET_NAMES
                .iter()
                .any(|pattern| match_name(pattern, name, case))
        })
}

/// A resolved path as a glob matching exactly it, if it has no character a
/// glob would misread.
fn literal(path: &Path) -> Option<String> {
    display_path(path).filter(|text| !text.contains(GLOB_CHARACTERS))
}

/// A glob matching the files directly in `dir`.
fn directory_files(dir: &Path) -> Option<String> {
    let text = literal(dir)?;
    // A root (`/`, `C:\`) already ends with a separator.
    if text.ends_with(['/', '\\']) {
        Some(format!("{text}*"))
    } else {
        Some(format!("{text}/*"))
    }
}

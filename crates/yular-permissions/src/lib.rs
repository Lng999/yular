//! Decides, for each tool call, whether it may run, needs the user's
//! approval, or is refused.
//!
//! The core describes each tool call as a [`Request`]: the tool's name and
//! an [`Access`] (a read or write of a path, a shell command, or something
//! the core cannot describe). [`Engine::check`] answers with a [`Verdict`].
//! When the answer is "ask", the verdict carries the ways the user may choose
//! to stop being asked ([`RememberOption`]s); the front end shows them, and
//! passes the chosen one back to [`Engine::remember`].
//!
//! There is no sandbox yet, so this engine is the only thing between a model
//! that has been tricked (by malicious file content, for instance) and the
//! user's machine. It is built to be safe by default: anything it is unsure
//! about is asked about, and a repository can add restrictions but never
//! grant itself permissions.
//!
//! # Decision order
//!
//! The first tier that applies decides:
//!
//! 1. **Protected paths.** A read or write of a path inside any protected
//!    path is denied, always, even with `allow_all`. The user's rules file
//!    and the grants file (and its lock file) are protected automatically,
//!    so that the model cannot grant itself permissions by editing them.
//! 2. **Deny rules** from the user's rules file or the project's rules file.
//! 3. **`allow_all`** (the `--yes` flag) allows everything not denied above.
//! 4. **Ask rules** from the user's rules file or the project's rules file.
//!    They beat every allow below: a repository can require confirmation for
//!    something, and so can the user. Writing the project's rules file
//!    or anything in the project's `.git` directory always asks too, so
//!    that a broad grant ("any file in this project") does not let the
//!    model quietly loosen the repository's restrictions or plant a git hook
//!    or a `core.fsmonitor` setting that the next `git status` would run.
//! 5. **Allows:** what the user allowed for this session, what they allowed
//!    for this project (the grants file), and allow rules in the **user's**
//!    rules file.
//! 6. **Defaults:**
//!    - a read inside the project root is allowed, except for files whose
//!      name looks like a secret (`.env`, `.env.*`, `*.pem`, `*.key`,
//!      `id_rsa*`, `id_ed25519*`), which ask;
//!    - a read outside the project root asks;
//!    - every write, every command and every unknown access asks.
//!
//! **Allow rules in the project's rules file are ignored**, and
//! [`Engine::load`] returns a [`Warning`] naming the file and the rule. The
//! project's rules file is committed in the repository, and a repository must
//! not be able to grant itself permissions on the machine of whoever clones
//! it. What the user allows "for this project" goes to the grants file,
//! which the caller keeps outside the repository.
//!
//! A path that is not absolute, that is not valid Unicode, or whose symbolic
//! links cannot be resolved (a loop, an unreadable link) is denied: the
//! engine cannot tell where it leads.
//!
//! # Rule files
//!
//! The user's rules file, the project's rules file and the grants file are
//! TOML files with the same format: a list of `[[rule]]` tables.
//!
//! ```toml
//! [[rule]]
//! effect = "deny"              # "allow" | "ask" | "deny"
//! tool = "shell"               # a tool name; omit to match every tool
//! command_prefix = "git push"  # at most one of: command, command_prefix, path
//!
//! [[rule]]
//! effect = "ask"
//! path = "migrations/**"
//! ```
//!
//! - `effect` is required.
//! - `tool` is matched exactly against the tool's name (`read`, `write`,
//!   `edit`, `shell`, ...). Without it the rule applies to every tool.
//! - `command` matches a command that is exactly this string, ignoring
//!   whitespace around it. It matches compound commands too, as written.
//! - `command_prefix` matches a **simple** command that is this string or
//!   starts with it followed by a space or tab: `git push` matches
//!   `git push origin` but not `git pushx`, and not `git  push` (two
//!   spaces). A command is simple when it contains none of `;` `&` `|` `` ` ``
//!   `<` `>` `(` `)` `{` `}`, newline or carriage return: nothing that could
//!   run a second command, substitute one or redirect output in bash, sh or
//!   PowerShell. Quotes are not understood, so `echo "a;b"` is not simple.
//!   A prefix rule never matches a compound command, whatever its effect.
//! - `path` is a glob matched against reads and writes. It is relative to the
//!   project root unless it is absolute or starts with `~/` (your home
//!   directory). `*` matches any characters within one name (including a
//!   leading dot), `?` matches one character, and `**` as a whole name
//!   matches any number of names, including none: `src/**` matches `src`,
//!   `src/a` and `src/a/b`. A glob without wildcards matches exactly that
//!   path; in a deny or ask rule it also covers everything beneath it
//!   (`path = "secrets"` denies `secrets/key.txt`), while in an allow rule
//!   it covers exactly that path (write `dir/**` for more). Separate names
//!   with `/` (on Windows `\` works too). `[...]` and `{...}` are not
//!   supported and are an error rather than taken literally.
//! - A rule without `command`, `command_prefix` or `path` matches every
//!   access of its tools, including accesses the core cannot describe. A
//!   `path` rule never matches a command and a command rule never matches a
//!   path.
//!
//! A missing file has no rules. A file that cannot be parsed, has an unknown
//! key or value, a rule with two targets, an empty value or an unsupported
//! glob is an error naming the file and the problem, so that a typo in a deny
//! rule is never silently ignored. The grants file may contain only `allow`
//! rules.
//!
//! # How paths are compared
//!
//! Before any comparison, a path is resolved as far as the file system
//! allows: every symbolic link on the way is followed (also a dangling one,
//! since writing through it creates its target) and `..` is applied after
//! the links before it, so neither a link inside the project that points
//! outside it nor a `..` sequence can make an outside file look like an
//! inside one. The project root, protected paths and the fixed part of each
//! glob are resolved the same way, each time they are used. Paths are
//! compared name by name, never as strings: `/a/project-evil` is not inside
//! `/a/project`. Trailing separators do not matter. On Windows drive letters
//! are compared without case, `\\?\C:\x` and `C:\x` are the same path, both
//! separators work, and the trailing dots, spaces and `:stream` suffixes that
//! Windows ignores in names are ignored too.
//!
//! Restrictions (protected paths, deny and ask rules, secret-looking names)
//! must catch a path however it is reached, so they are checked against both
//! the resolved path and the path as written, and they ignore letter case on
//! macOS and Windows, whose file systems usually do. Permissions (allow
//! rules, grants and "inside the project root") are checked only against the
//! resolved path and always compare case exactly, so that case can never
//! widen a permission; the worst a case difference can do is cause one more
//! question.
//!
//! # What this engine does not protect against
//!
//! - **What an allowed command does.** A command rule decides whether a
//!   command line may start; it cannot know what the program will do. An
//!   allowed program can do anything that program can do: `git -c
//!   core.pager=...` runs any command, `cargo build` runs build scripts,
//!   `find -exec` runs anything, and an allowed script can be edited. Only a
//!   sandbox (a later stage) can contain that.
//! - **Protected paths and path rules for commands.** A command is a string,
//!   not a list of paths: `shell` running `cat` on a protected file is not
//!   caught by the protected-path check or by `path` rules. Commands ask by
//!   default; closing this gap is the sandbox's job.
//! - **Deny rules written as prefixes are a convenience, not a security
//!   boundary.** `command_prefix = "git push"` with `effect = "deny"` does not
//!   stop `git  push`, `git -C . push`, `/usr/bin/git push`, an alias or a
//!   script that pushes, and (since prefix rules never match compound
//!   commands) not `git push; true` either; those still ask by default
//!   unless something allows them. Exact `command` rules are as narrow.
//! - **Writing files that an allowed command runs.** Permission to write
//!   project files together with an allowed command can amount to running
//!   any code: build scripts (`build.rs`), tests, package scripts, makefiles.
//!   Only the `.git` directory is guarded specially (see the decision order).
//! - **Changes between the check and the call.** The engine resolves links
//!   when it checks; a process started earlier (by an allowed command) could
//!   replace a file with a link before the tool opens it. Hard links are not
//!   detected either.
//! - **Unicode normalisation.** macOS treats differently normalised spellings
//!   of a name (`é` as one or two code points) as the same file; the engine
//!   compares them as different, so a restriction on one spelling does not
//!   cover the other.
//! - **Network access**, and anything the core does not route through
//!   [`Engine::check`].

use std::fmt;
use std::io;
use std::path::PathBuf;

mod command;
mod engine;
mod grants;
mod path;
mod pattern;
mod rules;

pub use engine::Engine;
pub use rules::{Effect, Rule, TargetMatch, ToolMatch};

/// What a tool call is about to do, as the core describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Read a file. The path is absolute but not yet resolved.
    Read {
        /// The file.
        path: PathBuf,
    },
    /// Create, replace or change a file. The path is absolute but not yet
    /// resolved.
    Write {
        /// The file.
        path: PathBuf,
    },
    /// Run a shell command.
    Execute {
        /// The command line, as the shell will receive it.
        command: String,
    },
    /// Something the core cannot describe. Only rules without a target
    /// match it, and by default it asks without offering to remember.
    Unknown,
}

/// One tool call to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    /// The tool's name, as rules name it.
    pub tool: &'a str,
    /// What the call would do.
    pub access: &'a Access,
}

/// Where an allow or deny came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A protected path.
    Protected,
    /// A rule in this file.
    RuleFile(PathBuf),
    /// The `allow_all` setting (`--yes`).
    AllowAll,
    /// A choice the user made earlier in this session.
    Session,
    /// A choice the user made for this project, from the grants file.
    ProjectGrant,
    /// The built-in defaults.
    Default,
}

/// The engine's answer for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Run the call.
    Allow {
        /// Why.
        source: Source,
    },
    /// Refuse the call.
    Deny {
        /// Why.
        source: Source,
        /// An explanation in English, shown to the user and to the model.
        reason: String,
    },
    /// Ask the user.
    Ask {
        /// The ways the user may choose to stop being asked, in the order to
        /// show them. May be empty: then the only choices are yes and no,
        /// for this call.
        options: Vec<RememberOption>,
    },
}

/// One way the user may choose to stop being asked, offered with
/// [`Verdict::Ask`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RememberOption {
    /// A stable identifier, for front ends and tests: one of
    /// `command-session`, `command-project`, `command-prefix-project`,
    /// `file-session`, `project-files-session`, `project-files-project` and
    /// `directory-session`.
    pub id: String,
    /// A short description in English, such as "Always allow commands
    /// starting with `cargo test` in this project".
    pub label: String,
    /// How long the choice lasts.
    pub scope: Scope,
    /// The rule [`Engine::remember`] adds.
    pub rule: Rule,
}

/// How long a remembered choice lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Until this [`Engine`] is dropped.
    Session,
    /// In this project from now on: written to the grants file.
    Project,
}

/// Where the engine finds its rules and what it protects.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineConfig {
    /// The project being worked on, as an absolute path. Relative globs are
    /// relative to it, and reads inside it are allowed by default.
    pub project_root: PathBuf,
    /// The user's own rules, outside any repository.
    pub user_rules_file: Option<PathBuf>,
    /// Rules committed in the repository being worked on. Their allow rules
    /// are ignored.
    pub project_rules_file: Option<PathBuf>,
    /// Where "always for this project" answers are kept. It must be outside
    /// the repository, or a repository could ship its own grants. Without
    /// it, no project-scope options are offered.
    pub grants_file: Option<PathBuf>,
    /// Absolute paths that may never be read or written, such as yular's
    /// own configuration directory, which holds credentials.
    pub protected_paths: Vec<PathBuf>,
    /// Allow everything that is not denied (the `--yes` flag).
    pub allow_all: bool,
}

/// Something wrong with the rules that did not stop the engine from
/// loading, to be shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// The file concerned.
    pub file: PathBuf,
    /// What is wrong, in English.
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.message)
    }
}

/// Why the engine could not load or remember something.
#[derive(Debug, thiserror::Error)]
pub enum PermissionError {
    /// A file could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// What went wrong.
        source: io::Error,
    },
    /// A rule file exists but is not valid.
    #[error("{}: {message}", path.display())]
    InvalidFile {
        /// The file.
        path: PathBuf,
        /// What is wrong, naming the rule or the line where possible.
        message: String,
    },
    /// The [`EngineConfig`] itself is not valid.
    #[error("invalid permission settings: {0}")]
    InvalidConfig(String),
    /// [`Engine::remember`] was given a choice the engine would not offer.
    #[error("cannot remember this choice: {0}")]
    Rejected(String),
    /// Another yular process kept the grants file locked for too long.
    #[error("{} is locked by another yular process", path.display())]
    Locked {
        /// The lock file.
        path: PathBuf,
    },
}

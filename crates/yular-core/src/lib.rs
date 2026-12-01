//! Long-lived, UI-independent sessions driven by commands and observed through events.
//!
//! One task owns each session's history, turn state and permission engine.
//! Store operations run on blocking workers. Only durable history is used for
//! later requests; an empty new session is the sole exception to the
//! history validator's nonempty requirement.
//!
//! Every known tool's Access goes through the permission engine, including
//! read-only tools. Tool::is_read_only is descriptive metadata, not an
//! approval bypass. Instruction content cannot grant permission.
//!
//! Store writes are atomic, but tool side effects and store commits are not
//! one transaction. A forced process exit or a failed write after a tool ran
//! can leave effects that the saved conversation does not describe. Conflicts
//! require reopening; a store that cannot be reloaded disables further turns.
//! If recording a turn itself fails, the actor reports a store failure and
//! warning; it cannot promise a saved summary on a permanently failing store.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use yular_protocol::{HistoryError, SessionId};
use yular_providers::Provider;
use yular_store::{SessionStore, StoreError};
use yular_tools::Tool;

mod actor;
mod control;
mod instructions;
mod paths;
mod permissions;
mod tool_call;
mod turn;

pub use actor::SessionHandle;
pub use paths::normalise_canonical_path;

/// Where yular keeps its own files. Both paths must be absolute.
#[derive(Debug, Clone)]
pub struct YularDirs {
    /// User configuration, including credentials and permission rules.
    pub config_dir: PathBuf,
    /// Saved sessions and per-project grants, outside the repository.
    pub data_dir: PathBuf,
}

/// Everything needed to open a session; no process environment is consulted.
pub struct SessionSetup {
    /// The model provider to call.
    pub provider: Arc<dyn Provider>,
    /// The tools offered to the model.
    pub tools: Vec<Arc<dyn Tool>>,
    /// Durable or in-memory session storage.
    pub store: Arc<dyn SessionStore>,
    /// Yular's own directories, protected from path-based tools.
    pub dirs: YularDirs,
    /// Working directory for a new session; ignored when resuming.
    pub cwd: PathBuf,
    /// Explicit model, or the new provider's default / resumed stored model.
    pub model: Option<String>,
    /// Output-token limit per model call.
    pub max_output_tokens: u32,
    /// Model calls allowed per turn.
    pub max_steps: u32,
    /// Allow calls without asking, except protected paths and deny rules.
    pub allow_all: bool,
    /// Create or resume a session.
    pub open: OpenMode,
}

/// Which history to open.
#[derive(Debug, Clone)]
pub enum OpenMode {
    /// Create an empty session with a prompt built from project instructions.
    New,
    /// Load a saved session and its identical system prompt.
    Resume(SessionId),
}

/// Opening-time information, unchanged for the lifetime of a handle.
///
/// Message count is the count at opening, not a live counter. Events describe
/// subsequent progress; saved records can be inspected through the store.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// The saved session id.
    pub id: SessionId,
    /// The session's working directory.
    pub cwd: PathBuf,
    /// The nearest ancestor with a .git entry, or the working directory.
    pub project_root: PathBuf,
    /// The active provider id.
    pub provider: String,
    /// The active model.
    pub model: String,
    /// Whether this actor loaded an existing session.
    pub resumed: bool,
    /// Number of saved messages at opening.
    pub message_count: u64,
    /// Instruction paths loaded for a new session; empty on resume because
    /// the stored prompt is used without reading instructions again.
    pub instruction_files: Vec<PathBuf>,
    /// Recoverable setup problems, shown once by front ends.
    pub warnings: Vec<String>,
}

/// Why a session could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Session storage could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Saved history fails the shared protocol's validation.
    #[error("the saved conversation history is invalid: {0}")]
    InvalidHistory(#[from] HistoryError),
    /// Working directory or session settings could not be used.
    #[error("{0}")]
    Setup(String),
    /// A permission file or engine setting is invalid.
    #[error(transparent)]
    Permissions(#[from] yular_permissions::PermissionError),
}

/// Sending to an actor that has already ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the session is closed")]
pub struct SessionClosed;

/// Open a session and start its single owner task.
///
/// Resuming with a different provider requires an explicit model so the
/// provider/model change is also saved. Prompt bytes never change on resume.
pub async fn start_session(setup: SessionSetup) -> Result<SessionHandle, CoreError> {
    actor::start(setup).await
}

/// The base system prompt for a new session, before standing instructions.
///
/// It stays short on purpose: the tools describe themselves through their
/// specs, so this only sets the scene and a few working habits.
pub fn default_system_prompt(cwd: &Path) -> String {
    let cwd = normalise_canonical_path(cwd);
    format!(
        "You are yular, a coding agent working in the user's project. You help with \
software engineering tasks by reading and changing files and running commands with \
the tools you have.

Working directory: {cwd}
Operating system: {os}

How to work:
- Read a file before you edit it.
- Prefer the `edit` tool for changes to existing files; rewrite a whole file only \
when most of it changes.
- Keep going until the task is done, then say briefly what you did.
- If something failed or you could not finish, say so plainly instead of guessing.",
        cwd = cwd.display(),
        os = operating_system_name(),
    )
}

fn operating_system_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

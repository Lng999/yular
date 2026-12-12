//! What the interface asks of the world outside it.
//!
//! The interface itself is pure: it never opens a session, reads a file or
//! talks to the network. Everything of that kind goes through [`Host`], which
//! the command-line program implements. Its errors arrive already worded for
//! the user ([`HostError`]) and are shown as they are.
//!
//! [`Opened`] and [`Startup`] carry a live [`SessionHandle`], which belongs to
//! the run loop. The state machine ([`crate::app::App`]) only ever sees the
//! display data, split off with [`Opened::into_parts`] and
//! [`Startup::into_parts`].

use std::fmt;

use async_trait::async_trait;
use tokio::sync::mpsc;
use yular_core::SessionHandle;
use yular_protocol::{Message, SessionId};

use crate::i18n::Language;

/// The services the interface needs from the program that runs it.
#[async_trait]
pub trait Host: Send + Sync + 'static {
    /// Opens a session. For `OpenTarget::Current` the caller has already shut
    /// the old handle down and awaited `closed()`; if it did not close in
    /// time, the caller does not ask.
    async fn open(&self, request: OpenRequest) -> Result<Opened, HostError>;

    /// The saved sessions, newest first: those of the working directory, or
    /// with `all` every one.
    async fn sessions(&self, all: bool) -> Result<Vec<SessionSummary>, HostError>;

    /// Signs in. Progress lines (the URL to open, "waiting for the browser…")
    /// arrive on `progress` as they happen. Dropping the future cancels.
    async fn login(
        &self,
        provider: AuthProvider,
        progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError>;

    /// Signs out, reporting progress as [`Host::login`] does. `forget` also
    /// removes what the provider would otherwise keep (the ChatGPT account).
    async fn logout(
        &self,
        provider: AuthProvider,
        forget: bool,
        progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError>;

    /// The sign-in report, line by line, as `yular auth` prints it.
    async fn auth_status(&self) -> Vec<String>;

    /// Saves the interface language for the next start.
    async fn save_language(&self, language: Language) -> Result<(), HostError>;

    /// The MCP servers of this run and their tools, for `/mcp`. They are
    /// started once, before the interface opens, so this only reports.
    async fn mcp_status(&self) -> McpStatus;
}

/// The MCP servers of this run, as `/mcp` shows them.
///
/// Plain data rather than finished sentences, so the interface can word it
/// in its own language. Only what comes from elsewhere (the file's path,
/// the problems found in it, why a server failed) arrives already worded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpStatus {
    /// The configuration file the servers are read from, ready to show.
    pub config_path: String,
    /// Whether that file exists. Without it no server is configured, and
    /// `/mcp` says how to add one.
    pub config_found: bool,
    /// What was wrong with the file (it could not be read, a key is unknown,
    /// a server entry was skipped), worded for the user.
    pub problems: Vec<String>,
    /// Every configured server, in the configuration's order.
    pub servers: Vec<McpServerStatus>,
}

/// One configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    /// Its name in the configuration; its tools' names start with it.
    pub name: String,
    /// Whether it runs.
    pub state: McpServerState,
    /// The names the model sees for its tools (`docs__search`), in the
    /// server's order. Empty unless it connected.
    pub tools: Vec<String>,
}

/// Whether an MCP server runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerState {
    /// It started and its tools are offered to the model.
    Connected {
        /// The server's own name for itself.
        server: String,
        /// Its version.
        version: String,
    },
    /// It did not start.
    Failed {
        /// Why, worded for the user; may span several lines (the end of the
        /// server's stderr).
        reason: String,
    },
    /// Its configuration says `enabled = false`.
    Disabled,
}

/// A request to open a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    /// Which session.
    pub target: OpenTarget,
    /// The provider. Without one, a saved session keeps its own and a new one
    /// uses the host's default.
    pub provider: Option<AuthProvider>,
    /// The model. Without one, a saved session keeps its model (unless the
    /// provider changes) and a new one uses the host's default.
    pub model: Option<String>,
}

/// Which session to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// A new, empty session in the working directory.
    New,
    /// A saved session, by its id or a fragment of it that matches only it.
    Resume(String),
    /// The session that was open until now, opened again (typically with
    /// another provider, model or credential). The caller must have closed it
    /// first.
    Current(SessionId),
}

/// An opened session and what the interface shows about it.
pub struct Opened {
    /// The running session.
    pub session: SessionHandle,
    /// The credential in use, ready to show: "API key", "ChatGPT plan
    /// (m…@x.com)".
    pub credential: String,
    /// The working directory, ready to show (home shortened to `~`).
    pub cwd: String,
    /// The saved messages, oldest first. Empty for a new session.
    pub history: Vec<Message>,
    /// A line to show whenever this session opens, if its credentials need
    /// one: a plan sign-in says which plan pays for the requests, which the
    /// provider's guidelines ask to be shown wherever the plan is used.
    pub notice: Option<String>,
    /// Whether the session is saved, so it can be resumed after yular exits.
    /// `false` for one kept only in memory (`--ephemeral`): telling the user
    /// how to resume it would send them looking for something that is gone.
    pub resumable: bool,
}

impl Opened {
    /// Splits the live handle, which the run loop keeps, from the display
    /// data, which goes to the state machine.
    pub fn into_parts(self) -> (SessionHandle, SessionView) {
        let info = self.session.info();
        let view = SessionView {
            id: info.id.clone(),
            provider: info.provider.clone(),
            model: info.model.clone(),
            credential: self.credential,
            cwd: self.cwd,
            resumed: info.resumed,
            message_count: info.message_count,
            warnings: info.warnings.clone(),
            history: self.history,
            notice: self.notice,
            resumable: self.resumable,
        };
        (self.session, view)
    }
}

/// What the interface shows about an open session: [`Opened`] without the
/// handle.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionView {
    /// The saved session's id.
    pub id: SessionId,
    /// The provider id, `anthropic` or `openai`.
    pub provider: String,
    /// The model.
    pub model: String,
    /// The credential, ready to show.
    pub credential: String,
    /// The working directory, ready to show.
    pub cwd: String,
    /// Whether an existing session was loaded.
    pub resumed: bool,
    /// Saved messages at opening.
    pub message_count: u64,
    /// Setup problems to show once.
    pub warnings: Vec<String>,
    /// The saved messages, oldest first; empty for a new session.
    pub history: Vec<Message>,
    /// A line to show each time it opens, such as which plan is in use.
    pub notice: Option<String>,
    /// Whether it is saved and can be resumed after yular exits.
    pub resumable: bool,
}

/// One saved session, as the session picker lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// The id.
    pub id: SessionId,
    /// The title, usually the first prompt; may be empty.
    pub title: String,
    /// When it last changed, in milliseconds since the Unix epoch.
    pub updated_at_ms: i64,
    /// Saved messages.
    pub message_count: u64,
    /// Its working directory, ready to show.
    pub cwd: String,
    /// Its provider id.
    pub provider: String,
    /// Its model.
    pub model: String,
}

/// A provider one can sign in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthProvider {
    /// Anthropic: an API key or a Claude subscription.
    Anthropic,
    /// OpenAI: an API key or a ChatGPT plan.
    OpenAi,
}

impl AuthProvider {
    /// Every provider, in the order pickers list them.
    pub const ALL: [AuthProvider; 2] = [AuthProvider::Anthropic, AuthProvider::OpenAi];

    /// The provider's id, as sessions record it and commands take it.
    pub const fn name(self) -> &'static str {
        match self {
            AuthProvider::Anthropic => "anthropic",
            AuthProvider::OpenAi => "openai",
        }
    }

    /// The provider for an id, ignoring case and surrounding spaces.
    pub fn parse(text: &str) -> Option<AuthProvider> {
        let text = text.trim();
        AuthProvider::ALL
            .into_iter()
            .find(|provider| provider.name().eq_ignore_ascii_case(text))
    }
}

impl fmt::Display for AuthProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A failure, already worded for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    /// What to show.
    pub message: String,
    /// What kind of failure it is. The message is shown the same either way;
    /// the kind decides what the interface suggests next.
    pub kind: HostErrorKind,
}

/// What kind of failure a [`HostError`] is.
///
/// Told by the host, which knows, rather than guessed from the message, which
/// is worded for people and may change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HostErrorKind {
    /// Anything signing in would not fix, such as no session matching an id.
    #[default]
    Other,
    /// There are no credentials, or none for the provider asked for: signing
    /// in (`/login`) is the way forward.
    SignInNeeded,
}

impl HostError {
    /// An error with this message, of the [`HostErrorKind::Other`] kind.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: HostErrorKind::Other,
        }
    }

    /// An error with this message that signing in would fix.
    pub fn sign_in_needed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: HostErrorKind::SignInNeeded,
        }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HostError {}

/// What the interface starts with.
pub struct Startup {
    /// yular's version, for the banner.
    pub version: String,
    /// The saved interface language.
    pub language: Language,
    /// The working directory, ready to show.
    pub cwd: String,
    /// Whether tool calls run without asking (`--yes`).
    pub allow_all: bool,
    /// The session opened at startup. An error (typically: no credentials)
    /// still starts the interface, without a session, so the user can sign in.
    pub initial: Result<Opened, HostError>,
    /// Lines to show once at startup, such as a settings warning or an MCP
    /// server that did not start.
    pub notices: Vec<String>,
}

impl Startup {
    /// Splits the live handle, if a session was opened, from the display data.
    pub fn into_parts(self) -> (Option<SessionHandle>, StartupView) {
        let (handle, initial) = match self.initial {
            Ok(opened) => {
                let (handle, view) = opened.into_parts();
                (Some(handle), Ok(view))
            }
            Err(error) => (None, Err(error)),
        };
        let view = StartupView {
            version: self.version,
            language: self.language,
            cwd: self.cwd,
            allow_all: self.allow_all,
            initial,
            notices: self.notices,
        };
        (handle, view)
    }
}

/// [`Startup`] without the handle: what the state machine starts from.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupView {
    /// yular's version.
    pub version: String,
    /// The interface language.
    pub language: Language,
    /// The working directory, ready to show.
    pub cwd: String,
    /// Whether tool calls run without asking.
    pub allow_all: bool,
    /// The session opened at startup, or why there is none.
    pub initial: Result<SessionView, HostError>,
    /// Lines to show once.
    pub notices: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_parse_their_own_names_in_any_case() {
        for provider in AuthProvider::ALL {
            assert_eq!(AuthProvider::parse(provider.name()), Some(provider));
        }
        assert_eq!(AuthProvider::parse("OpenAI"), Some(AuthProvider::OpenAi));
        assert_eq!(AuthProvider::parse("gemini"), None);
    }

    #[test]
    fn a_host_error_shows_its_message() {
        assert_eq!(HostError::new("no key").to_string(), "no key");
    }

    #[test]
    fn a_host_error_is_of_another_kind_unless_made_as_needing_a_sign_in() {
        assert_eq!(HostError::new("x").kind, HostErrorKind::Other);
        let error = HostError::sign_in_needed("no key");
        assert_eq!(error.kind, HostErrorKind::SignInNeeded);
        assert_eq!(error.to_string(), "no key");
    }

    #[test]
    fn the_host_trait_is_object_safe() {
        fn takes(_: Option<&dyn Host>) {}
        takes(None);
    }
}

//! Persistent session storage.
//!
//! A session is one conversation with the model: its settings (working
//! directory, provider, model, system prompt), its message history and a
//! summary of every turn. Saving it lets the user close yular and continue
//! later, and lets several front ends open the same conversation.
//!
//! The history only grows, except when it is compacted: then it is replaced
//! as a whole, and the replaced messages move to an archive instead of being
//! deleted.
//!
//! [`SessionStore`] is the interface the core uses. [`SqliteStore`] keeps
//! sessions in a database file and is what yular runs with; [`MemoryStore`]
//! keeps them in memory, for tests of other crates. Both behave the same,
//! which a shared test suite checks.
//!
//! The store treats a [`Message`] as an opaque value that it saves as JSON
//! and reads back. It never looks inside.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use yular_protocol::{Message, SessionId, Usage};

mod memory;
mod sqlite;

pub use memory::MemoryStore;
pub use sqlite::SqliteStore;

/// The shortest prefix or suffix [`SessionStore::resolve_id`] accepts, so that a
/// typing slip of one or two characters cannot pick a session at random.
pub const MIN_PREFIX_LEN: usize = 4;

/// Saves and loads sessions.
///
/// The methods block: they read and write files. Async callers run them on a
/// blocking task (for example `tokio::task::spawn_blocking`).
///
/// Every write is atomic: it happens completely or not at all, even if the
/// program crashes halfway through.
pub trait SessionStore: Send + Sync {
    /// Creates a session with no messages and returns its record.
    fn create_session(&self, new: NewSession) -> Result<SessionRecord, StoreError>;

    /// Reads the record without loading or decoding any messages.
    fn session_record(&self, id: &SessionId) -> Result<SessionRecord, StoreError>;

    /// Reads a session and its whole message history.
    fn load_session(&self, id: &SessionId) -> Result<StoredSession, StoreError>;

    /// Adds messages to the end of a session's history, in order.
    ///
    /// The expected revision must match the session's current revision, or
    /// nothing is written and the result is a conflict. The check and write
    /// are atomic, including replacement of the last message.
    /// A nonempty append advances the revision once and returns it; appending
    /// no messages only checks and returns the unchanged revision.
    fn append_messages(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
    ) -> Result<u64, StoreError>;

    /// Replaces the last message of a session's history.
    ///
    /// Checks `expected_revision` like [`append_messages`](Self::append_messages).
    /// Returns the new revision, advanced once even if the message is identical.
    /// A session without messages has nothing to replace, which is
    /// [`StoreError::InvalidInput`].
    fn replace_last_message(
        &self,
        id: &SessionId,
        expected_revision: u64,
        message: &Message,
    ) -> Result<u64, StoreError>;

    /// Replaces a session's whole history with `messages`, for example with
    /// a summary of its older part followed by its most recent messages.
    ///
    /// Nothing is deleted: the messages being replaced are archived, as one
    /// [`ArchivedHistory`], in the same atomic write, so a lossy replacement
    /// can never lose what the user and the model said. `usage` is what
    /// producing the replacement cost (the model call that wrote the
    /// summary); it is added to the session's total, because that call is
    /// part of no recorded turn.
    ///
    /// Checks `expected_revision` like [`append_messages`](Self::append_messages)
    /// and advances the revision once. A conflict changes nothing, the
    /// archive included.
    fn replace_history(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
        usage: &Usage,
    ) -> Result<u64, StoreError>;

    /// The histories [`replace_history`](Self::replace_history) has replaced,
    /// oldest first. Replacing an empty history archives nothing.
    fn archived_histories(&self, id: &SessionId) -> Result<Vec<ArchivedHistory>, StoreError>;

    /// Records a finished turn and adds its usage to the session's total.
    fn record_turn(&self, id: &SessionId, turn: &TurnRecord) -> Result<(), StoreError>;

    /// Changes the fields of a session that are `Some` in `update` and
    /// returns the updated record. Counts as a write even if nothing changes.
    fn update_session(
        &self,
        id: &SessionId,
        update: SessionUpdate,
    ) -> Result<SessionRecord, StoreError>;

    /// Lists sessions, most recently written first.
    fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<SessionRecord>, StoreError>;

    /// Finds the session a full id or an id prefix or suffix of at least
    /// [`MIN_PREFIX_LEN`] characters names. Upper and lower case are the same.
    ///
    /// The fragment must name exactly one session: no match is
    /// [`StoreError::NotFound`], several are [`StoreError::Ambiguous`].
    fn resolve_id(&self, prefix: &str) -> Result<SessionId, StoreError>;

    /// Deletes a session with its messages, archived histories and turns.
    /// Sessions that name it as their parent are kept.
    fn delete_session(&self, id: &SessionId) -> Result<(), StoreError>;
}

/// What is needed to create a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    /// The directory the session works in. Not normalised: callers that want
    /// `list_sessions` to find it again pass the same spelling each time,
    /// ideally a canonical path.
    pub cwd: PathBuf,
    /// The id of the provider the session talks to.
    pub provider: String,
    /// The model the session uses.
    pub model: String,
    /// The system prompt, stored and returned byte for byte, so that a
    /// resumed session sends the model exactly what it sent before.
    pub system_prompt: String,
    /// A title for display, if there is one yet.
    pub title: Option<String>,
    /// The session this one was forked from. Only recorded.
    pub parent: Option<SessionId>,
}

/// Everything stored about a session except its messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    /// The session's id.
    pub id: SessionId,
    /// When the session was created, in Unix milliseconds.
    pub created_at_ms: i64,
    /// When the session was last written to, in Unix milliseconds.
    pub updated_at_ms: i64,
    /// The directory the session works in.
    pub cwd: PathBuf,
    /// The id of the provider the session talks to.
    pub provider: String,
    /// The model the session uses.
    pub model: String,
    /// The system prompt, exactly as given when the session was created.
    pub system_prompt: String,
    /// A title for display.
    pub title: Option<String>,
    /// The session this one was forked from. The parent may since have been
    /// deleted.
    pub parent: Option<SessionId>,
    /// Message-history revision: starts at zero and advances once per message write.
    pub revision: u64,
    /// How many messages the history holds.
    pub message_count: u64,
    /// How many turns have been recorded.
    pub turn_count: u64,
    /// The usage of every recorded turn and every history replacement, added
    /// up.
    pub usage: Usage,
}

/// A session with its whole message history.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSession {
    /// Everything about the session except the messages.
    pub record: SessionRecord,
    /// The history, oldest first.
    pub messages: Vec<Message>,
}

/// A history that [`SessionStore::replace_history`] replaced, kept so that
/// nothing said in a session is ever lost.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedHistory {
    /// When it was replaced, in Unix milliseconds.
    pub archived_at_ms: i64,
    /// The replaced messages, oldest first, exactly as they were stored.
    pub messages: Vec<Message>,
}

/// A summary of one turn: one piece of user input and everything the agent
/// did in answer to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRecord {
    /// How the turn ended.
    pub status: TurnStatus,
    /// Token counts summed over every model call of the turn.
    pub usage: Usage,
    /// How many model calls the turn made.
    pub steps: u32,
    /// When the turn started, in Unix milliseconds.
    pub started_at_ms: i64,
    /// When the turn ended, in Unix milliseconds.
    pub finished_at_ms: i64,
    /// What went wrong, for a failed turn.
    pub error: Option<String>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnStatus {
    /// The model gave its final answer.
    Finished,
    /// An error ended the turn.
    Failed,
    /// The user stopped the turn.
    Interrupted,
}

/// Changes to a session's settings. Only the fields that are `Some` change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionUpdate {
    /// A new title; `Some(None)` removes the title.
    pub title: Option<Option<String>>,
    /// A new provider id.
    pub provider: Option<String>,
    /// A new model.
    pub model: Option<String>,
}

/// Which sessions [`SessionStore::list_sessions`] returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFilter {
    /// Only sessions whose working directory is exactly this path.
    pub cwd: Option<PathBuf>,
    /// At most this many sessions.
    pub limit: Option<usize>,
}

/// Why a store operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// No session has this id, or no id has this prefix or suffix.
    #[error("no saved session matches {id:?}")]
    NotFound {
        /// The id or prefix that was looked up.
        id: String,
    },
    /// The session changed since the caller last read it, most likely
    /// because another yular process wrote to it. Nothing was written.
    #[error(
        "the session was changed by another yular process (expected revision {expected}, \
         found {actual}); reopen the session to continue from its current state"
    )]
    Conflict {
        /// The revision the caller expected.
        expected: u64,
        /// The revision actually stored.
        actual: u64,
    },
    /// An id prefix or suffix matches more than one session.
    #[error(
        "several sessions match that prefix or suffix ({}); type more of the id",
        matches.iter().map(SessionId::as_str).collect::<Vec<_>>().join(", ")
    )]
    Ambiguous {
        /// The ids of the matching sessions.
        matches: Vec<SessionId>,
    },
    /// The database was written by a newer yular that changed its format.
    /// It was not touched.
    #[error(
        "the session database has format version {found}, but this yular only knows \
         versions up to {supported}; update yular to open it"
    )]
    NewerSchema {
        /// The database's format version.
        found: u32,
        /// The newest format version this build knows.
        supported: u32,
    },
    /// Stored data cannot be read back. The message names what and where.
    #[error("the session database is damaged: {0}")]
    Corrupt(String),
    /// The caller asked for something that cannot be done, such as
    /// resolving a too-short prefix or replacing the last message of an empty
    /// session.
    #[error("{0}")]
    InvalidInput(String),
    /// The file system or the database engine failed: a full disk, missing
    /// permissions, or another process holding the database for too long.
    #[error("cannot access the session database: {0}")]
    Io(String),
}

/// The current time in Unix milliseconds.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        // A clock that far off is broken; 0 sorts such writes as oldest
        // rather than failing them.
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// The working directory as the stores keep it: as text.
///
/// A path that is not valid Unicode (possible on Unix, where paths are
/// bytes, and on Windows, where they may hold unpaired UTF-16 surrogates) is
/// stored with each invalid sequence replaced by U+FFFD. The record then
/// shows that lossy spelling, and two such paths that differ only in their
/// invalid parts become the same text. Filtering by such a path still finds
/// its sessions, because the filter is converted the same way.
fn cwd_text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Checks the prefix or suffix given to `resolve_id` and brings it into the stored
/// lowercase spelling.
fn normalise_prefix(prefix: &str) -> Result<String, StoreError> {
    let prefix = prefix.trim().to_lowercase();
    if prefix.chars().count() < MIN_PREFIX_LEN {
        return Err(StoreError::InvalidInput(format!(
            "a session id prefix or suffix needs at least {MIN_PREFIX_LEN} characters, {prefix:?} is too short"
        )));
    }
    Ok(prefix)
}

/// The error for `replace_last_message` on a session without messages.
fn nothing_to_replace(id: &SessionId) -> StoreError {
    StoreError::InvalidInput(format!(
        "session {id} has no messages, so there is no last message to replace"
    ))
}

/// Keep both stores within SQLite's signed integer range without wrapping.
fn next_revision(revision: u64) -> Result<u64, StoreError> {
    revision
        .checked_add(1)
        .filter(|next| *next <= i64::MAX as u64)
        .ok_or_else(|| {
            StoreError::InvalidInput("the session revision is too large to advance".into())
        })
}

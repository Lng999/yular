//! The session store yular runs with: one SQLite database file.
//!
//! SQLite gives the store what it needs without a server: transactions, so a
//! write is complete or absent even after a crash, and locking, so several
//! yular processes can use the same file. The library is compiled into
//! yular (rusqlite's `bundled` feature), so it behaves the same everywhere.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use yular_protocol::{Message, SessionId, Usage};

use crate::{
    ArchivedHistory, NewSession, SessionFilter, SessionRecord, SessionStore, SessionUpdate,
    StoreError, StoredSession, TurnRecord, TurnStatus, cwd_text, next_revision, normalise_prefix,
    nothing_to_replace, now_ms,
};

mod sql;

/// The name of the database file in the default directory.
const DATABASE_FILE: &str = "sessions.db";

/// The name of yular's directory inside the per-user data directory.
const APP_DIR: &str = "yular";

/// How long to wait for another yular process that is writing to the same
/// database before giving up. Writes take milliseconds, so this is only
/// reached if the other process hangs.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The database format version this build writes: one per migration.
const SCHEMA_VERSION: u32 = sql::MIGRATIONS.len() as u32;

/// A [`SessionStore`] backed by an SQLite database file.
///
/// Several `SqliteStore`s, in one process or in several, can use the same
/// file at once. Writes take turns; reads never wait for writes, because
/// the database uses write-ahead logging.
///
/// Write-ahead logging needs the file on a local disk: it does not work on
/// a network share.
#[derive(Debug)]
pub struct SqliteStore {
    /// The one connection to the database. SQLite connections must not be
    /// used from two threads at once, so the mutex makes callers take turns.
    connection: Mutex<Connection>,
    /// Where the database file is.
    path: PathBuf,
}

impl SqliteStore {
    /// Opens the database at `path`, creating it and its directory if
    /// needed, and brings its format up to date.
    ///
    /// On Unix a new directory is readable by the user only, and so is a new
    /// database file, because sessions hold the user's code and
    /// conversations. Existing ones keep their permissions.
    ///
    /// A database written by a newer yular is refused with
    /// [`StoreError::NewerSchema`] and left untouched.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            create_private_dir(dir)?;
        }
        create_private_file(&path)?;

        let connection = Connection::open(&path).map_err(db_error)?;
        // Per connection, not stored in the file: wait for other writers
        // instead of failing at once, and enforce `REFERENCES` clauses
        // (SQLite ignores them unless asked).
        connection.busy_timeout(BUSY_TIMEOUT).map_err(db_error)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(db_error)?;

        // Checked before anything below writes to the file, so a newer
        // database is not changed at all, not even its journal mode.
        let version = check_version(&connection)?;

        // Write-ahead logging lets readers continue while another process
        // writes, and makes each commit a single append. The setting is
        // stored in the file, so this only changes something the first time.
        connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
            .map_err(db_error)?;

        let mut store = Self {
            connection: Mutex::new(connection),
            path,
        };
        if version < SCHEMA_VERSION {
            store.migrate()?;
        }
        Ok(store)
    }

    /// Opens the database in yular's directory inside the per-user data
    /// directory (see [`default_path`](Self::default_path)).
    pub fn open_default() -> Result<Self, StoreError> {
        Self::open(Self::default_path()?)
    }

    /// Where [`open_default`](Self::open_default) keeps the database:
    /// `sessions.db` in a `yular` directory inside the per-user local data
    /// directory.
    ///
    /// That is `~/.local/share/yular` on Linux (or `$XDG_DATA_HOME/yular`),
    /// `~/Library/Application Support/yular` on macOS and
    /// `%LOCALAPPDATA%\yular` on Windows. On Windows the local rather than the
    /// roaming directory is used: the database grows large, is written
    /// constantly and names directories of this machine, none of which suits
    /// a profile that is copied between machines.
    pub fn default_path() -> Result<PathBuf, StoreError> {
        let base = dirs::data_local_dir().ok_or_else(|| {
            StoreError::Io(
                "cannot find the per-user data directory; is the home directory set?".to_owned(),
            )
        })?;
        Ok(base.join(APP_DIR).join(DATABASE_FILE))
    }

    /// The database file this store uses.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Applies the migrations the database has not had yet, all in one
    /// transaction: either the database reaches the current version or it
    /// stays as it was.
    fn migrate(&mut self) -> Result<(), StoreError> {
        let connection = self
            .connection
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        // `Immediate` takes the write lock before reading the version, so
        // two processes opening a new file at the same moment cannot both
        // run the migrations: the second waits, then finds nothing to do.
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let version = check_version(&transaction)?;
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        for migration in &sql::MIGRATIONS[version as usize..] {
            transaction.execute_batch(migration).map_err(db_error)?;
        }
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(db_error)?;
        transaction.commit().map_err(db_error)
    }

    /// Locks the connection for one operation.
    fn connection(&self) -> MutexGuard<'_, Connection> {
        // A panic while the lock was held dropped any open transaction,
        // which rolls it back, so the connection is still usable.
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `operation` in a write transaction and commits it if it
    /// succeeds. If it fails, nothing it did is kept.
    ///
    /// The transaction takes the database's write lock at its start
    /// (`BEGIN IMMEDIATE`), waiting up to [`BUSY_TIMEOUT`] for another
    /// writer. Taking the lock only at the first write would let two
    /// processes both read the same revision and then one of them fail
    /// with "database is locked" instead of waiting.
    fn write<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut connection = self.connection();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let value = operation(&transaction)?;
        transaction.commit().map_err(db_error)?;
        Ok(value)
    }

    /// Runs `operation` in a read transaction, so that everything it reads
    /// comes from the same moment even if another process writes meanwhile.
    fn read<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(db_error)?;
        operation(&transaction)
        // Dropping the transaction ends it; there is nothing to commit.
    }
}

impl SessionStore for SqliteStore {
    fn create_session(&self, new: NewSession) -> Result<SessionRecord, StoreError> {
        let id = SessionId::generate();
        let now = now_ms();
        self.write(|tx| {
            tx.execute(
                sql::INSERT_SESSION,
                params![
                    id.as_str(),
                    now,
                    cwd_text(&new.cwd),
                    new.provider,
                    new.model,
                    new.system_prompt,
                    new.title,
                    new.parent.as_ref().map(SessionId::as_str),
                ],
            )
            .map_err(db_error)?;
            select_session(tx, &id)
        })
    }

    fn session_record(&self, id: &SessionId) -> Result<SessionRecord, StoreError> {
        self.read(|tx| select_session(tx, id))
    }

    fn load_session(&self, id: &SessionId) -> Result<StoredSession, StoreError> {
        self.read(|tx| {
            let record = select_session(tx, id)?;
            let messages = select_messages(tx, id)?;
            if messages.len() as u64 != record.message_count {
                return Err(StoreError::Corrupt(format!(
                    "session {id} should hold {} messages but {} are stored",
                    record.message_count,
                    messages.len()
                )));
            }
            Ok(StoredSession { record, messages })
        })
    }

    fn append_messages(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
    ) -> Result<u64, StoreError> {
        self.write(|tx| {
            let (count, revision) = checked_message_state(tx, id, expected_revision)?;
            if messages.is_empty() {
                return Ok(revision);
            }
            let revision = next_revision(revision)?;
            let now = now_ms();
            let mut insert = tx.prepare_cached(sql::INSERT_MESSAGE).map_err(db_error)?;
            for (offset, message) in messages.iter().enumerate() {
                let position = to_db_int(count + offset as u64)?;
                insert
                    .execute(params![id.as_str(), position, to_json(message)?, now])
                    .map_err(db_error)?;
            }
            let new_count = to_db_int(count + messages.len() as u64)?;
            tx.execute(
                sql::SET_MESSAGE_COUNT,
                params![id.as_str(), new_count, now, to_db_int(revision)?],
            )
            .map_err(db_error)?;
            Ok(revision)
        })
    }

    fn replace_last_message(
        &self,
        id: &SessionId,
        expected_revision: u64,
        message: &Message,
    ) -> Result<u64, StoreError> {
        self.write(|tx| {
            let (count, revision) = checked_message_state(tx, id, expected_revision)?;
            let Some(last) = count.checked_sub(1) else {
                return Err(nothing_to_replace(id));
            };
            let revision = next_revision(revision)?;
            let now = now_ms();
            tx.execute(
                sql::REPLACE_MESSAGE,
                params![id.as_str(), to_db_int(last)?, to_json(message)?, now],
            )
            .map_err(db_error)?;
            tx.execute(
                sql::SET_REVISION,
                params![id.as_str(), now, to_db_int(revision)?],
            )
            .map_err(db_error)?;
            Ok(revision)
        })
    }

    fn replace_history(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
        usage: &Usage,
    ) -> Result<u64, StoreError> {
        let usage = UsageColumns::from_usage(usage)?;
        self.write(|tx| {
            let (_, revision) = checked_message_state(tx, id, expected_revision)?;
            let revision = next_revision(revision)?;
            let now = now_ms();
            let generation: i64 = tx
                .query_row(sql::NEXT_ARCHIVE_GENERATION, [id.as_str()], |row| {
                    row.get(0)
                })
                .map_err(db_error)?;
            tx.execute(sql::ARCHIVE_MESSAGES, params![id.as_str(), generation, now])
                .map_err(db_error)?;
            tx.execute(sql::DELETE_MESSAGES, [id.as_str()])
                .map_err(db_error)?;
            let mut insert = tx.prepare_cached(sql::INSERT_MESSAGE).map_err(db_error)?;
            for (position, message) in messages.iter().enumerate() {
                insert
                    .execute(params![
                        id.as_str(),
                        to_db_int(position as u64)?,
                        to_json(message)?,
                        now
                    ])
                    .map_err(db_error)?;
            }
            tx.execute(
                sql::SET_MESSAGE_COUNT,
                params![
                    id.as_str(),
                    to_db_int(messages.len() as u64)?,
                    now,
                    to_db_int(revision)?
                ],
            )
            .map_err(db_error)?;
            tx.execute(
                sql::ADD_USAGE_TO_SESSION,
                params![
                    id.as_str(),
                    usage.input,
                    usage.output,
                    usage.cache_read,
                    usage.cache_creation,
                ],
            )
            .map_err(db_error)?;
            Ok(revision)
        })
    }

    fn archived_histories(&self, id: &SessionId) -> Result<Vec<ArchivedHistory>, StoreError> {
        self.read(|tx| {
            // Reports a missing session rather than an empty archive.
            select_session(tx, id)?;
            select_archive(tx, id)
        })
    }

    fn record_turn(&self, id: &SessionId, turn: &TurnRecord) -> Result<(), StoreError> {
        let usage = UsageColumns::from_usage(&turn.usage)?;
        self.write(|tx| {
            let inserted = tx
                .execute(
                    sql::INSERT_TURN,
                    params![
                        id.as_str(),
                        status_name(turn.status),
                        turn.steps,
                        turn.started_at_ms,
                        turn.finished_at_ms,
                        turn.error,
                        usage.input,
                        usage.output,
                        usage.cache_read,
                        usage.cache_creation,
                    ],
                )
                .map_err(db_error)?;
            // The insert copies the position from the session row, so it
            // inserts nothing when there is no such session.
            if inserted == 0 {
                return Err(not_found(id));
            }
            tx.execute(
                sql::ADD_TURN_TO_SESSION,
                params![
                    id.as_str(),
                    usage.input,
                    usage.output,
                    usage.cache_read,
                    usage.cache_creation,
                    now_ms(),
                ],
            )
            .map_err(db_error)?;
            Ok(())
        })
    }

    fn update_session(
        &self,
        id: &SessionId,
        update: SessionUpdate,
    ) -> Result<SessionRecord, StoreError> {
        self.write(|tx| {
            let changes_title = update.title.is_some();
            let updated = tx
                .execute(
                    sql::UPDATE_SETTINGS,
                    params![
                        id.as_str(),
                        changes_title,
                        update.title.flatten(),
                        update.provider,
                        update.model,
                        now_ms(),
                    ],
                )
                .map_err(db_error)?;
            if updated == 0 {
                return Err(not_found(id));
            }
            select_session(tx, id)
        })
    }

    fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<SessionRecord>, StoreError> {
        let cwd = filter.cwd.as_deref().map(cwd_text);
        // SQLite reads a negative limit as "no limit".
        let limit = filter
            .limit
            .map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));
        self.read(|tx| {
            let mut statement = tx.prepare_cached(sql::LIST_SESSIONS).map_err(db_error)?;
            let rows = statement
                .query_map(params![cwd, limit], SessionRow::read)
                .map_err(db_error)?;
            rows.map(|row| row.map_err(db_error)?.into_record())
                .collect()
        })
    }

    fn resolve_id(&self, prefix: &str) -> Result<SessionId, StoreError> {
        let prefix = normalise_prefix(prefix)?;
        let mut matches: Vec<SessionId> = self.read(|tx| {
            let mut statement = tx
                .prepare_cached(sql::SESSIONS_WITH_PREFIX)
                .map_err(db_error)?;
            let rows = statement
                .query_map([&prefix], |row| row.get::<_, String>(0))
                .map_err(db_error)?;
            rows.map(|row| session_id(row.map_err(db_error)?)).collect()
        })?;
        match matches.len() {
            0 => Err(StoreError::NotFound { id: prefix }),
            1 => Ok(matches.remove(0)),
            _ => Err(StoreError::Ambiguous { matches }),
        }
    }

    fn delete_session(&self, id: &SessionId) -> Result<(), StoreError> {
        self.write(|tx| {
            let deleted = tx
                .execute(sql::DELETE_SESSION, [id.as_str()])
                .map_err(db_error)?;
            if deleted == 0 {
                return Err(not_found(id));
            }
            Ok(())
        })
    }
}

/// Reads the database's format version and refuses one newer than this
/// build knows.
fn check_version(connection: &Connection) -> Result<u32, StoreError> {
    let found: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_error)?;
    let found = u32::try_from(found).map_err(|_| {
        StoreError::Corrupt(format!("the format version {found} is not a valid version"))
    })?;
    if found > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(found)
}

/// Reads one session row.
fn select_session(tx: &Transaction<'_>, id: &SessionId) -> Result<SessionRecord, StoreError> {
    tx.query_row(sql::SELECT_SESSION, [id.as_str()], SessionRow::read)
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| not_found(id))?
        .into_record()
}

/// Reads a session's messages in order, checking that none is missing.
fn select_messages(tx: &Transaction<'_>, id: &SessionId) -> Result<Vec<Message>, StoreError> {
    let mut statement = tx.prepare_cached(sql::SELECT_MESSAGES).map_err(db_error)?;
    let mut rows = statement.query([id.as_str()]).map_err(db_error)?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let position: i64 = row.get(0).map_err(db_error)?;
        let json: String = row.get(1).map_err(db_error)?;
        if position != messages.len() as i64 {
            return Err(StoreError::Corrupt(format!(
                "session {id} has no message at position {} (positions count from 0)",
                messages.len()
            )));
        }
        let message = serde_json::from_str(&json).map_err(|err| {
            StoreError::Corrupt(format!(
                "message at position {position} (counting from 0) of session {id} \
                 cannot be read: {err}"
            ))
        })?;
        messages.push(message);
    }
    Ok(messages)
}

/// Reads a session's archived histories, one per generation, oldest first.
fn select_archive(
    tx: &Transaction<'_>,
    id: &SessionId,
) -> Result<Vec<ArchivedHistory>, StoreError> {
    let mut statement = tx
        .prepare_cached(sql::SELECT_ARCHIVED_MESSAGES)
        .map_err(db_error)?;
    let mut rows = statement.query([id.as_str()]).map_err(db_error)?;
    let mut histories: Vec<ArchivedHistory> = Vec::new();
    let mut current_generation = None;
    while let Some(row) = rows.next().map_err(db_error)? {
        let generation: i64 = row.get(0).map_err(db_error)?;
        let position: i64 = row.get(1).map_err(db_error)?;
        let json: String = row.get(2).map_err(db_error)?;
        let archived_at_ms: i64 = row.get(3).map_err(db_error)?;
        if current_generation != Some(generation) {
            current_generation = Some(generation);
            histories.push(ArchivedHistory {
                archived_at_ms,
                messages: Vec::new(),
            });
        }
        let history = histories.last_mut().expect("a history was just started");
        let message = serde_json::from_str(&json).map_err(|err| {
            StoreError::Corrupt(format!(
                "archived message at position {position} (generation {generation}) of \
                 session {id} cannot be read: {err}"
            ))
        })?;
        history.messages.push(message);
    }
    Ok(histories)
}

/// Reads the message count and revision under the write lock, refusing stale writers.
fn checked_message_state(
    tx: &Transaction<'_>,
    id: &SessionId,
    expected: u64,
) -> Result<(u64, u64), StoreError> {
    let (count, revision): (i64, i64) = tx
        .query_row(sql::SELECT_MESSAGE_STATE, [id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| not_found(id))?;
    let actual = from_db_int(revision, "revision")?;
    if actual != expected {
        return Err(StoreError::Conflict { expected, actual });
    }
    Ok((from_db_int(count, "message count")?, actual))
}

/// A row of the `sessions` table as SQLite returns it, before the checks
/// that turn it into a [`SessionRecord`].
///
/// Reading happens inside a rusqlite callback, which can only fail with a
/// rusqlite error; the checks that produce [`StoreError::Corrupt`] come
/// afterwards, in [`into_record`](Self::into_record).
struct SessionRow {
    id: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    cwd: String,
    provider: String,
    model: String,
    system_prompt: String,
    title: Option<String>,
    parent: Option<String>,
    revision: i64,
    message_count: i64,
    turn_count: i64,
    usage: UsageColumns,
}

impl SessionRow {
    /// Reads the columns in the order `SELECT_SESSION` and `LIST_SESSIONS`
    /// name them.
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            created_at_ms: row.get(1)?,
            updated_at_ms: row.get(2)?,
            cwd: row.get(3)?,
            provider: row.get(4)?,
            model: row.get(5)?,
            system_prompt: row.get(6)?,
            title: row.get(7)?,
            parent: row.get(8)?,
            revision: row.get(15)?,
            message_count: row.get(9)?,
            turn_count: row.get(10)?,
            usage: UsageColumns {
                input: row.get(11)?,
                output: row.get(12)?,
                cache_read: row.get(13)?,
                cache_creation: row.get(14)?,
            },
        })
    }

    /// Checks the row and turns it into a record.
    fn into_record(self) -> Result<SessionRecord, StoreError> {
        Ok(SessionRecord {
            id: session_id(self.id)?,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            cwd: PathBuf::from(self.cwd),
            provider: self.provider,
            model: self.model,
            system_prompt: self.system_prompt,
            title: self.title,
            parent: self.parent.map(session_id).transpose()?,
            revision: from_db_int(self.revision, "revision")?,
            message_count: from_db_int(self.message_count, "message count")?,
            turn_count: from_db_int(self.turn_count, "turn count")?,
            usage: self.usage.into_usage()?,
        })
    }
}

/// The four token counts of a [`Usage`] as database integers.
struct UsageColumns {
    input: i64,
    output: i64,
    cache_read: i64,
    cache_creation: i64,
}

impl UsageColumns {
    fn from_usage(usage: &Usage) -> Result<Self, StoreError> {
        Ok(Self {
            input: to_db_int(usage.input_tokens)?,
            output: to_db_int(usage.output_tokens)?,
            cache_read: to_db_int(usage.cache_read_input_tokens)?,
            cache_creation: to_db_int(usage.cache_creation_input_tokens)?,
        })
    }

    fn into_usage(self) -> Result<Usage, StoreError> {
        Ok(Usage {
            input_tokens: from_db_int(self.input, "token count")?,
            output_tokens: from_db_int(self.output, "token count")?,
            cache_read_input_tokens: from_db_int(self.cache_read, "token count")?,
            cache_creation_input_tokens: from_db_int(self.cache_creation, "token count")?,
        })
    }
}

/// A session id read from the database.
///
/// Only ids this store generated are ever written, so one that does not
/// parse means the file was changed by something else.
fn session_id(text: String) -> Result<SessionId, StoreError> {
    text.parse()
        .map_err(|_| StoreError::Corrupt(format!("{text:?} is not a valid session id")))
}

/// Turns a count into an SQLite integer, which is signed.
fn to_db_int(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| {
        StoreError::InvalidInput(format!(
            "{value} is too large to store in the session database"
        ))
    })
}

/// Turns an SQLite integer back into a count.
fn from_db_int(value: i64, what: &str) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::Corrupt(format!("a {what} is negative ({value})")))
}

/// A message as the JSON text stored in the database.
fn to_json(message: &Message) -> Result<String, StoreError> {
    serde_json::to_string(message).map_err(|err| {
        StoreError::InvalidInput(format!("the message cannot be saved as JSON: {err}"))
    })
}

/// The name a turn status has in the `turns` table.
fn status_name(status: TurnStatus) -> &'static str {
    match status {
        TurnStatus::Finished => "finished",
        TurnStatus::Failed => "failed",
        TurnStatus::Interrupted => "interrupted",
    }
}

/// The error for a session id that is not in the database.
fn not_found(id: &SessionId) -> StoreError {
    StoreError::NotFound { id: id.to_string() }
}

/// Translates an SQLite error into a [`StoreError`] the user can act on.
fn db_error(err: rusqlite::Error) -> StoreError {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            StoreError::Corrupt(err.to_string())
        }
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => StoreError::Io(format!(
            "another yular process kept the database busy for more than {} seconds ({err})",
            BUSY_TIMEOUT.as_secs()
        )),
        Some(ErrorCode::DiskFull) => StoreError::Io(format!("the disk is full ({err})")),
        Some(ErrorCode::ReadOnly | ErrorCode::PermissionDenied | ErrorCode::CannotOpen) => {
            StoreError::Io(format!(
                "the database file cannot be opened for writing ({err})"
            ))
        }
        _ => StoreError::Io(err.to_string()),
    }
}

/// Creates `dir` and its missing parents, readable by the user only on
/// Unix. An existing directory is left as it is.
fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|err| StoreError::Io(format!("{}: {err}", dir.display())))
}

/// Creates the database file, readable by the user only on Unix, before
/// SQLite opens it. SQLite would create it with the default permissions,
/// usually readable by everyone. The `-wal` and `-shm` files SQLite adds
/// next to it copy the database file's permissions.
///
/// An existing file is opened without being truncated or changed.
///
/// On Windows the file inherits the permissions of its directory, which in
/// the user's profile allow access only to the user and administrators.
fn create_private_file(path: &Path) -> Result<(), StoreError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map(drop)
        .map_err(|err| StoreError::Io(format!("{}: {err}", path.display())))
}

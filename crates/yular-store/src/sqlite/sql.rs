//! Every SQL statement the session database uses, in one place.
//!
//! Parameters are numbered (`?1`, `?2`, ...) so that each statement says
//! which value goes where; the code that runs a statement passes them in that
//! order.

/// The changes that bring a database from one format version to the next.
///
/// `MIGRATIONS[0]` turns an empty database into version 1, `MIGRATIONS[1]`
/// turns version 1 into version 2, and so on. The version a database is at
/// is kept in `PRAGMA user_version`. Never edit a migration once it has been
/// released: databases that already ran it would not run it again. Add a new
/// one at the end instead.
pub(super) const MIGRATIONS: &[&str] = &[
    // Version 1: sessions, their messages and their turns.
    //
    // STRICT tables make SQLite reject a value of the wrong type instead of
    // storing it anyway, so a bug cannot quietly put text into a number
    // column.
    "
    CREATE TABLE sessions (
        id                          TEXT PRIMARY KEY NOT NULL,
        created_at_ms               INTEGER NOT NULL,
        updated_at_ms               INTEGER NOT NULL,
        cwd                         TEXT NOT NULL,
        provider                    TEXT NOT NULL,
        model                       TEXT NOT NULL,
        system_prompt               TEXT NOT NULL,
        title                       TEXT,
        -- Deliberately not a foreign key: deleting a parent must neither
        -- delete its children nor be refused because of them.
        parent_id                   TEXT,
        -- The counts and the usage total are kept here, next to the
        -- session, so that listing sessions never has to read their
        -- messages or turns. Every write that changes the messages or turns
        -- updates them in the same transaction.
        message_count               INTEGER NOT NULL DEFAULT 0,
        turn_count                  INTEGER NOT NULL DEFAULT 0,
        input_tokens                INTEGER NOT NULL DEFAULT 0,
        output_tokens               INTEGER NOT NULL DEFAULT 0,
        cache_read_input_tokens     INTEGER NOT NULL DEFAULT 0,
        cache_creation_input_tokens INTEGER NOT NULL DEFAULT 0
    ) STRICT;

    -- For listing: newest first, overall or within one working directory.
    CREATE INDEX sessions_by_update ON sessions (updated_at_ms DESC, id DESC);
    CREATE INDEX sessions_by_cwd ON sessions (cwd, updated_at_ms DESC, id DESC);

    -- One row per message. `position` counts from 0 within the session.
    CREATE TABLE messages (
        session_id    TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
        position      INTEGER NOT NULL,
        message_json  TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        PRIMARY KEY (session_id, position)
    ) STRICT;

    -- One row per recorded turn. `position` counts from 0 within the session.
    CREATE TABLE turns (
        session_id                  TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
        position                    INTEGER NOT NULL,
        status                      TEXT NOT NULL
                                    CHECK (status IN ('finished', 'failed', 'interrupted')),
        steps                       INTEGER NOT NULL,
        started_at_ms               INTEGER NOT NULL,
        finished_at_ms              INTEGER NOT NULL,
        error                       TEXT,
        input_tokens                INTEGER NOT NULL,
        output_tokens               INTEGER NOT NULL,
        cache_read_input_tokens     INTEGER NOT NULL,
        cache_creation_input_tokens INTEGER NOT NULL,
        PRIMARY KEY (session_id, position)
    ) STRICT;
    ",
    // Version 2: detect message replacements as well as appends.
    "ALTER TABLE sessions ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;",
    // Version 3: a compacted history is replaced as a whole, and the rows it
    // replaces move here instead of being deleted. Each replacement of a
    // session is one `generation`, counting from 0; within it the rows keep
    // the position and creation time they had in `messages`. Only a new
    // table, so databases of version 2 need no other change.
    "
    CREATE TABLE archived_messages (
        session_id     TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
        generation     INTEGER NOT NULL,
        position       INTEGER NOT NULL,
        message_json   TEXT NOT NULL,
        created_at_ms  INTEGER NOT NULL,
        archived_at_ms INTEGER NOT NULL,
        PRIMARY KEY (session_id, generation, position)
    ) STRICT;
    ",
];

// Sessions.
//
// The two statements that read whole session rows select the same columns
// in the same order, which `SessionRow::read` relies on.

pub(super) const INSERT_SESSION: &str = "
    INSERT INTO sessions
        (id, created_at_ms, updated_at_ms, cwd, provider, model, system_prompt, title, parent_id)
    VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

pub(super) const SELECT_SESSION: &str = "
    SELECT id, created_at_ms, updated_at_ms, cwd, provider, model, system_prompt, title,
           parent_id, message_count, turn_count, input_tokens, output_tokens,
           cache_read_input_tokens, cache_creation_input_tokens, revision
    FROM sessions
    WHERE id = ?1";

/// `?1` is the working directory to filter by, or NULL for all sessions;
/// `?2` the most rows to return, where -1 means no limit.
pub(super) const LIST_SESSIONS: &str = "
    SELECT id, created_at_ms, updated_at_ms, cwd, provider, model, system_prompt, title,
           parent_id, message_count, turn_count, input_tokens, output_tokens,
           cache_read_input_tokens, cache_creation_input_tokens, revision
    FROM sessions
    WHERE ?1 IS NULL OR cwd = ?1
    ORDER BY updated_at_ms DESC, id DESC
    LIMIT ?2";

/// `substr` rather than `LIKE`, so that `_` or `%` in what the user typed
/// are not wildcards.
pub(super) const SESSIONS_WITH_PREFIX: &str = "
    SELECT id FROM sessions
    WHERE substr(id, 1, length(?1)) = ?1 OR substr(id, -length(?1)) = ?1
    ORDER BY id";

pub(super) const SELECT_MESSAGE_STATE: &str = "
    SELECT message_count, revision FROM sessions WHERE id = ?1";

pub(super) const SET_MESSAGE_COUNT: &str = "
    UPDATE sessions SET message_count = ?2, updated_at_ms = ?3, revision = ?4 WHERE id = ?1";

pub(super) const SET_REVISION: &str = "
    UPDATE sessions SET updated_at_ms = ?2, revision = ?3 WHERE id = ?1";

/// `?2` says whether to change the title at all, `?3` is the new title
/// (NULL removes it). NULL in `?4` or `?5` keeps the provider or model.
pub(super) const UPDATE_SETTINGS: &str = "
    UPDATE sessions
    SET title = CASE WHEN ?2 THEN ?3 ELSE title END,
        provider = coalesce(?4, provider),
        model = coalesce(?5, model),
        updated_at_ms = ?6
    WHERE id = ?1";

/// Counts the turn and adds its usage to the session's total.
pub(super) const ADD_TURN_TO_SESSION: &str = "
    UPDATE sessions
    SET turn_count = turn_count + 1,
        input_tokens = input_tokens + ?2,
        output_tokens = output_tokens + ?3,
        cache_read_input_tokens = cache_read_input_tokens + ?4,
        cache_creation_input_tokens = cache_creation_input_tokens + ?5,
        updated_at_ms = ?6
    WHERE id = ?1";

/// Adds the cost of a history replacement to the session's total, without
/// counting a turn.
pub(super) const ADD_USAGE_TO_SESSION: &str = "
    UPDATE sessions
    SET input_tokens = input_tokens + ?2,
        output_tokens = output_tokens + ?3,
        cache_read_input_tokens = cache_read_input_tokens + ?4,
        cache_creation_input_tokens = cache_creation_input_tokens + ?5
    WHERE id = ?1";

/// The session's messages, archived messages and turns go with it
/// (`ON DELETE CASCADE`).
pub(super) const DELETE_SESSION: &str = "
    DELETE FROM sessions WHERE id = ?1";

// Messages.

pub(super) const SELECT_MESSAGES: &str = "
    SELECT position, message_json FROM messages
    WHERE session_id = ?1
    ORDER BY position";

pub(super) const INSERT_MESSAGE: &str = "
    INSERT INTO messages (session_id, position, message_json, created_at_ms)
    VALUES (?1, ?2, ?3, ?4)";

pub(super) const REPLACE_MESSAGE: &str = "
    UPDATE messages SET message_json = ?3, created_at_ms = ?4
    WHERE session_id = ?1 AND position = ?2";

pub(super) const DELETE_MESSAGES: &str = "
    DELETE FROM messages WHERE session_id = ?1";

// Archived messages.

pub(super) const NEXT_ARCHIVE_GENERATION: &str = "
    SELECT coalesce(max(generation) + 1, 0) FROM archived_messages WHERE session_id = ?1";

/// Copies every current message of session `?1` into generation `?2` of the
/// archive, archived at time `?3`.
pub(super) const ARCHIVE_MESSAGES: &str = "
    INSERT INTO archived_messages
        (session_id, generation, position, message_json, created_at_ms, archived_at_ms)
    SELECT session_id, ?2, position, message_json, created_at_ms, ?3
    FROM messages WHERE session_id = ?1";

pub(super) const SELECT_ARCHIVED_MESSAGES: &str = "
    SELECT generation, position, message_json, archived_at_ms FROM archived_messages
    WHERE session_id = ?1
    ORDER BY generation, position";

// Turns.

/// The turn's position is the session's turn count before this turn.
pub(super) const INSERT_TURN: &str = "
    INSERT INTO turns
        (session_id, position, status, steps, started_at_ms, finished_at_ms, error,
         input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens)
    SELECT ?1, turn_count, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
    FROM sessions WHERE id = ?1";

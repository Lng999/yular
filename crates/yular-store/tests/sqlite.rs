//! Behaviour only the database store has: the file, its format and its
//! permissions. The behaviour both stores share is in `conformance.rs`.

mod common;

// Reuse the released migration to build a real version-1 database.
#[allow(dead_code)]
#[path = "../src/sqlite/sql.rs"]
mod sql;

use std::path::Path;

use common::*;
use rusqlite::Connection;
use yular_store::{SessionFilter, SessionStore, SqliteStore, StoreError, TurnStatus};

/// The format version this build writes.
const CURRENT_VERSION: i64 = 3;

/// A plain connection to the database file, for looking at or damaging it
/// the way another program could.
fn raw(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

#[test]
fn a_reopened_database_holds_everything_that_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &messages_of_every_kind())
        .unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 7))
        .unwrap();
    let before = store.load_session(&id).unwrap();
    let listed_before = store.list_sessions(&SessionFilter::default()).unwrap();
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.path(), path);
    assert_eq!(store.load_session(&id).unwrap(), before);
    assert_eq!(
        store.list_sessions(&SessionFilter::default()).unwrap(),
        listed_before
    );
    // And the resumed session can be continued.
    store
        .append_messages(&id, before.record.revision, &[text("continue")])
        .unwrap();
}

#[test]
fn a_new_file_gets_the_current_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    drop(SqliteStore::open(&path).unwrap());

    let connection = raw(&path);
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
    let mut tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables.sort();
    assert_eq!(
        tables,
        ["archived_messages", "messages", "sessions", "turns"]
    );

    // Opening again does not migrate twice.
    drop(connection);
    drop(SqliteStore::open(&path).unwrap());
}

#[test]
fn a_database_from_a_newer_yular_is_refused_and_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    {
        let connection = raw(&path);
        connection
            .execute_batch(
                "CREATE TABLE sessions_v99 (id TEXT);
                 INSERT INTO sessions_v99 VALUES ('kept');
                 PRAGMA user_version = 99;",
            )
            .unwrap();
    }
    let bytes_before = std::fs::read(&path).unwrap();
    let files_before = std::fs::read_dir(dir.path()).unwrap().count();

    assert_eq!(
        SqliteStore::open(&path).unwrap_err(),
        StoreError::NewerSchema {
            found: 99,
            supported: CURRENT_VERSION as u32
        }
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes_before);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        files_before,
        "no journal or WAL file was created"
    );
}

#[test]
fn a_file_that_is_not_a_database_is_reported_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    std::fs::write(&path, vec![b'x'; 4096]).unwrap();
    assert!(matches!(
        SqliteStore::open(&path),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn a_damaged_message_row_is_reported_with_its_position() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("a"), text("b"), text("c")])
        .unwrap();

    let damage = |json: &str| {
        raw(&path)
            .execute(
                "UPDATE messages SET message_json = ?1 WHERE session_id = ?2 AND position = 1",
                [json, id.as_str()],
            )
            .unwrap();
    };
    // Not JSON at all, and JSON that is no longer a message.
    for json in ["{not json", r#"{"role":"robot","content":[]}"#] {
        damage(json);
        match store.load_session(&id).unwrap_err() {
            StoreError::Corrupt(reason) => {
                assert!(reason.contains(id.as_str()), "{reason}");
                assert!(reason.contains("position 1"), "{reason}");
            }
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }
    // The other sessions are still readable.
    let other = store.create_session(new_session()).unwrap().id;
    store.load_session(&other).unwrap();
}

#[test]
fn a_missing_message_row_is_reported_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("a"), text("b"), text("c")])
        .unwrap();
    raw(&path)
        .execute(
            "DELETE FROM messages WHERE session_id = ?1 AND position = 1",
            [id.as_str()],
        )
        .unwrap();
    assert!(matches!(
        store.load_session(&id),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn an_append_that_fails_halfway_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store.append_messages(&id, 0, &[text("first")]).unwrap();
    let before = store.load_session(&id).unwrap();

    // Make the database refuse the third message of the next batch, after
    // the first two have been inserted.
    raw(&path)
        .execute_batch(
            "CREATE TRIGGER refuse_position_3 BEFORE INSERT ON messages
             WHEN NEW.position = 3
             BEGIN SELECT RAISE(ABORT, 'refused by test'); END;",
        )
        .unwrap();
    let batch = [text("second"), text("third"), text("fourth"), text("fifth")];
    assert!(matches!(
        store.append_messages(&id, 1, &batch),
        Err(StoreError::Io(_))
    ));
    assert_eq!(store.load_session(&id).unwrap(), before);

    raw(&path)
        .execute_batch("DROP TRIGGER refuse_position_3")
        .unwrap();
    store.append_messages(&id, 1, &batch).unwrap();
    assert_eq!(store.load_session(&id).unwrap().messages.len(), 5);
}

#[test]
fn turns_are_stored_one_row_each() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Failed, 2))
        .unwrap();

    let rows: Vec<(i64, String, Option<String>, i64)> = raw(&path)
        .prepare(
            "SELECT position, status, error, output_tokens FROM turns
             WHERE session_id = ?1 ORDER BY position",
        )
        .unwrap()
        .query_map([id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (0, "finished".to_owned(), None, 2),
            (
                1,
                "failed".to_owned(),
                Some("the provider returned 500".to_owned()),
                4
            ),
        ]
    );
}

#[test]
fn deleting_a_session_deletes_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store.append_messages(&id, 0, &[text("a")]).unwrap();
    store
        .replace_history(&id, 1, &[text("b")], &yular_protocol::Usage::default())
        .unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    store.delete_session(&id).unwrap();

    let connection = raw(&path);
    for table in ["sessions", "messages", "archived_messages", "turns"] {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "rows left in {table}");
    }
}

#[test]
fn a_session_id_that_is_not_valid_is_reported_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    store.create_session(new_session()).unwrap();
    raw(&path)
        .execute("UPDATE sessions SET id = 'not-an-id'", [])
        .unwrap();
    assert!(matches!(
        store.list_sessions(&SessionFilter::default()),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn the_default_path_is_in_a_yular_directory() {
    // Only computes the path; the real directory is never touched by tests.
    let path = SqliteStore::default_path().unwrap();
    assert!(path.ends_with(Path::new("yular").join("sessions.db")));
}

#[test]
fn opening_works_with_a_directory_containing_spaces_and_non_ascii_characters() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("Ünal Öz")
        .join("çalışma 漢字")
        .join("sessions.db");
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.resolve_id(id.as_str()).unwrap(), id);
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_the_directory_and_the_files() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    store.create_session(new_session()).unwrap();

    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(path.parent().unwrap().parent().unwrap()), 0o700);
    assert_eq!(mode(&path), 0o600);
    // SQLite gives its write-ahead log and shared-memory files the
    // database file's permissions.
    let mut side_files = 0;
    for suffix in ["-wal", "-shm"] {
        let side = path.with_file_name(format!("sessions.db{suffix}"));
        if side.exists() {
            side_files += 1;
            assert_eq!(mode(&side), 0o600, "{}", side.display());
        }
    }
    assert!(side_files > 0, "the database uses write-ahead logging");
}

#[test]
fn session_record_does_not_decode_message_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let record = store.create_session(new_session()).unwrap();
    store
        .append_messages(&record.id, 0, &[text("message")])
        .unwrap();
    let expected = store.session_record(&record.id).unwrap();
    raw(&path)
        .execute("UPDATE messages SET message_json = 'invalid'", [])
        .unwrap();
    assert_eq!(store.session_record(&record.id).unwrap(), expected);
    assert!(matches!(
        store.load_session(&record.id),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn a_version_one_database_upgrades_without_losing_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let id = yular_protocol::SessionId::generate();
    let messages = [text("pending"), text("more input")];
    {
        let connection = raw(&path);
        connection.execute_batch(sql::MIGRATIONS[0]).unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        connection
            .execute(
                sql::INSERT_SESSION,
                rusqlite::params![
                    id.as_str(),
                    1000,
                    "/work/project",
                    "anthropic",
                    "test-model",
                    "stored prompt",
                    "saved title",
                    Option::<String>::None
                ],
            )
            .unwrap();
        for (position, message) in messages.iter().enumerate() {
            connection
                .execute(
                    sql::INSERT_MESSAGE,
                    rusqlite::params![
                        id.as_str(),
                        position as i64,
                        serde_json::to_string(message).unwrap(),
                        1000
                    ],
                )
                .unwrap();
        }
        connection
            .execute("UPDATE sessions SET message_count = 2", [])
            .unwrap();
        connection
            .execute(
                sql::INSERT_TURN,
                rusqlite::params![
                    id.as_str(),
                    "failed",
                    1,
                    1000,
                    2000,
                    "network failure",
                    2,
                    3,
                    4,
                    5
                ],
            )
            .unwrap();
        connection.execute("UPDATE sessions SET turn_count = 1, input_tokens = 2, output_tokens = 3, cache_read_input_tokens = 4, cache_creation_input_tokens = 5", []).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.messages, messages);
    assert_eq!(loaded.record.revision, 0);
    assert_eq!(loaded.record.message_count, 2);
    assert_eq!(loaded.record.turn_count, 1);
    assert_eq!(loaded.record.title.as_deref(), Some("saved title"));
    assert_eq!(loaded.record.system_prompt, "stored prompt");
    assert_eq!(
        loaded.record.usage,
        yular_protocol::Usage {
            input_tokens: 2,
            output_tokens: 3,
            cache_read_input_tokens: 4,
            cache_creation_input_tokens: 5,
        }
    );
    let connection = raw(&path);
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        CURRENT_VERSION
    );
    let error: String = connection
        .query_row("SELECT error FROM turns", [], |row| row.get(0))
        .unwrap();
    assert_eq!(error, "network failure");
    assert_eq!(
        store
            .replace_last_message(&id, 0, &text("continued"))
            .unwrap(),
        1
    );
    drop(connection);
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.session_record(&id).unwrap().revision, 1);
}

#[test]
fn a_version_two_database_upgrades_and_can_then_be_compacted() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let id = yular_protocol::SessionId::generate();
    let messages = [text("first"), text("second"), text("third")];
    {
        // Exactly what a released version-2 yular left behind.
        let connection = raw(&path);
        connection.execute_batch(sql::MIGRATIONS[0]).unwrap();
        connection.execute_batch(sql::MIGRATIONS[1]).unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
        connection
            .execute(
                sql::INSERT_SESSION,
                rusqlite::params![
                    id.as_str(),
                    1000,
                    "/work/project",
                    "anthropic",
                    "test-model",
                    "stored prompt",
                    "saved title",
                    Option::<String>::None
                ],
            )
            .unwrap();
        for (position, message) in messages.iter().enumerate() {
            connection
                .execute(
                    sql::INSERT_MESSAGE,
                    rusqlite::params![
                        id.as_str(),
                        position as i64,
                        serde_json::to_string(message).unwrap(),
                        1000
                    ],
                )
                .unwrap();
        }
        connection
            .execute("UPDATE sessions SET message_count = 3, revision = 7", [])
            .unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();
    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.messages, messages);
    assert_eq!(loaded.record.revision, 7);
    assert!(store.archived_histories(&id).unwrap().is_empty());
    assert_eq!(
        raw(&path)
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        CURRENT_VERSION
    );

    let compacted = [text("summary"), text("third")];
    let usage = yular_protocol::Usage {
        input_tokens: 10,
        output_tokens: 2,
        ..yular_protocol::Usage::default()
    };
    assert_eq!(
        store.replace_history(&id, 7, &compacted, &usage).unwrap(),
        8
    );
    drop(store);

    // A reopened store gives the compacted history, and the archive still
    // holds every replaced row with its original creation time.
    let reopened = SqliteStore::open(&path).unwrap();
    let loaded = reopened.load_session(&id).unwrap();
    assert_eq!(loaded.messages, compacted);
    assert_eq!(loaded.record.message_count, 2);
    assert_eq!(loaded.record.usage, usage);
    assert_eq!(
        reopened.archived_histories(&id).unwrap()[0].messages,
        messages
    );
    let created: Vec<i64> = raw(&path)
        .prepare("SELECT created_at_ms FROM archived_messages ORDER BY position")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(created, [1000, 1000, 1000]);
}

#[test]
fn a_history_replacement_that_fails_halfway_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store = SqliteStore::open(&path).unwrap();
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("a"), text("b"), text("c")])
        .unwrap();
    let before = store.load_session(&id).unwrap();

    // The old rows are archived and deleted, and the first new one is
    // inserted, before the database refuses the second.
    raw(&path)
        .execute_batch(
            "CREATE TRIGGER refuse_position_1 BEFORE INSERT ON messages
             WHEN NEW.position = 1
             BEGIN SELECT RAISE(ABORT, 'refused by test'); END;",
        )
        .unwrap();
    let usage = yular_protocol::Usage {
        input_tokens: 5,
        ..yular_protocol::Usage::default()
    };
    assert!(matches!(
        store.replace_history(&id, 1, &[text("summary"), text("c")], &usage),
        Err(StoreError::Io(_))
    ));
    assert_eq!(store.load_session(&id).unwrap(), before);
    assert!(store.archived_histories(&id).unwrap().is_empty());

    raw(&path)
        .execute_batch("DROP TRIGGER refuse_position_1")
        .unwrap();
    store
        .replace_history(&id, 1, &[text("summary"), text("c")], &usage)
        .unwrap();
    assert_eq!(store.archived_histories(&id).unwrap().len(), 1);
}

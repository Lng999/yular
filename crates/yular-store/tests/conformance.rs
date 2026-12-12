//! The behaviour every `SessionStore` must have.
//!
//! Each test below is a function that takes a [`Fixture`]. The macro at the
//! end runs every one of them against both `MemoryStore` and `SqliteStore`,
//! so the two cannot drift apart: a test added here checks both.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use common::*;
use yular_protocol::{Message, SessionId, Usage};
use yular_store::{
    MIN_PREFIX_LEN, NewSession, SessionFilter, SessionUpdate, StoreError, TurnStatus,
};

fn creating_returns_an_empty_session_with_what_was_given(fixture: &Fixture) {
    let store = &fixture.store;
    let parent = store.create_session(new_session()).unwrap();
    let record = store
        .create_session(NewSession {
            title: Some("Fix the parser".to_owned()),
            parent: Some(parent.id.clone()),
            ..new_session()
        })
        .unwrap();

    assert_ne!(record.id, parent.id);
    assert!(record.id.as_str().parse::<SessionId>().is_ok());
    assert_eq!(record.cwd, Path::new("/work/project"));
    assert_eq!(record.provider, "anthropic");
    assert_eq!(record.model, "test-model");
    assert_eq!(record.system_prompt, "You are a helpful assistant.");
    assert_eq!(record.title.as_deref(), Some("Fix the parser"));
    assert_eq!(record.parent.as_ref(), Some(&parent.id));
    assert_eq!(record.revision, 0);
    assert_eq!(record.message_count, 0);
    assert_eq!(record.turn_count, 0);
    assert_eq!(record.usage, Usage::default());
    assert_eq!(record.created_at_ms, record.updated_at_ms);
    assert!(
        record.created_at_ms > 1_700_000_000_000,
        "a Unix time in milliseconds"
    );

    let loaded = store.load_session(&record.id).unwrap();
    assert_eq!(loaded.record, record);
    assert!(loaded.messages.is_empty());
}

fn loading_a_missing_session_is_not_found(fixture: &Fixture) {
    let missing = SessionId::generate();
    assert_eq!(
        fixture.store.load_session(&missing).unwrap_err(),
        StoreError::NotFound {
            id: missing.to_string()
        }
    );
}

fn messages_of_every_kind_round_trip(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    let messages = messages_of_every_kind();
    store.append_messages(&id, 0, &messages).unwrap();

    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.messages, messages);
    assert_eq!(loaded.record.message_count, messages.len() as u64);
}

fn many_appends_keep_their_order(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    let mut expected = Vec::new();
    let mut revision = 0;
    // Batches of 1 to 4 messages, 300 messages in all.
    while expected.len() < 300 {
        let batch: Vec<Message> = (0..expected.len() % 4 + 1)
            .map(|offset| text(&format!("message {}", expected.len() + offset)))
            .collect();
        revision = store.append_messages(&id, revision, &batch).unwrap();
        expected.extend(batch);
    }
    assert_eq!(store.load_session(&id).unwrap().messages, expected);
}

fn appending_checks_the_expected_revision(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("a"), text("b")])
        .unwrap();
    let before = store.load_session(&id).unwrap();

    for wrong in [0, 2, 3] {
        assert_eq!(
            store.append_messages(&id, wrong, &[text("c")]).unwrap_err(),
            StoreError::Conflict {
                expected: wrong,
                actual: 1
            }
        );
    }
    // A failed append leaves the session exactly as it was, including the
    // time of its last write.
    assert_eq!(store.load_session(&id).unwrap(), before);
}

fn appending_to_a_missing_session_is_not_found(fixture: &Fixture) {
    let missing = SessionId::generate();
    assert!(matches!(
        fixture.store.append_messages(&missing, 0, &[text("a")]),
        Err(StoreError::NotFound { .. })
    ));
}

fn appending_nothing_only_checks_the_revision(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store.append_messages(&id, 0, &[text("a")]).unwrap();
    let before = store.load_session(&id).unwrap();
    next_millisecond();

    assert_eq!(store.append_messages(&id, 1, &[]).unwrap(), 1);
    assert_eq!(store.load_session(&id).unwrap(), before);
    assert!(matches!(
        store.append_messages(&id, 0, &[]),
        Err(StoreError::Conflict {
            expected: 0,
            actual: 1
        })
    ));
}

fn the_last_message_can_be_replaced(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("first"), text("second")])
        .unwrap();

    store
        .replace_last_message(&id, 1, &text("second, merged with more input"))
        .unwrap();
    let loaded = store.load_session(&id).unwrap();
    assert_eq!(
        loaded.messages,
        [text("first"), text("second, merged with more input")]
    );
    assert_eq!(loaded.record.message_count, 2);

    // Appending afterwards continues after the replaced message.
    store.append_messages(&id, 2, &[text("third")]).unwrap();
    assert_eq!(store.load_session(&id).unwrap().messages.len(), 3);
}

fn replacing_checks_the_expected_revision(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store.append_messages(&id, 0, &[text("a")]).unwrap();
    let before = store.load_session(&id).unwrap();

    assert_eq!(
        store.replace_last_message(&id, 2, &text("b")).unwrap_err(),
        StoreError::Conflict {
            expected: 2,
            actual: 1
        }
    );
    assert_eq!(store.load_session(&id).unwrap(), before);
}

fn replacing_in_an_empty_session_is_an_error(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    assert!(matches!(
        store.replace_last_message(&id, 0, &text("a")),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(store.load_session(&id).unwrap().messages.is_empty());
    assert!(matches!(
        store.replace_last_message(&SessionId::generate(), 0, &text("a")),
        Err(StoreError::NotFound { .. })
    ));
}

/// The usage of a history replacement in these tests.
fn summary_usage() -> Usage {
    Usage {
        input_tokens: 1000,
        output_tokens: 200,
        cache_read_input_tokens: 30,
        cache_creation_input_tokens: 4,
    }
}

fn replacing_the_history_archives_the_messages_it_replaces(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    let original = messages_of_every_kind();
    store.append_messages(&id, 0, &original).unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    let before = store.session_record(&id).unwrap();

    let compacted = [text("summary of the conversation"), text("latest input")];
    assert_eq!(
        store
            .replace_history(&id, 1, &compacted, &summary_usage())
            .unwrap(),
        2
    );

    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.messages, compacted);
    assert_eq!(loaded.record.message_count, 2);
    assert_eq!(loaded.record.revision, 2);
    // The cost of the summary counts towards the session, but is no turn.
    assert_eq!(loaded.record.turn_count, before.turn_count);
    let mut usage = before.usage;
    usage.add(&summary_usage());
    assert_eq!(loaded.record.usage, usage);

    let archive = store.archived_histories(&id).unwrap();
    assert_eq!(archive.len(), 1);
    assert_eq!(archive[0].messages, original);
    assert!(archive[0].archived_at_ms >= before.updated_at_ms);

    // The history goes on after the replacement.
    store.append_messages(&id, 2, &[text("more")]).unwrap();
    assert_eq!(
        store.load_session(&id).unwrap().messages,
        [
            text("summary of the conversation"),
            text("latest input"),
            text("more")
        ]
    );

    // A second replacement archives the first one's result, after it.
    store
        .replace_history(&id, 3, &[text("second summary")], &Usage::default())
        .unwrap();
    let archive = store.archived_histories(&id).unwrap();
    assert_eq!(archive.len(), 2);
    assert_eq!(archive[0].messages, original);
    assert_eq!(
        archive[1].messages,
        [
            text("summary of the conversation"),
            text("latest input"),
            text("more")
        ]
    );
    assert_eq!(
        store.load_session(&id).unwrap().messages,
        [text("second summary")]
    );
}

fn replacing_the_history_checks_the_expected_revision(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store
        .append_messages(&id, 0, &[text("a"), text("b")])
        .unwrap();
    let before = store.load_session(&id).unwrap();

    for wrong in [0, 2] {
        assert_eq!(
            store
                .replace_history(&id, wrong, &[text("summary")], &summary_usage())
                .unwrap_err(),
            StoreError::Conflict {
                expected: wrong,
                actual: 1
            }
        );
    }
    // Nothing changed: not the history, not the usage, not the archive.
    assert_eq!(store.load_session(&id).unwrap(), before);
    assert!(store.archived_histories(&id).unwrap().is_empty());
}

fn replacing_the_history_of_a_missing_session_is_not_found(fixture: &Fixture) {
    let missing = SessionId::generate();
    assert!(matches!(
        fixture
            .store
            .replace_history(&missing, 0, &[text("a")], &Usage::default()),
        Err(StoreError::NotFound { .. })
    ));
    assert!(matches!(
        fixture.store.archived_histories(&missing),
        Err(StoreError::NotFound { .. })
    ));
}

fn replacing_an_empty_history_archives_nothing(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    assert!(store.archived_histories(&id).unwrap().is_empty());
    assert_eq!(
        store
            .replace_history(&id, 0, &[text("a")], &Usage::default())
            .unwrap(),
        1
    );
    assert!(store.archived_histories(&id).unwrap().is_empty());
    assert_eq!(store.load_session(&id).unwrap().messages, [text("a")]);
}

fn a_second_handle_sees_a_replaced_history_and_its_archive(fixture: &Fixture) {
    let first = &fixture.store;
    let id = first.create_session(new_session()).unwrap().id;
    first
        .append_messages(&id, 0, &[text("a"), text("b"), text("c")])
        .unwrap();
    first
        .replace_history(&id, 1, &[text("summary"), text("c")], &summary_usage())
        .unwrap();

    let second = fixture.second_handle();
    let loaded = second.load_session(&id).unwrap();
    assert_eq!(loaded.messages, [text("summary"), text("c")]);
    assert_eq!(loaded.record.revision, 2);
    assert_eq!(
        second.archived_histories(&id).unwrap()[0].messages,
        [text("a"), text("b"), text("c")]
    );
    // A handle that has not seen the replacement cannot write over it.
    assert_eq!(
        second
            .append_messages(&id, 1, &[text("stale")])
            .unwrap_err(),
        StoreError::Conflict {
            expected: 1,
            actual: 2
        }
    );
    assert_eq!(
        second
            .replace_history(&id, 1, &[text("stale")], &Usage::default())
            .unwrap_err(),
        StoreError::Conflict {
            expected: 1,
            actual: 2
        }
    );
    assert_eq!(first.load_session(&id).unwrap(), loaded);
}

fn turns_add_up_their_usage(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Failed, 10))
        .unwrap();
    store
        .record_turn(&id, &turn(TurnStatus::Interrupted, 100))
        .unwrap();

    let record = store.load_session(&id).unwrap().record;
    assert_eq!(record.turn_count, 3);
    assert_eq!(
        record.usage,
        Usage {
            input_tokens: 111,
            output_tokens: 222,
            cache_read_input_tokens: 333,
            cache_creation_input_tokens: 444,
        }
    );
    // Turns do not touch the history.
    assert_eq!(record.revision, 0);
    assert_eq!(record.message_count, 0);

    assert!(matches!(
        store.record_turn(&SessionId::generate(), &turn(TurnStatus::Finished, 1)),
        Err(StoreError::NotFound { .. })
    ));
}

fn updating_changes_only_the_given_fields(fixture: &Fixture) {
    let store = &fixture.store;
    let created = store
        .create_session(NewSession {
            title: Some("old title".to_owned()),
            ..new_session()
        })
        .unwrap();
    let id = &created.id;

    let updated = store
        .update_session(
            id,
            SessionUpdate {
                model: Some("other-model".to_owned()),
                ..SessionUpdate::default()
            },
        )
        .unwrap();
    assert_eq!(updated.revision, created.revision);
    assert_eq!(updated.model, "other-model");
    assert_eq!(updated.provider, "anthropic");
    assert_eq!(updated.title.as_deref(), Some("old title"));
    assert_eq!(updated.system_prompt, created.system_prompt);

    let updated = store
        .update_session(
            id,
            SessionUpdate {
                title: Some(Some("new title".to_owned())),
                provider: Some("openai".to_owned()),
                model: None,
            },
        )
        .unwrap();
    assert_eq!(updated.title.as_deref(), Some("new title"));
    assert_eq!(updated.provider, "openai");
    assert_eq!(updated.model, "other-model");

    let updated = store
        .update_session(
            id,
            SessionUpdate {
                title: Some(None),
                ..SessionUpdate::default()
            },
        )
        .unwrap();
    assert_eq!(updated.title, None);
    assert_eq!(store.load_session(id).unwrap().record, updated);

    assert!(matches!(
        store.update_session(&SessionId::generate(), SessionUpdate::default()),
        Err(StoreError::NotFound { .. })
    ));
}

fn every_write_moves_the_update_time(fixture: &Fixture) {
    let store = &fixture.store;
    let created = store.create_session(new_session()).unwrap();
    let id = &created.id;
    let mut last = created.updated_at_ms;
    let mut check = |what: &str| {
        let record = store.load_session(id).unwrap().record;
        assert!(record.updated_at_ms > last, "{what} did not move the time");
        assert_eq!(record.created_at_ms, created.created_at_ms);
        last = record.updated_at_ms;
        next_millisecond();
    };
    next_millisecond();

    store.append_messages(id, 0, &[text("a")]).unwrap();
    check("append_messages");
    store.replace_last_message(id, 1, &text("b")).unwrap();
    check("replace_last_message");
    store
        .replace_history(id, 2, &[text("c")], &Usage::default())
        .unwrap();
    check("replace_history");
    store
        .record_turn(id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    check("record_turn");
    store.update_session(id, SessionUpdate::default()).unwrap();
    check("update_session");
}

fn listing_is_newest_first_and_can_be_filtered_and_limited(fixture: &Fixture) {
    let store = &fixture.store;
    let here = Path::new("/work/here");
    let elsewhere = Path::new("/work/elsewhere");
    let first = store.create_session(new_session_in(here)).unwrap().id;
    next_millisecond();
    let second = store.create_session(new_session_in(elsewhere)).unwrap().id;
    next_millisecond();
    let third = store.create_session(new_session_in(here)).unwrap().id;
    next_millisecond();
    // Writing to the oldest session makes it the most recent.
    store.append_messages(&first, 0, &[text("again")]).unwrap();

    let ids = |filter: SessionFilter| -> Vec<SessionId> {
        store
            .list_sessions(&filter)
            .unwrap()
            .into_iter()
            .map(|record| record.id)
            .collect()
    };
    assert_eq!(
        ids(SessionFilter::default()),
        [first.clone(), third.clone(), second.clone()]
    );
    assert_eq!(
        ids(SessionFilter {
            cwd: Some(here.to_path_buf()),
            limit: None
        }),
        [first.clone(), third.clone()]
    );
    assert_eq!(
        ids(SessionFilter {
            cwd: Some(elsewhere.to_path_buf()),
            limit: None
        }),
        vec![second.clone()]
    );
    assert_eq!(
        ids(SessionFilter {
            cwd: None,
            limit: Some(2)
        }),
        [first.clone(), third.clone()]
    );
    assert_eq!(
        ids(SessionFilter {
            cwd: Some(here.to_path_buf()),
            limit: Some(1)
        }),
        vec![first.clone()]
    );
    assert!(
        ids(SessionFilter {
            cwd: None,
            limit: Some(0)
        })
        .is_empty()
    );
    // The filter matches the exact path, not a parent or child of it.
    assert!(
        ids(SessionFilter {
            cwd: Some(PathBuf::from("/work")),
            limit: None
        })
        .is_empty()
    );

    // Listed records are the same as loaded ones.
    let listed = store.list_sessions(&SessionFilter::default()).unwrap();
    assert_eq!(listed[0], store.load_session(&first).unwrap().record);
}

/// The longest common prefix of two ids.
fn common_prefix<'a>(a: &'a SessionId, b: &SessionId) -> &'a str {
    let length = a
        .as_str()
        .bytes()
        .zip(b.as_str().bytes())
        .take_while(|(x, y)| x == y)
        .count();
    &a.as_str()[..length]
}

fn ids_resolve_from_full_ids_and_unique_prefixes(fixture: &Fixture) {
    let store = &fixture.store;
    let a = store.create_session(new_session()).unwrap().id;
    let b = store.create_session(new_session()).unwrap().id;

    assert_eq!(store.resolve_id(a.as_str()).unwrap(), a);
    assert_eq!(
        store.resolve_id(&a.as_str().to_uppercase()).unwrap(),
        a,
        "case does not matter"
    );

    assert_eq!(
        store.session_record(&a).unwrap(),
        store.load_session(&a).unwrap().record
    );
    let suffix = (MIN_PREFIX_LEN..=a.as_str().len())
        .map(|len| &a.as_str()[a.as_str().len() - len..])
        .find(|part| !b.as_str().starts_with(part) && !b.as_str().ends_with(part))
        .unwrap();
    assert_eq!(store.resolve_id(suffix).unwrap(), a);
    assert_eq!(store.resolve_id(&suffix.to_uppercase()).unwrap(), a);

    // Version 7 ids start with the creation time, so two ids created
    // together share a long prefix; one character more than that is unique.
    let shared = common_prefix(&a, &b);
    assert!(shared.len() >= MIN_PREFIX_LEN);
    let unique_a = &a.as_str()[..shared.len() + 1];
    let unique_b = &b.as_str()[..shared.len() + 1];
    assert_eq!(store.resolve_id(unique_a).unwrap(), a);
    assert_eq!(store.resolve_id(unique_b).unwrap(), b);

    match store.resolve_id(shared).unwrap_err() {
        StoreError::Ambiguous { matches } => assert_eq!(matches, [a.clone(), b.clone()]),
        other => panic!("expected Ambiguous, got {other:?}"),
    }
    assert!(matches!(
        store.resolve_id(&a.as_str()[..MIN_PREFIX_LEN - 1]),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        store.resolve_id("zzzzzzzz"),
        Err(StoreError::NotFound { .. })
    ));
    // `_` and `%` are not wildcards.
    assert!(matches!(
        store.resolve_id("____"),
        Err(StoreError::NotFound { .. })
    ));
    assert!(matches!(
        store.resolve_id("%%%%"),
        Err(StoreError::NotFound { .. })
    ));
    let missing = SessionId::generate();
    assert!(matches!(
        store.resolve_id(missing.as_str()),
        Err(StoreError::NotFound { .. })
    ));
}

fn deleting_removes_the_session_but_not_its_children(fixture: &Fixture) {
    let store = &fixture.store;
    let parent = store.create_session(new_session()).unwrap().id;
    store.append_messages(&parent, 0, &[text("a")]).unwrap();
    store
        .record_turn(&parent, &turn(TurnStatus::Finished, 1))
        .unwrap();
    let child = store
        .create_session(NewSession {
            parent: Some(parent.clone()),
            ..new_session()
        })
        .unwrap()
        .id;

    store.delete_session(&parent).unwrap();

    assert!(matches!(
        store.load_session(&parent),
        Err(StoreError::NotFound { .. })
    ));
    assert!(matches!(
        store.delete_session(&parent),
        Err(StoreError::NotFound { .. })
    ));
    let listed = store.list_sessions(&SessionFilter::default()).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, child);
    // The child keeps naming its parent, which no longer exists.
    assert_eq!(listed[0].parent.as_ref(), Some(&parent));
}

fn the_system_prompt_is_kept_byte_for_byte(fixture: &Fixture) {
    let store = &fixture.store;
    let prompt = "  Leading spaces.\r\nWindows line end.\n\tTab.\u{0}NUL.\u{feff}BOM. \
                  Combining: e\u{301} vs \u{e9}. Emoji: 🦀🧪. Trailing spaces.  \n\n";
    let id = store
        .create_session(NewSession {
            system_prompt: prompt.to_owned(),
            ..new_session()
        })
        .unwrap()
        .id;
    let stored = store.load_session(&id).unwrap().record.system_prompt;
    assert_eq!(stored.as_bytes(), prompt.as_bytes());
}

fn working_directories_with_spaces_and_non_ascii_characters_work(fixture: &Fixture) {
    let store = &fixture.store;
    let cwd = if cfg!(windows) {
        PathBuf::from(r"C:\Users\Ünal Öz\My Projects\çalışma 漢字")
    } else {
        PathBuf::from("/home/Ünal Öz/My Projects/çalışma 漢字")
    };
    let id = store.create_session(new_session_in(&cwd)).unwrap().id;
    assert_eq!(store.load_session(&id).unwrap().record.cwd, cwd);
    let listed = store
        .list_sessions(&SessionFilter {
            cwd: Some(cwd.clone()),
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
}

/// Paths are bytes on Unix and need not be valid UTF-8. Such a path is
/// stored lossily, but filtering by it still finds its session.
#[cfg(unix)]
fn working_directories_that_are_not_unicode_are_stored_lossily(fixture: &Fixture) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let store = &fixture.store;
    let cwd = PathBuf::from(OsStr::from_bytes(b"/work/caf\xe9"));
    let id = store.create_session(new_session_in(&cwd)).unwrap().id;
    assert_eq!(
        store.load_session(&id).unwrap().record.cwd,
        Path::new("/work/caf\u{fffd}")
    );
    let listed = store
        .list_sessions(&SessionFilter {
            cwd: Some(cwd),
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.len(), 1);
}

#[cfg(not(unix))]
fn working_directories_that_are_not_unicode_are_stored_lossily(_fixture: &Fixture) {
    // Only Unix lets a test build such a path easily.
}

fn very_large_messages_are_stored_whole(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    // About 8 MB of text with every byte value pattern a JSON encoder has to
    // escape somewhere in it.
    let line = "fn main() { println!(\"\\t\u{1}\"); } // ü 🦀\n";
    let big = line.repeat(8 * 1024 * 1024 / line.len());
    let messages = [text(&big), text("after"), text(&big[..3 * 1024 * 1024])];
    store.append_messages(&id, 0, &messages).unwrap();
    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.messages, messages);
}

fn a_second_handle_sees_the_writes_of_the_first(fixture: &Fixture) {
    let first = &fixture.store;
    let second = fixture.second_handle();
    let id = first.create_session(new_session()).unwrap().id;
    first.append_messages(&id, 0, &[text("a")]).unwrap();
    assert_eq!(second.load_session(&id).unwrap().messages, [text("a")]);
    assert_eq!(second.resolve_id(id.as_str()).unwrap(), id);
}

fn a_handle_with_a_stale_revision_gets_a_conflict(fixture: &Fixture) {
    let first = &fixture.store;
    let second = fixture.second_handle();
    let id = first.create_session(new_session()).unwrap().id;
    // Both open the session while it is empty.
    let seen_by_first = first.load_session(&id).unwrap().record.revision;
    let seen_by_second = second.load_session(&id).unwrap().record.revision;

    first
        .append_messages(&id, seen_by_first, &[text("from first")])
        .unwrap();
    assert_eq!(
        second
            .append_messages(&id, seen_by_second, &[text("from second")])
            .unwrap_err(),
        StoreError::Conflict {
            expected: 0,
            actual: 1
        }
    );
    assert_eq!(
        second
            .replace_last_message(&id, seen_by_second, &text("from second"))
            .unwrap_err(),
        StoreError::Conflict {
            expected: 0,
            actual: 1
        }
    );
    assert_eq!(
        first.load_session(&id).unwrap().messages,
        [text("from first")]
    );
}

fn concurrent_writers_to_different_sessions_do_not_interfere(fixture: &Fixture) {
    let handles = [Arc::clone(&fixture.store), fixture.second_handle()];
    let ids: Vec<SessionId> = (0..4)
        .map(|_| fixture.store.create_session(new_session()).unwrap().id)
        .collect();
    std::thread::scope(|scope| {
        for (index, id) in ids.iter().enumerate() {
            // Two threads per handle, as two processes with two sessions.
            let store = Arc::clone(&handles[index % 2]);
            scope.spawn(move || {
                for count in 0..50 {
                    store
                        .append_messages(id, count, &[text(&format!("{id} {count}"))])
                        .unwrap();
                }
            });
        }
    });
    for id in &ids {
        let expected: Vec<Message> = (0..50)
            .map(|count| text(&format!("{id} {count}")))
            .collect();
        assert_eq!(fixture.store.load_session(id).unwrap().messages, expected);
    }
}

fn concurrent_writers_to_one_session_cannot_both_win(fixture: &Fixture) {
    let id = fixture.store.create_session(new_session()).unwrap().id;
    let handles = [Arc::clone(&fixture.store), fixture.second_handle()];
    let start = Barrier::new(2);
    let results: Vec<Result<u64, StoreError>> = std::thread::scope(|scope| {
        let threads: Vec<_> = handles
            .iter()
            .enumerate()
            .map(|(index, store)| {
                let (id, start) = (&id, &start);
                scope.spawn(move || {
                    start.wait();
                    store.append_messages(id, 0, &[text(&format!("writer {index}"))])
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });

    let won = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(won, 1, "exactly one writer wins: {results:?}");
    assert!(results.contains(&Err(StoreError::Conflict {
        expected: 0,
        actual: 1
    })));
    assert_eq!(fixture.store.load_session(&id).unwrap().messages.len(), 1);
}

fn replacing_pending_input_refuses_a_second_writer(fixture: &Fixture) {
    let first = &fixture.store;
    let second = fixture.second_handle();
    let id = first.create_session(new_session()).unwrap().id;
    assert_eq!(
        first.append_messages(&id, 0, &[text("pending")]).unwrap(),
        1
    );
    let seen_by_first = first.load_session(&id).unwrap();
    let seen_by_second = second.load_session(&id).unwrap();
    let mut merged = seen_by_second.messages[0].clone();
    merged
        .content
        .push(yular_protocol::ContentBlock::text("second input"));
    assert_eq!(
        second
            .replace_last_message(&id, seen_by_second.record.revision, &merged)
            .unwrap(),
        2
    );
    let before = first.load_session(&id).unwrap();
    assert_eq!(
        before.record.message_count,
        seen_by_first.record.message_count
    );
    assert_eq!(
        first.replace_last_message(&id, seen_by_first.record.revision, &text("overwritten")),
        Err(StoreError::Conflict {
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(
        first.append_messages(&id, seen_by_first.record.revision, &[text("stale append")]),
        Err(StoreError::Conflict {
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(first.load_session(&id).unwrap(), before);
}

fn message_writes_advance_once_per_operation(fixture: &Fixture) {
    let store = &fixture.store;
    let id = store.create_session(new_session()).unwrap().id;
    assert_eq!(
        store
            .append_messages(&id, 0, &[text("a"), text("b")])
            .unwrap(),
        1
    );
    assert_eq!(store.session_record(&id).unwrap().revision, 1);
    // Even identical replacements count as writes, so stale writers are refused.
    assert_eq!(store.replace_last_message(&id, 1, &text("b")).unwrap(), 2);
    assert_eq!(store.append_messages(&id, 2, &[]).unwrap(), 2);
    store
        .record_turn(&id, &turn(TurnStatus::Finished, 1))
        .unwrap();
    store.update_session(&id, SessionUpdate::default()).unwrap();
    assert_eq!(store.session_record(&id).unwrap().revision, 2);
    assert_eq!(
        store
            .append_messages(&id, 2, &[text("c"), text("d")])
            .unwrap(),
        3
    );
    assert_eq!(store.load_session(&id).unwrap().record.revision, 3);
}

fn errors_explain_themselves(_fixture: &Fixture) {
    let conflict = StoreError::Conflict {
        expected: 3,
        actual: 5,
    }
    .to_string();
    assert!(conflict.contains("another yular process"), "{conflict}");
    assert!(
        conflict.contains('3') && conflict.contains('5'),
        "{conflict}"
    );
    let newer = StoreError::NewerSchema {
        found: 4,
        supported: 1,
    }
    .to_string();
    assert!(newer.contains("update yular"), "{newer}");
}

/// Runs every test above against both stores.
macro_rules! for_both_stores {
    ($($test:ident),* $(,)?) => {
        mod memory {
            $(
                #[test]
                fn $test() {
                    super::$test(&super::memory_fixture());
                }
            )*
        }
        mod sqlite {
            $(
                #[test]
                fn $test() {
                    super::$test(&super::sqlite_fixture());
                }
            )*
        }
    };
}

for_both_stores!(
    creating_returns_an_empty_session_with_what_was_given,
    loading_a_missing_session_is_not_found,
    messages_of_every_kind_round_trip,
    many_appends_keep_their_order,
    appending_checks_the_expected_revision,
    appending_to_a_missing_session_is_not_found,
    appending_nothing_only_checks_the_revision,
    the_last_message_can_be_replaced,
    replacing_checks_the_expected_revision,
    replacing_in_an_empty_session_is_an_error,
    replacing_the_history_archives_the_messages_it_replaces,
    replacing_the_history_checks_the_expected_revision,
    replacing_the_history_of_a_missing_session_is_not_found,
    replacing_an_empty_history_archives_nothing,
    a_second_handle_sees_a_replaced_history_and_its_archive,
    turns_add_up_their_usage,
    updating_changes_only_the_given_fields,
    every_write_moves_the_update_time,
    listing_is_newest_first_and_can_be_filtered_and_limited,
    ids_resolve_from_full_ids_and_unique_prefixes,
    deleting_removes_the_session_but_not_its_children,
    the_system_prompt_is_kept_byte_for_byte,
    working_directories_with_spaces_and_non_ascii_characters_work,
    working_directories_that_are_not_unicode_are_stored_lossily,
    very_large_messages_are_stored_whole,
    a_second_handle_sees_the_writes_of_the_first,
    a_handle_with_a_stale_revision_gets_a_conflict,
    concurrent_writers_to_different_sessions_do_not_interfere,
    concurrent_writers_to_one_session_cannot_both_win,
    replacing_pending_input_refuses_a_second_writer,
    message_writes_advance_once_per_operation,
    errors_explain_themselves,
);

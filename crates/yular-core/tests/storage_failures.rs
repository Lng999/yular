//! Fault injection at every history/settings/turn write boundary.

mod common;

use common::*;
use std::sync::{Arc, Mutex};
use yular_core::{OpenMode, start_session};
use yular_protocol::*;
use yular_store::*;

#[derive(Default)]
struct FailingStore {
    inner: MemoryStore,
    failure: Mutex<Option<(&'static str, usize)>>,
    conflict: Mutex<bool>,
    turns: Mutex<Vec<TurnRecord>>,
}

impl FailingStore {
    fn arm(&self, operation: &'static str, occurrence: usize) {
        *self.failure.lock().unwrap() = Some((operation, occurrence));
    }
    fn check(&self, operation: &'static str) -> Result<(), StoreError> {
        let mut failure = self.failure.lock().unwrap();
        if let Some((name, remaining)) = failure.as_mut() {
            if *name == operation {
                *remaining -= 1;
                if *remaining == 0 {
                    *failure = None;
                    return Err(StoreError::Io(format!("injected {operation} failure")));
                }
            }
        }
        Ok(())
    }
}

impl SessionStore for FailingStore {
    fn create_session(&self, new: NewSession) -> Result<SessionRecord, StoreError> {
        self.check("create")?;
        self.inner.create_session(new)
    }
    fn session_record(&self, id: &SessionId) -> Result<SessionRecord, StoreError> {
        self.inner.session_record(id)
    }
    fn load_session(&self, id: &SessionId) -> Result<StoredSession, StoreError> {
        self.check("load")?;
        self.inner.load_session(id)
    }
    fn append_messages(
        &self,
        id: &SessionId,
        expected: u64,
        messages: &[Message],
    ) -> Result<u64, StoreError> {
        self.check("append")?;
        if std::mem::take(&mut *self.conflict.lock().unwrap()) {
            self.inner
                .append_messages(id, expected, &[Message::user_text("another process")])?;
        }
        self.inner.append_messages(id, expected, messages)
    }
    fn replace_last_message(
        &self,
        id: &SessionId,
        expected: u64,
        message: &Message,
    ) -> Result<u64, StoreError> {
        self.check("replace")?;
        self.inner.replace_last_message(id, expected, message)
    }
    fn replace_history(
        &self,
        id: &SessionId,
        expected: u64,
        messages: &[Message],
        usage: &Usage,
    ) -> Result<u64, StoreError> {
        self.check("compact")?;
        self.inner.replace_history(id, expected, messages, usage)
    }
    fn archived_histories(&self, id: &SessionId) -> Result<Vec<ArchivedHistory>, StoreError> {
        self.inner.archived_histories(id)
    }
    fn record_turn(&self, id: &SessionId, record: &TurnRecord) -> Result<(), StoreError> {
        self.check("record")?;
        self.inner.record_turn(id, record)?;
        self.turns.lock().unwrap().push(record.clone());
        Ok(())
    }
    fn update_session(
        &self,
        id: &SessionId,
        update: SessionUpdate,
    ) -> Result<SessionRecord, StoreError> {
        self.check("update")?;
        self.inner.update_session(id, update)
    }
    fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<SessionRecord>, StoreError> {
        self.inner.list_sessions(filter)
    }
    fn resolve_id(&self, fragment: &str) -> Result<SessionId, StoreError> {
        self.inner.resolve_id(fragment)
    }
    fn delete_session(&self, id: &SessionId) -> Result<(), StoreError> {
        self.inner.delete_session(id)
    }
}

fn assert_store_failure(events: &[EventEnvelope]) {
    // Every ending must follow its start, even when the input was never saved.
    assert!(
        matches!(events[0].event, Event::TurnStarted { .. }),
        "{:?}",
        events[0].event
    );
    assert!(matches!(
        &events.last().unwrap().event,
        Event::TurnFailed {
            error: ErrorInfo {
                kind: ErrorKind::Store,
                ..
            },
            ..
        }
    ));
    assert_eq!(events.iter().filter(|e| terminal(&e.event)).count(), 1);
}

#[tokio::test]
async fn write_failures_roll_back_history_and_later_turns_use_the_durable_checkpoint() {
    for boundary in ["input", "title", "answer", "tools", "replace", "record"] {
        let mut f = Fixture::new(vec![]);
        let store = Arc::new(FailingStore::default());
        f.store = store.clone();
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        if boundary == "replace" {
            f.provider
                .push(Script::Fail(yular_providers::ProviderError::Network(
                    "failed".into(),
                )));
            send(&h, "pending");
            finish(&mut rx).await;
            store.arm("replace", 1);
        } else {
            match boundary {
                "input" => store.arm("append", 1),
                "title" => store.arm("update", 1),
                "answer" => store.arm("append", 2),
                "tools" => store.arm("append", 2),
                "record" => store.arm("record", 1),
                _ => unreachable!(),
            }
        }
        if boundary == "answer" || boundary == "record" {
            f.provider.push(text("answer"));
        }
        if boundary == "tools" {
            f.provider.push(tools(&[("a", "read")]));
        }
        send(&h, "task");
        let events = finish(&mut rx).await;
        assert_store_failure(&events);
        let before = f.history(&h);
        let expected_len = match boundary {
            "input" => 0,
            "record" => 2,
            _ => 1,
        };
        assert_eq!(before.len(), expected_len, "{boundary}");
        if boundary == "record" {
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e.event, Event::Warning { .. }))
            );
            assert_eq!(f.store.session_record(&h.info().id).unwrap().turn_count, 0);
        } else {
            let records = store.turns.lock().unwrap().clone();
            let record = records.last().unwrap();
            assert_eq!(record.status, TurnStatus::Failed);
            assert!(record.error.as_ref().unwrap().contains("injected"));
            assert!(record.finished_at_ms >= record.started_at_ms);
        }
        f.provider.push(text("recovered"));
        send(&h, "next");
        assert!(matches!(
            finish(&mut rx).await.last().unwrap().event,
            Event::TurnFinished { .. }
        ));
        f.history(&h);
        if boundary == "title" {
            assert_eq!(
                store.session_record(&h.info().id).unwrap().title.as_deref(),
                Some("task")
            );
        }
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn create_load_and_model_update_errors_prevent_opening() {
    let mut f = Fixture::new(vec![]);
    let store = Arc::new(FailingStore::default());
    f.store = store.clone();
    store.arm("create", 1);
    assert!(start_session(f.setup(OpenMode::New)).await.is_err());
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    close(&h, &mut rx).await;
    store.arm("load", 1);
    assert!(
        start_session(f.setup(OpenMode::Resume(id.clone())))
            .await
            .is_err()
    );
    let mut setup = f.setup(OpenMode::Resume(id.clone()));
    setup.model = Some("changed".into());
    store.arm("update", 1);
    assert!(start_session(setup).await.is_err());
    assert_eq!(store.session_record(&id).unwrap().model, "fake-default");
}

#[tokio::test]
async fn conflict_reloads_without_merging_and_requires_reopening() {
    let mut f = Fixture::new(vec![text("reopened")]);
    let store = Arc::new(FailingStore::default());
    f.store = store.clone();
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    *store.conflict.lock().unwrap() = true;
    send(&h, "local input");
    let events = finish(&mut rx).await;
    assert_store_failure(&events);
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!()
    };
    assert!(error.message.contains("reopen"));
    assert_eq!(f.history(&h), [Message::user_text("another process")]);
    send(&h, "do not merge");
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    assert!(f.provider.requests.lock().unwrap().is_empty());
    close(&h, &mut rx).await;
    let h = f.open(OpenMode::Resume(id)).await;
    let mut rx = h.subscribe();
    send(&h, "now continue");
    finish(&mut rx).await;
    f.history(&h);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_store_failure_while_compacting_keeps_the_saved_history_and_the_session_usable() {
    let mut f = Fixture::new(vec![text("one"), text("summary"), text("two")]);
    let store = Arc::new(FailingStore::default());
    f.store = store.clone();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    let before = f.history(&h);

    store.arm("compact", 1);
    h.send(Command::Compact).unwrap();
    let events = until(&mut rx, |event| {
        matches!(
            event,
            Event::CompactionFinished { .. }
                | Event::CompactionFailed { .. }
                | Event::CompactionInterrupted { .. }
        )
    })
    .await;
    let Event::CompactionFailed { error, usage, .. } = &events.last().unwrap().event else {
        panic!("{events:?}");
    };
    assert_eq!(error.kind, ErrorKind::Store);
    assert!(error.message.contains("injected compact failure"));
    // The summary was paid for, even though it could not be saved.
    assert_eq!(*usage, common::usage());
    assert_eq!(f.history(&h), before);
    assert!(store.archived_histories(&h.info().id).unwrap().is_empty());

    // The actor reloaded the saved history; the next turn continues from it.
    send(&h, "second");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    let sent = f
        .provider
        .requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .messages
        .len();
    assert_eq!(sent, before.len() + 1);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_summary_records_status_steps_usage_and_times_after_each_ending() {
    let mut f = Fixture::new(vec![
        text("ok"),
        Script::Fail(yular_providers::ProviderError::Auth("no".into())),
        Script::StallStream,
    ]);
    let store = Arc::new(FailingStore::default());
    f.store = store.clone();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "one");
    finish(&mut rx).await;
    send(&h, "two");
    finish(&mut rx).await;
    send(&h, "three");
    until(&mut rx, |e| matches!(e, Event::TextDelta { .. })).await;
    h.send(Command::Interrupt).unwrap();
    finish(&mut rx).await;
    let records = store.turns.lock().unwrap().clone();
    assert_eq!(
        records
            .iter()
            .map(|record| record.status)
            .collect::<Vec<_>>(),
        [
            TurnStatus::Finished,
            TurnStatus::Failed,
            TurnStatus::Interrupted
        ]
    );
    assert_eq!(records[0].usage, usage());
    assert_eq!(records[1].usage, Usage::default());
    assert!(records[1].error.as_ref().unwrap().contains("no"));
    assert!(
        records
            .iter()
            .all(|record| record.steps == 1 && record.finished_at_ms >= record.started_at_ms)
    );
    drop(records);
    close(&h, &mut rx).await;
}

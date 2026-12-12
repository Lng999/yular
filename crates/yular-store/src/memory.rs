//! A session store that keeps everything in memory, for tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use yular_protocol::{Message, SessionId, Usage};

use crate::{
    ArchivedHistory, NewSession, SessionFilter, SessionRecord, SessionStore, SessionUpdate,
    StoreError, StoredSession, TurnRecord, cwd_text, next_revision, normalise_prefix,
    nothing_to_replace, now_ms,
};

/// A [`SessionStore`] that keeps sessions in memory and forgets them when
/// dropped.
///
/// It behaves like [`SqliteStore`](crate::SqliteStore) in every way the
/// trait can observe, including the conflict check, so that tests of other
/// crates can use it instead of a database file. Clones of one `Arc` around
/// it play the part of several processes sharing a database.
#[derive(Debug, Default)]
pub struct MemoryStore {
    sessions: Mutex<HashMap<SessionId, Session>>,
}

/// One stored session.
#[derive(Debug)]
struct Session {
    record: SessionRecord,
    messages: Vec<Message>,
    archive: Vec<ArchivedHistory>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Locks the map of sessions.
    fn sessions(&self) -> MutexGuard<'_, HashMap<SessionId, Session>> {
        // A panic while the lock was held cannot leave a session half
        // changed, because every method checks everything before it changes
        // anything; so the data is still good and the poisoning is ignored.
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Looks up a session, or reports it missing.
fn session_mut<'a>(
    sessions: &'a mut HashMap<SessionId, Session>,
    id: &SessionId,
) -> Result<&'a mut Session, StoreError> {
    sessions
        .get_mut(id)
        .ok_or_else(|| StoreError::NotFound { id: id.to_string() })
}

/// Refuses a writer whose revision no longer matches the stored history.
fn check_revision(session: &Session, expected_revision: u64) -> Result<(), StoreError> {
    let actual = session.record.revision;
    if actual == expected_revision {
        Ok(())
    } else {
        Err(StoreError::Conflict {
            expected: expected_revision,
            actual,
        })
    }
}

impl SessionStore for MemoryStore {
    fn create_session(&self, new: NewSession) -> Result<SessionRecord, StoreError> {
        let now = now_ms();
        let record = SessionRecord {
            id: SessionId::generate(),
            created_at_ms: now,
            updated_at_ms: now,
            // Converted to text and back, as the database does, so both
            // stores return the same path.
            cwd: PathBuf::from(cwd_text(&new.cwd)),
            provider: new.provider,
            model: new.model,
            system_prompt: new.system_prompt,
            title: new.title,
            parent: new.parent,
            revision: 0,
            message_count: 0,
            turn_count: 0,
            usage: Usage::default(),
        };
        let session = Session {
            record: record.clone(),
            messages: Vec::new(),
            archive: Vec::new(),
        };
        self.sessions().insert(record.id.clone(), session);
        Ok(record)
    }

    fn session_record(&self, id: &SessionId) -> Result<SessionRecord, StoreError> {
        Ok(session_mut(&mut self.sessions(), id)?.record.clone())
    }

    fn load_session(&self, id: &SessionId) -> Result<StoredSession, StoreError> {
        let mut sessions = self.sessions();
        let session = session_mut(&mut sessions, id)?;
        Ok(StoredSession {
            record: session.record.clone(),
            messages: session.messages.clone(),
        })
    }

    fn append_messages(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
    ) -> Result<u64, StoreError> {
        let mut sessions = self.sessions();
        let session = session_mut(&mut sessions, id)?;
        check_revision(session, expected_revision)?;
        if messages.is_empty() {
            return Ok(session.record.revision);
        }
        let revision = next_revision(session.record.revision)?;
        session.messages.extend_from_slice(messages);
        session.record.message_count = session.messages.len() as u64;
        session.record.updated_at_ms = now_ms();
        session.record.revision = revision;
        Ok(revision)
    }

    fn replace_last_message(
        &self,
        id: &SessionId,
        expected_revision: u64,
        message: &Message,
    ) -> Result<u64, StoreError> {
        let mut sessions = self.sessions();
        let session = session_mut(&mut sessions, id)?;
        check_revision(session, expected_revision)?;
        let revision = next_revision(session.record.revision)?;
        let Some(last) = session.messages.last_mut() else {
            return Err(nothing_to_replace(id));
        };
        *last = message.clone();
        session.record.updated_at_ms = now_ms();
        session.record.revision = revision;
        Ok(revision)
    }

    fn replace_history(
        &self,
        id: &SessionId,
        expected_revision: u64,
        messages: &[Message],
        usage: &Usage,
    ) -> Result<u64, StoreError> {
        let mut sessions = self.sessions();
        let session = session_mut(&mut sessions, id)?;
        check_revision(session, expected_revision)?;
        let revision = next_revision(session.record.revision)?;
        let now = now_ms();
        let replaced = std::mem::replace(&mut session.messages, messages.to_vec());
        // As in the database, where an archived history is its rows: an
        // empty history leaves nothing to archive.
        if !replaced.is_empty() {
            session.archive.push(ArchivedHistory {
                archived_at_ms: now,
                messages: replaced,
            });
        }
        session.record.message_count = session.messages.len() as u64;
        session.record.usage.add(usage);
        session.record.updated_at_ms = now;
        session.record.revision = revision;
        Ok(revision)
    }

    fn archived_histories(&self, id: &SessionId) -> Result<Vec<ArchivedHistory>, StoreError> {
        Ok(session_mut(&mut self.sessions(), id)?.archive.clone())
    }

    fn record_turn(&self, id: &SessionId, turn: &TurnRecord) -> Result<(), StoreError> {
        let mut sessions = self.sessions();
        let session = session_mut(&mut sessions, id)?;
        // Only the totals are observable through the trait, so the turn
        // itself is not kept.
        session.record.turn_count += 1;
        session.record.usage.add(&turn.usage);
        session.record.updated_at_ms = now_ms();
        Ok(())
    }

    fn update_session(
        &self,
        id: &SessionId,
        update: SessionUpdate,
    ) -> Result<SessionRecord, StoreError> {
        let mut sessions = self.sessions();
        let record = &mut session_mut(&mut sessions, id)?.record;
        if let Some(title) = update.title {
            record.title = title;
        }
        if let Some(provider) = update.provider {
            record.provider = provider;
        }
        if let Some(model) = update.model {
            record.model = model;
        }
        record.updated_at_ms = now_ms();
        Ok(record.clone())
    }

    fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<SessionRecord>, StoreError> {
        let cwd = filter.cwd.as_deref().map(cwd_text);
        let mut records: Vec<SessionRecord> = self
            .sessions()
            .values()
            .filter(|session| match &cwd {
                Some(cwd) => cwd_text(&session.record.cwd) == *cwd,
                None => true,
            })
            .map(|session| session.record.clone())
            .collect();
        // Newest first; the id breaks ties between writes in the same
        // millisecond, as in the database.
        records.sort_by(|a, b| (b.updated_at_ms, &b.id).cmp(&(a.updated_at_ms, &a.id)));
        if let Some(limit) = filter.limit {
            records.truncate(limit);
        }
        Ok(records)
    }

    fn resolve_id(&self, prefix: &str) -> Result<SessionId, StoreError> {
        let prefix = normalise_prefix(prefix)?;
        let mut matches: Vec<SessionId> = self
            .sessions()
            .keys()
            .filter(|id| id.as_str().starts_with(&prefix) || id.as_str().ends_with(&prefix))
            .cloned()
            .collect();
        matches.sort();
        match matches.len() {
            0 => Err(StoreError::NotFound { id: prefix }),
            1 => Ok(matches.remove(0)),
            _ => Err(StoreError::Ambiguous { matches }),
        }
    }

    fn delete_session(&self, id: &SessionId) -> Result<(), StoreError> {
        match self.sessions().remove(id) {
            Some(_) => Ok(()),
            None => Err(StoreError::NotFound { id: id.to_string() }),
        }
    }
}

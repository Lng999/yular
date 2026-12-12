//! Opening, subscriptions and the idle/running command boundary.

use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use yular_permissions::Engine;
use yular_protocol::{
    Command, CompactionTrigger, Event, EventEnvelope, Message, SessionId, ToolSpec,
    validate_history,
};
use yular_store::{
    NewSession, SessionRecord, SessionStore, SessionUpdate, StoreError, StoredSession,
};

use crate::compaction::Outcome;
use crate::control::{Activity, Control};
use crate::{
    CoreError, OpenMode, SessionClosed, SessionInfo, SessionSetup, instructions,
    normalise_canonical_path, permissions,
};

/// A clonable command port and opening-time information for one actor.
///
/// Dropping the last handle has the same effect as sending Shutdown. Event
/// receivers do not keep the actor alive. Subscriptions have unbounded buffers;
/// front ends must drain them or drop receivers they no longer use.
#[derive(Clone)]
pub struct SessionHandle {
    info: Arc<SessionInfo>,
    commands: mpsc::UnboundedSender<Command>,
    hub: Arc<Hub>,
    ended: watch::Receiver<bool>,
}

impl SessionHandle {
    /// The immutable information captured when the actor opened.
    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    /// Submit a command without waiting for its result, which arrives as events.
    pub fn send(&self, command: Command) -> Result<(), SessionClosed> {
        self.commands.send(command).map_err(|_| SessionClosed)
    }

    /// Receive future events only; all subscribers share sequence numbers.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<EventEnvelope> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.hub.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.closed {
            state.subscribers.push(sender);
        }
        receiver
    }

    /// Wait until the actor has saved its ending and closed all subscribers.
    pub async fn closed(&self) {
        let mut ended = self.ended.clone();
        while !*ended.borrow_and_update() {
            if ended.changed().await.is_err() {
                break;
            }
        }
    }
}

pub(crate) struct Hub {
    id: SessionId,
    state: Mutex<HubState>,
}

struct HubState {
    seq: u64,
    subscribers: Vec<mpsc::UnboundedSender<EventEnvelope>>,
    closed: bool,
}

impl Hub {
    pub(crate) fn emit(&self, event: Event) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.seq += 1;
        let envelope = EventEnvelope {
            session_id: self.id.clone(),
            seq: state.seq,
            event,
        };
        state
            .subscribers
            .retain(|subscriber| subscriber.send(envelope.clone()).is_ok());
    }
}

/// Also closes observers if an unexpected panic unwinds the owner task.
struct CloseOnDrop {
    hub: Arc<Hub>,
    ended: watch::Sender<bool>,
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let mut state = self.hub.state.lock().unwrap_or_else(|p| p.into_inner());
        state.closed = true;
        state.subscribers.clear();
        let _ = self.ended.send(true);
    }
}

pub(crate) struct Actor {
    pub setup: SessionSetup,
    pub record: SessionRecord,
    pub history: Vec<Message>,
    // Metadata updates may return a newer record; only history writes or
    // a reload may advance the revision attached to this history snapshot.
    pub revision: u64,
    pub engine: Engine,
    pub specs: Vec<ToolSpec>,
    pub control: Control,
    pub next_turn: u64,
    /// The whole input of the last model call that completed, as the
    /// provider counted it: the only real measure of how full the context
    /// is. Unknown after opening and after a compaction.
    pub last_input_tokens: Option<u64>,
    // A conflict must never be merged. A reload failure also makes further
    // calls unsafe because the current saved state cannot be established.
    pub unavailable: bool,
}

pub(crate) async fn start(setup: SessionSetup) -> Result<SessionHandle, CoreError> {
    if !setup.dirs.config_dir.is_absolute() || !setup.dirs.data_dir.is_absolute() {
        return Err(CoreError::Setup(
            "yular directories must be absolute paths".into(),
        ));
    }
    let store = setup.store.clone();
    let open = setup.open.clone();
    let cwd = setup.cwd.clone();
    let model = setup.model.clone();
    let provider = setup.provider.id().to_owned();
    let default_model = setup.provider.default_model().to_owned();
    let mut dirs = setup.dirs.clone();
    let allow_all = setup.allow_all;
    let (stored, revision, info, engine) = tokio::task::spawn_blocking(move || {
        dirs.config_dir = resolve_directory(&dirs.config_dir)?;
        dirs.data_dir = resolve_directory(&dirs.data_dir)?;
        let resumed = matches!(open, OpenMode::Resume(_));
        let mut files = Vec::new();
        let mut warnings = Vec::new();
        let mut stored = match open {
            OpenMode::New => {
                let cwd = cwd.canonicalize().map_err(|e| CoreError::Setup(format!("cannot open working directory: {e}")))?;
                let cwd = normalise_canonical_path(&cwd);
                if cwd.to_str().is_none() {
                    return Err(CoreError::Setup("the working directory must be valid Unicode so it can be stored without losing its spelling".into()));
                }
                if !cwd.is_dir() {
                    return Err(CoreError::Setup("the working directory is not a directory".into()));
                }
                let root = instructions::project_root(&cwd);
                let loaded = instructions::load(&cwd, &root, &dirs.config_dir);
                files = loaded.files;
                warnings = loaded.warnings;
                // Permissions must load before creating anything in the store,
                // so a broken deny rule cannot leave a usable new session.
                let (engine, engine_warnings) = permissions::load(&root, &dirs, allow_all)?;
                warnings.extend(engine_warnings);
                let record = store.create_session(NewSession {
                    cwd, provider, model: model.unwrap_or(default_model),
                    system_prompt: loaded.prompt, title: None, parent: None,
                })?;
                let info = opening_info(&record, root, false, files, warnings);
                return Ok((StoredSession { record, messages: Vec::new() }, 0, info, engine));
            }
            OpenMode::Resume(id) => store.load_session(&id)?,
        };
        stored.record.cwd = normalise_canonical_path(&stored.record.cwd);
        if !stored.messages.is_empty() {
            validate_history(&stored.messages)?;
        }
        if stored.record.message_count != stored.messages.len() as u64 {
            return Err(CoreError::Setup("the saved message count does not match its history".into()));
        }
        if !stored.record.cwd.is_dir() {
            return Err(CoreError::Setup("the saved working directory no longer exists".into()));
        }
        if model.is_none() && stored.record.provider != provider {
            return Err(CoreError::Setup("the saved session uses a different provider; select it or explicitly select a model to change providers".into()));
        }
        let root = instructions::project_root(&stored.record.cwd);
        let (engine, engine_warnings) = permissions::load(&root, &dirs, allow_all)?;
        warnings.extend(engine_warnings);
        let revision = stored.record.revision;
        if let Some(model) = model {
            stored.record = store.update_session(&stored.record.id, SessionUpdate {
                provider: Some(provider), model: Some(model), ..SessionUpdate::default()
            })?;
        }
        stored.record.cwd = normalise_canonical_path(&stored.record.cwd);
        let info = opening_info(&stored.record, root, resumed, files, warnings);
        Ok::<_, CoreError>((stored, revision, info, engine))
    }).await.map_err(|e| CoreError::Setup(format!("session setup worker failed: {e}")))??;

    let info = Arc::new(info);
    let hub = Arc::new(Hub {
        id: info.id.clone(),
        state: Mutex::new(HubState {
            seq: 0,
            subscribers: Vec::new(),
            closed: false,
        }),
    });
    let (commands, receiver) = mpsc::unbounded_channel();
    let (ended, ended_rx) = watch::channel(false);
    let guard = CloseOnDrop {
        hub: hub.clone(),
        ended,
    };
    let actor = Actor {
        next_turn: stored.record.turn_count + 1,
        revision,
        record: stored.record,
        history: stored.messages,
        engine,
        specs: setup.tools.iter().map(|tool| tool.spec()).collect(),
        setup,
        control: Control::new(receiver, hub.clone()),
        last_input_tokens: None,
        unavailable: false,
    };
    tokio::spawn(async move {
        let _guard = guard;
        actor.run().await;
    });
    Ok(SessionHandle {
        info,
        commands,
        hub,
        ended: ended_rx,
    })
}

fn opening_info(
    record: &SessionRecord,
    project_root: std::path::PathBuf,
    resumed: bool,
    instruction_files: Vec<std::path::PathBuf>,
    warnings: Vec<String>,
) -> SessionInfo {
    SessionInfo {
        id: record.id.clone(),
        cwd: record.cwd.clone(),
        project_root,
        provider: record.provider.clone(),
        model: record.model.clone(),
        resumed,
        message_count: record.message_count,
        instruction_files,
        warnings,
    }
}

impl Actor {
    async fn run(mut self) {
        while let Some(command) = self.control.receiver.recv().await {
            match command {
                Command::SendInput { text: _ } if self.unavailable => {
                    self.control
                        .reject("the session must be reopened before sending more input");
                }
                Command::SendInput { text } if text.trim().is_empty() => {
                    self.control.reject("input must contain visible text");
                }
                Command::SendInput { text } => {
                    self.control.begin(Activity::Turn);
                    self.run_turn(text).await;
                    if self.control.shutdown {
                        break;
                    }
                }
                Command::Compact if self.unavailable => {
                    self.control
                        .reject("the session must be reopened before it can be compacted");
                }
                Command::Compact => {
                    self.control.begin(Activity::Compaction);
                    // Compacting outside a turn is no turn: the compaction
                    // events alone report it.
                    if let Outcome::Nothing = self.compact(CompactionTrigger::Manual).await {
                        self.control.reject(
                            "there is nothing to compact yet: the conversation is still short",
                        );
                    }
                    if self.control.shutdown {
                        break;
                    }
                }
                Command::ResolveApproval { .. } => {
                    self.control.reject("there is no pending approval request")
                }
                Command::Interrupt => {}
                Command::Shutdown => break,
            }
        }
    }

    /// Run store work to completion even after cancellation. Dropping a blocking
    /// write would leave its commit racing the next history decision.
    pub(crate) async fn store<T: Send + 'static>(
        &mut self,
        operation: impl FnOnce(Arc<dyn SessionStore>, SessionId) -> Result<T, StoreError>
        + Send
        + 'static,
    ) -> Result<T, StoreError> {
        let store = self.setup.store.clone();
        let id = self.record.id.clone();
        let worker = tokio::task::spawn_blocking(move || operation(store, id));
        self.control
            .wait(worker, false)
            .await
            .expect("non-interruptible worker always returns")
            .map_err(|e| StoreError::Io(format!("store worker failed: {e}")))?
    }

    pub(crate) async fn store_error(&mut self, error: StoreError) -> yular_protocol::ErrorInfo {
        let conflict = matches!(error, StoreError::Conflict { .. });
        // Normal writes are atomic, so our old history is still correct on
        // failure. Reload additionally handles another writer's conflict.
        self.reload().await;
        self.unavailable |= conflict;
        crate::turn::error_info(yular_protocol::ErrorKind::Store, error.to_string())
    }

    /// Adopt the saved session as the in-memory snapshot. When the saved
    /// state cannot be loaded or is invalid, further turns are refused rather
    /// than run on a history that might differ from what is stored.
    pub(crate) async fn reload(&mut self) {
        match self.store(|store, id| store.load_session(&id)).await {
            Ok(stored)
                if stored.messages.is_empty() || validate_history(&stored.messages).is_ok() =>
            {
                self.revision = stored.record.revision;
                self.history = stored.messages;
                self.record = stored.record;
                self.record.cwd = normalise_canonical_path(&self.record.cwd);
            }
            _ => self.unavailable = true,
        }
    }
}

/// Resolve existing ancestors too, so a data-directory symlink cannot put the
/// grants file inside a repository while its lexical spelling looks external.
fn resolve_directory(path: &std::path::Path) -> Result<std::path::PathBuf, CoreError> {
    match path.canonicalize() {
        Ok(path) => Ok(normalise_canonical_path(&path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| CoreError::Setup(error.to_string()))?;
            let resolved = resolve_directory(parent)?;
            Ok(resolved.join(
                path.file_name()
                    .ok_or_else(|| CoreError::Setup(error.to_string()))?,
            ))
        }
        Err(error) => Err(CoreError::Setup(format!(
            "cannot resolve {}: {error}",
            path.display()
        ))),
    }
}

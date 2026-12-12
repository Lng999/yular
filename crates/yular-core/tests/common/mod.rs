//! Scripted providers, cancellable tools and isolated session fixtures.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use yular_core::{
    CompactionPolicy, OpenMode, RetryPolicy, SessionHandle, SessionSetup, YularDirs, start_session,
};
use yular_protocol::*;
use yular_providers::{Completion, EventStream, Provider, ProviderError, Request, StreamEvent};
use yular_store::{MemoryStore, SessionStore};
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

pub enum Script {
    Stream(Vec<Result<StreamEvent, ProviderError>>),
    Fail(ProviderError),
    StallStart,
    StallStream,
    /// Streams some text, then panics with this message on the next poll.
    Panic(String),
}

pub struct FakeProvider {
    pub scripts: Mutex<VecDeque<Script>>,
    pub requests: Mutex<Vec<Request>>,
    checkpoint: Mutex<Option<(Arc<dyn SessionStore>, SessionId)>>,
}

impl FakeProvider {
    pub fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::new(Vec::new()),
            checkpoint: Mutex::new(None),
        })
    }

    pub fn watch_store(&self, store: Arc<dyn SessionStore>, id: SessionId) {
        *self.checkpoint.lock().unwrap() = Some((store, id));
    }

    pub fn push(&self, script: Script) {
        self.scripts.lock().unwrap().push_back(script);
    }
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn default_model(&self) -> &'static str {
        "fake-default"
    }
    async fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        validate_history(&request.messages).unwrap();
        // A summary call of a compaction sends a transcript, not the
        // history, and offers no tools; every turn's call offers some.
        let turn_call = !request.tools.is_empty();
        if let Some((store, id)) = self
            .checkpoint
            .lock()
            .unwrap()
            .as_ref()
            .filter(|_| turn_call)
        {
            // This comparison runs at every model-call boundary and proves
            // that a later call never races an uncommitted history write.
            assert_eq!(store.load_session(id).unwrap().messages, request.messages);
        }
        self.requests.lock().unwrap().push(request);
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("provider script exhausted");
        match script {
            Script::Stream(events) => Ok(Box::pin(futures::stream::iter(events))),
            Script::Fail(error) => Err(error),
            Script::StallStart => futures::future::pending().await,
            Script::StallStream => Ok(Box::pin(
                futures::stream::iter([Ok(StreamEvent::TextDelta("partial".into()))])
                    .chain(futures::stream::pending()),
            )),
            Script::Panic(message) => Ok(Box::pin(
                futures::stream::iter([Ok(StreamEvent::TextDelta("partial".into()))]).chain(
                    futures::stream::poll_fn(
                        move |_| -> std::task::Poll<Option<Result<StreamEvent, ProviderError>>> {
                            panic!("{message}")
                        },
                    ),
                ),
            )),
        }
    }
}

use futures::StreamExt;

pub fn usage() -> Usage {
    Usage {
        input_tokens: 2,
        output_tokens: 3,
        cache_read_input_tokens: 4,
        cache_creation_input_tokens: 5,
    }
}

pub fn response(content: Vec<ContentBlock>, stop_reason: StopReason) -> Script {
    Script::Stream(vec![
        Ok(StreamEvent::ReasoningDelta("thinking".into())),
        Ok(StreamEvent::Completed(Completion {
            message: Message {
                role: Role::Assistant,
                content,
            },
            stop_reason,
            usage: usage(),
        })),
    ])
}

pub fn text(value: &str) -> Script {
    Script::Stream(vec![
        Ok(StreamEvent::TextDelta(value.into())),
        Ok(StreamEvent::Completed(Completion {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(value)],
            },
            stop_reason: StopReason::EndTurn,
            usage: usage(),
        })),
    ])
}

pub fn call(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse(ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    })
}

pub fn tools(calls: &[(&str, &str)]) -> Script {
    response(
        calls
            .iter()
            .map(|(id, name)| call(id, name, json!({"path":"file", "command":"git status"})))
            .collect(),
        StopReason::ToolUse,
    )
}

pub struct FakeTool {
    pub name: &'static str,
    pub slow: bool,
    pub calls: Mutex<Vec<Value>>,
}

impl FakeTool {
    pub fn new(name: &'static str, slow: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            slow,
            calls: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Tool for FakeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "Test tool".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn is_read_only(&self) -> bool {
        self.name == "read"
    }
    fn summarize(&self, _: &Value) -> String {
        format!("{} file", self.name)
    }
    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        match self.name {
            "read" => Access::Read {
                path: ctx.cwd.join(input["path"].as_str().unwrap_or("file")),
            },
            "write" => Access::Write {
                path: ctx.cwd.join(input["path"].as_str().unwrap_or("file")),
            },
            "shell" => Access::Execute {
                command: input["command"].as_str().unwrap_or("git status").into(),
            },
            _ => Access::Unknown,
        }
    }
    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        self.calls.lock().unwrap().push(input.clone());
        if self.slow {
            ctx.cancel.cancelled().await;
            ToolOutput::cancelled()
        } else if input["fail"] == true {
            ToolOutput::error("tool failed")
        } else {
            ToolOutput::ok("tool output")
        }
    }
}

pub struct Fixture {
    pub temp: tempfile::TempDir,
    pub cwd: std::path::PathBuf,
    pub dirs: YularDirs,
    pub store: Arc<dyn SessionStore>,
    pub provider: Arc<FakeProvider>,
    pub read: Arc<FakeTool>,
    pub write: Arc<FakeTool>,
    pub shell: Arc<FakeTool>,
    /// The compaction policy of sessions opened from now on.
    pub compaction: CompactionPolicy,
}

impl Fixture {
    pub fn new(scripts: Vec<Script>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        let cwd = yular_core::normalise_canonical_path(&cwd.canonicalize().unwrap());
        let dirs = YularDirs {
            config_dir: temp.path().join("config"),
            data_dir: temp.path().join("data"),
        };
        std::fs::create_dir_all(&dirs.config_dir).unwrap();
        std::fs::create_dir_all(&dirs.data_dir).unwrap();
        Self {
            temp,
            cwd,
            dirs,
            store: Arc::new(MemoryStore::new()),
            provider: FakeProvider::new(scripts),
            read: FakeTool::new("read", false),
            write: FakeTool::new("write", false),
            shell: FakeTool::new("shell", false),
            compaction: CompactionPolicy::default(),
        }
    }

    pub fn setup(&self, open: OpenMode) -> SessionSetup {
        SessionSetup {
            provider: self.provider.clone(),
            tools: vec![self.read.clone(), self.write.clone(), self.shell.clone()],
            store: self.store.clone(),
            dirs: self.dirs.clone(),
            cwd: self.cwd.clone(),
            model: None,
            max_output_tokens: 100,
            max_steps: 5,
            allow_all: false,
            // Most tests script one failure per call; the retry tests set
            // their own policy.
            retry: RetryPolicy::disabled(),
            compaction: self.compaction,
            open,
        }
    }

    pub async fn open(&self, mode: OpenMode) -> SessionHandle {
        let handle = start_session(self.setup(mode)).await.unwrap();
        self.provider
            .watch_store(self.store.clone(), handle.info().id.clone());
        handle
    }

    pub fn history(&self, handle: &SessionHandle) -> Vec<Message> {
        let messages = self.store.load_session(&handle.info().id).unwrap().messages;
        if !messages.is_empty() {
            validate_history(&messages).unwrap();
        }
        messages
    }
}

pub fn send(handle: &SessionHandle, text: &str) {
    handle
        .send(Command::SendInput { text: text.into() })
        .unwrap();
}

pub fn resolve(handle: &SessionHandle, id: &str, decision: ApprovalDecision) {
    handle
        .send(Command::ResolveApproval {
            request_id: id.into(),
            decision,
        })
        .unwrap();
}

pub fn terminal(event: &Event) -> bool {
    matches!(
        event,
        Event::TurnFinished { .. } | Event::TurnFailed { .. } | Event::TurnInterrupted { .. }
    )
}

pub async fn next(receiver: &mut mpsc::UnboundedReceiver<EventEnvelope>) -> EventEnvelope {
    tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .expect("event timed out")
        .expect("actor closed")
}

pub async fn until(
    receiver: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    predicate: impl Fn(&Event) -> bool,
) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    loop {
        let event = next(receiver).await;
        let done = predicate(&event.event);
        if let Some(previous) = events.last() {
            let previous: &EventEnvelope = previous;
            assert_eq!(event.seq, previous.seq + 1);
            assert_eq!(event.session_id, previous.session_id);
        }
        events.push(event);
        if done {
            return events;
        }
    }
}

pub async fn finish(receiver: &mut mpsc::UnboundedReceiver<EventEnvelope>) -> Vec<EventEnvelope> {
    until(receiver, terminal).await
}

pub async fn close(handle: &SessionHandle, receiver: &mut mpsc::UnboundedReceiver<EventEnvelope>) {
    handle.send(Command::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(5), handle.closed())
        .await
        .unwrap();
    assert!(receiver.recv().await.is_none());
    assert!(handle.send(Command::Interrupt).is_err());
    assert!(handle.subscribe().recv().await.is_none());
}

pub fn names(events: &[EventEnvelope]) -> Vec<String> {
    events
        .iter()
        .map(|envelope| {
            serde_json::to_value(&envelope.event).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

pub fn assert_seq(events: &[EventEnvelope], first: u64, id: &SessionId) {
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, first + index as u64);
        assert_eq!(&event.session_id, id);
    }
}

pub fn results(history: &[Message]) -> Vec<ToolResult> {
    history
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolResult(result) => Some(result.clone()),
            _ => None,
        })
        .collect()
}

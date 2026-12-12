//! The run loop driven end to end without a terminal: scripted input in, the
//! painted bytes read back through a virtual terminal, a fake host, and real
//! core sessions talking to a scripted provider.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::FutureExt;
use futures::channel::mpsc as channel;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use yular_core::{OpenMode, SessionSetup, YularDirs, start_session};
use yular_protocol::{ContentBlock, Event, Message, Role, StopReason, ToolSpec, ToolUse, Usage};
use yular_providers::{Completion, EventStream, Provider, ProviderError, Request, StreamEvent};
use yular_store::{MemoryStore, SessionStore};
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

use super::*;
use crate::host::{AuthProvider, McpServerState, McpServerStatus, OpenRequest, OpenTarget};
use crate::i18n::{Language, Text};
use crate::input::Key;
use crate::term::vt::Vt;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;
/// How long a test waits for the screen to show something.
const PATIENCE: Duration = Duration::from_secs(10);

fn en(key: Text) -> &'static str {
    Language::En.text(key)
}

// --- A provider that answers from a script ---------------------------------------

/// Answers each model call with the next script; with none left, never.
#[derive(Default)]
struct Scripted {
    scripts: Mutex<VecDeque<Vec<StreamEvent>>>,
}

impl Scripted {
    fn push(&self, events: Vec<StreamEvent>) {
        self.scripts.lock().unwrap().push_back(events);
    }
}

#[async_trait]
impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn default_model(&self) -> &'static str {
        "fake-model"
    }
    async fn stream(&self, _request: Request) -> Result<EventStream, ProviderError> {
        let script = self.scripts.lock().unwrap().pop_front();
        match script {
            Some(events) => Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok)))),
            None => std::future::pending().await,
        }
    }
}

fn usage() -> Usage {
    Usage {
        input_tokens: 10,
        output_tokens: 5,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
    }
}

/// A reply streamed in `pieces`.
fn reply(pieces: &[&str]) -> Vec<StreamEvent> {
    let mut events: Vec<StreamEvent> = pieces
        .iter()
        .map(|piece| StreamEvent::TextDelta((*piece).to_owned()))
        .collect();
    events.push(StreamEvent::Completed(Completion {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text(pieces.concat())],
        },
        stop_reason: StopReason::EndTurn,
        usage: usage(),
    }));
    events
}

/// A call of the `stuck` tool.
fn stuck_call() -> Vec<StreamEvent> {
    vec![StreamEvent::Completed(Completion {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse(ToolUse {
                id: "call-1".into(),
                name: "stuck".into(),
                input: json!({}),
            })],
        },
        stop_reason: StopReason::ToolUse,
        usage: usage(),
    })]
}

/// A tool that never returns, even when told to stop: what a call stuck in
/// an uninterruptible wait looks like to the session. Reading in the project
/// needs no approval, so it runs at once.
struct Stuck;

#[async_trait]
impl Tool for Stuck {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "stuck".into(),
            description: "Never returns.".into(),
            input_schema: json!({ "type": "object" }),
        }
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn summarize(&self, _input: &Value) -> String {
        "stuck".into()
    }
    fn access(&self, _input: &Value, ctx: &ToolContext) -> Access {
        Access::Read {
            path: ctx.cwd.join("stuck.txt"),
        }
    }
    async fn call(&self, _input: Value, _ctx: &ToolContext) -> ToolOutput {
        std::future::pending().await
    }
}

/// A call of the `write` tool.
fn write_call(path: &str, content: &str) -> Vec<StreamEvent> {
    vec![StreamEvent::Completed(Completion {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse(ToolUse {
                id: "call-1".into(),
                name: "write".into(),
                input: json!({ "path": path, "content": content }),
            })],
        },
        stop_reason: StopReason::ToolUse,
        usage: usage(),
    })]
}

// --- A host that opens real sessions ------------------------------------------------

/// What `login` does.
#[derive(Clone)]
enum Login {
    /// Sends these lines, then succeeds.
    Succeed(Vec<String>),
    /// Sends these lines, then waits for the browser forever.
    Wait(Vec<String>),
}

/// Sets its flag when dropped: proof that a future was dropped.
struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct FakeHost {
    _temp: tempfile::TempDir,
    cwd: PathBuf,
    dirs: YularDirs,
    store: Arc<dyn SessionStore>,
    provider: Arc<Scripted>,
    /// Every session opened, in order.
    opened: Mutex<Vec<SessionHandle>>,
    /// Every open request, in order.
    requests: Mutex<Vec<OpenRequest>>,
    login: Mutex<Login>,
    login_dropped: Arc<AtomicBool>,
    login_finished: AtomicBool,
}

impl FakeHost {
    fn new() -> Arc<FakeHost> {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("project");
        std::fs::create_dir(&cwd).unwrap();
        let cwd = yular_core::normalise_canonical_path(&cwd.canonicalize().unwrap());
        Arc::new(FakeHost {
            dirs: YularDirs {
                config_dir: temp.path().join("config"),
                data_dir: temp.path().join("data"),
            },
            _temp: temp,
            cwd,
            store: Arc::new(MemoryStore::new()),
            provider: Arc::new(Scripted::default()),
            opened: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            login: Mutex::new(Login::Succeed(Vec::new())),
            login_dropped: Arc::new(AtomicBool::new(false)),
            login_finished: AtomicBool::new(false),
        })
    }

    fn requests(&self) -> Vec<OpenRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn handle(&self, index: usize) -> SessionHandle {
        self.opened.lock().unwrap()[index].clone()
    }
}

#[async_trait]
impl Host for FakeHost {
    async fn open(&self, request: OpenRequest) -> Result<Opened, HostError> {
        self.requests.lock().unwrap().push(request.clone());
        let open = match request.target {
            OpenTarget::New => OpenMode::New,
            OpenTarget::Resume(fragment) => OpenMode::Resume(
                self.store
                    .resolve_id(&fragment)
                    .map_err(|error| HostError::new(error.to_string()))?,
            ),
            OpenTarget::Current(id) => OpenMode::Resume(id),
        };
        let mut tools = yular_tools::builtin_tools();
        tools.push(Arc::new(Stuck));
        let session = start_session(SessionSetup {
            provider: self.provider.clone(),
            tools,
            store: self.store.clone(),
            dirs: self.dirs.clone(),
            cwd: self.cwd.clone(),
            model: request.model,
            max_output_tokens: 1000,
            max_steps: 5,
            allow_all: false,
            retry: yular_core::RetryPolicy::disabled(),
            compaction: yular_core::CompactionPolicy::default(),
            open,
        })
        .await
        .map_err(|error| HostError::new(error.to_string()))?;
        self.opened.lock().unwrap().push(session.clone());
        Ok(Opened {
            session,
            credential: "API key".into(),
            cwd: "~/project".into(),
            history: Vec::new(),
            notice: None,
            resumable: true,
        })
    }

    async fn sessions(&self, _all: bool) -> Result<Vec<SessionSummary>, HostError> {
        Ok(Vec::new())
    }

    async fn login(
        &self,
        _provider: AuthProvider,
        progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError> {
        let _dropped = Dropped(self.login_dropped.clone());
        let script = self.login.lock().unwrap().clone();
        match script {
            Login::Succeed(lines) => {
                for line in lines {
                    progress.send(line).unwrap();
                }
                self.login_finished.store(true, Ordering::SeqCst);
                Ok(())
            }
            Login::Wait(lines) => {
                for line in lines {
                    progress.send(line).unwrap();
                }
                std::future::pending::<()>().await;
                self.login_finished.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    async fn logout(
        &self,
        _provider: AuthProvider,
        _forget: bool,
        _progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError> {
        Ok(())
    }

    async fn auth_status(&self) -> Vec<String> {
        vec!["Anthropic".into()]
    }

    async fn save_language(&self, _language: Language) -> Result<(), HostError> {
        Ok(())
    }

    async fn mcp_status(&self) -> McpStatus {
        McpStatus {
            config_path: "~/.config/yular/mcp.toml".into(),
            config_found: true,
            problems: Vec::new(),
            servers: vec![McpServerStatus {
                name: "docs".into(),
                state: McpServerState::Connected {
                    server: "docs-server".into(),
                    version: "1.0.0".into(),
                },
                tools: vec!["docs__search".into()],
            }],
        }
    }
}

// --- The terminal ---------------------------------------------------------------------

/// The bytes painted so far, shared with the test.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer that fails once more than `limit` bytes were written, as a
/// closed stdout does.
struct Failing {
    written: usize,
    limit: usize,
}

impl Write for Failing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.written + bytes.len() > self.limit {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        self.written += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Keys = channel::UnboundedSender<io::Result<Input>>;

/// The loop running on a task, with its input, its output and a virtual
/// terminal showing that output.
struct Rig {
    keys: Keys,
    output: Output,
    vt: Vt,
    task: Option<JoinHandle<io::Result<()>>>,
}

impl Rig {
    /// Starts the loop with the session `host` opens, or with none if
    /// `initial` says why.
    async fn start(host: Arc<FakeHost>, initial: Option<HostError>) -> Rig {
        Rig::start_with(host, initial, false).await
    }

    async fn start_with(
        host: Arc<FakeHost>,
        initial: Option<HostError>,
        detect_paste: bool,
    ) -> Rig {
        Rig::launch(host, initial, detect_paste, CLOSE_WAIT).await
    }

    async fn launch(
        host: Arc<FakeHost>,
        initial: Option<HostError>,
        detect_paste: bool,
        close_wait: Duration,
    ) -> Rig {
        let initial = match initial {
            Some(error) => Err(error),
            None => Ok(host.open(new_session()).await.unwrap()),
        };
        let startup = Startup {
            version: "0.0.1".into(),
            language: Language::En,
            cwd: "~/project".into(),
            allow_all: false,
            initial,
            notices: vec!["settings note".into()],
        };
        let (keys, input) = channel::unbounded();
        let output = Output::default();
        let terminal = Terminal {
            input,
            out: output.clone(),
            colors: false,
            size: (WIDTH, HEIGHT),
            detect_paste,
            close_wait,
        };
        let task = tokio::spawn(drive(host.clone(), startup, terminal));
        Rig {
            keys,
            output,
            vt: Vt::with_immediate_wrap(WIDTH, HEIGHT),
            task: Some(task),
        }
    }

    fn send(&self, input: Input) {
        self.keys.unbounded_send(Ok(input)).unwrap();
    }

    fn key(&self, key: Key) {
        self.send(Input::Key(key));
    }

    fn type_text(&self, text: &str) {
        for c in text.chars() {
            self.key(Key::char(c));
        }
    }

    fn submit(&self, text: &str) {
        self.type_text(text);
        self.key(Key::plain(KeyCode::Enter));
    }

    /// Shows what was painted since last time on the virtual terminal.
    fn update(&mut self) {
        let bytes = std::mem::take(&mut *self.output.0.lock().unwrap());
        self.vt.feed(&bytes);
    }

    /// Everything ever shown: the scrollback, then the screen.
    fn all(&self) -> String {
        let mut rows = self.vt.scrollback();
        rows.extend(self.vt.screen());
        rows.join("\n")
    }

    fn screen(&self) -> Vec<String> {
        self.vt.screen()
    }

    /// Waits until `done` holds for the terminal, failing the test if it
    /// does not within a few seconds.
    async fn wait_for(&mut self, what: &str, done: impl Fn(&Rig) -> bool) {
        let start = Instant::now();
        loop {
            self.update();
            if done(self) {
                return;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "timed out waiting for {what}; the terminal shows:\n{}",
                self.all()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits for the loop to return, and returns what it returned.
    async fn finished(&mut self) -> io::Result<()> {
        let task = self.task.take().expect("still running");
        let result = tokio::time::timeout(PATIENCE, task)
            .await
            .expect("the loop returns")
            .expect("the loop does not panic");
        self.update();
        result
    }

    /// The status bar: the last row of the screen.
    fn bar(&self) -> String {
        self.screen().last().cloned().unwrap_or_default()
    }

    /// The live area is idle: the input box is there and nothing runs.
    fn idle(&self) -> bool {
        let screen = self.screen().join("\n");
        screen.contains(en(Text::HintIdle))
            && !screen.contains(en(Text::Thinking))
            && !screen.contains(en(Text::Working))
    }
}

fn new_session() -> OpenRequest {
    OpenRequest {
        target: OpenTarget::New,
        provider: None,
        model: None,
    }
}

fn closed(handle: &SessionHandle) -> bool {
    handle.closed().now_or_never().is_some()
}

// --- The tests ------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_streams_its_reply_into_the_scrollback_above_the_input_box() {
    let host = FakeHost::new();
    host.provider
        .push(reply(&["Merhaba! ", "Nasıl yardım ", "edebilirim?"]));
    let mut rig = Rig::start(host, None).await;
    rig.wait_for("the first frame", Rig::idle).await;
    let all = rig.all();
    assert!(all.contains("yular v0.0.1"), "{all}");
    assert!(all.contains("settings note"), "{all}");

    rig.submit("merhaba");
    rig.wait_for("the reply", |rig| {
        rig.all().contains("Merhaba! Nasıl yardım edebilirim?") && rig.idle()
    })
    .await;

    let all = rig.all();
    let user = all.find("> merhaba").expect("the user's line");
    let answer = all.find("Merhaba! Nasıl").expect("the reply");
    assert!(user < answer, "{all}");
    let screen = rig.screen();
    assert!(rig.bar().contains("fake-model"), "{screen:#?}");
    assert!(rig.bar().contains("~/project"), "{screen:#?}");
    // The input box sits right above the hint and the status bar.
    let rows = screen.len();
    assert!(screen[rows - 2].contains(en(Text::HintIdle)), "{screen:#?}");
    assert!(
        screen[rows - 5..rows - 2]
            .iter()
            .any(|row| row.contains("> ")),
        "{screen:#?}"
    );
    // The reply is printed once, not once per frame.
    assert_eq!(all.matches("Nasıl yardım edebilirim?").count(), 1, "{all}");

    rig.submit("/exit");
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_tool_call_runs_and_the_turn_finishes() {
    let host = FakeHost::new();
    host.provider.push(write_call("note.txt", "hello\n"));
    host.provider.push(reply(&["Wrote the note."]));
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;

    rig.submit("write a note");
    rig.wait_for("the approval dialog", |rig| {
        rig.screen().join("\n").contains(en(Text::ApproveQuestion))
    })
    .await;
    let screen = rig.screen().join("\n");
    assert!(screen.contains(en(Text::ApproveWrite)), "{screen}");
    assert!(screen.contains("note.txt"), "{screen}");
    assert!(!host.cwd.join("note.txt").exists());

    rig.key(Key::char('y'));
    rig.wait_for("the end of the turn", |rig| {
        rig.all().contains("Wrote the note.") && rig.idle()
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(host.cwd.join("note.txt")).unwrap(),
        "hello\n"
    );
    let screen = rig.screen().join("\n");
    assert!(!screen.contains(en(Text::ApproveQuestion)), "{screen}");

    rig.submit("/exit");
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_shows_the_hosts_report_on_the_mcp_servers() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host, None).await;
    rig.wait_for("the first frame", Rig::idle).await;

    rig.submit("/mcp");
    rig.wait_for("the MCP report", |rig| {
        rig.all().contains("docs__search") && rig.idle()
    })
    .await;
    let all = rig.all();
    assert!(
        all.contains("MCP servers (from ~/.config/yular/mcp.toml):"),
        "{all}"
    );
    assert!(all.contains("docs: connected · docs-server 1.0.0"), "{all}");
    assert!(all.contains("tools (1): docs__search"), "{all}");

    rig.submit("/exit");
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_session_login_signs_in_and_opens_one() {
    let host = FakeHost::new();
    *host.login.lock().unwrap() = Login::Succeed(vec![
        "Open https://sign-in.example/authorize".into(),
        "Signed in with Claude.".into(),
    ]);
    let mut rig = Rig::start(
        host.clone(),
        Some(HostError::sign_in_needed("no credentials found")),
    )
    .await;
    rig.wait_for("the first frame", Rig::idle).await;
    let all = rig.all();
    assert!(all.contains("no credentials found"), "{all}");
    assert!(all.contains(en(Text::StartHint)), "{all}");
    assert!(rig.bar().contains(en(Text::BarNoSession)), "{}", rig.bar());

    rig.submit("/login anthropic");
    rig.wait_for("the new session", |rig| rig.bar().contains("fake-model"))
        .await;
    let all = rig.all();
    let url = all
        .find("https://sign-in.example/authorize")
        .expect("progress");
    let signed_in = all.find("Signed in with Claude.").expect("progress");
    let confirmed = all.find("Signed in to Anthropic").expect("the app's line");
    assert!(url < signed_in && signed_in < confirmed, "{all}");
    assert_eq!(
        host.requests(),
        [OpenRequest {
            provider: Some(AuthProvider::Anthropic),
            ..new_session()
        }]
    );

    rig.submit("/exit");
    rig.finished().await.unwrap();
    assert!(closed(&host.handle(0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_the_model_closes_the_session_and_reopens_it_with_the_model() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;
    assert!(rig.bar().contains("fake-model"), "{}", rig.bar());
    let first = host.handle(0);

    rig.submit("/model other-model");
    rig.wait_for("the new model", |rig| rig.bar().contains("other-model"))
        .await;
    assert!(closed(&first), "the old session is shut down");
    let requests = host.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1],
        OpenRequest {
            target: OpenTarget::Current(first.info().id.clone()),
            provider: None,
            model: Some("other-model".into()),
        }
    );
    let second = host.handle(1);
    assert_eq!(second.info().model, "other-model");
    assert!(!closed(&second));

    rig.submit("/exit");
    rig.finished().await.unwrap();
    assert!(closed(&second));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn escape_drops_a_sign_in_that_waits_for_the_browser() {
    let host = FakeHost::new();
    *host.login.lock().unwrap() =
        Login::Wait(vec!["Open https://sign-in.example/authorize".into()]);
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;

    rig.submit("/login openai");
    rig.wait_for("the sign-in address", |rig| {
        rig.all().contains("https://sign-in.example/authorize")
            && rig
                .screen()
                .join("\n")
                .contains(en(Text::WaitingForBrowser))
    })
    .await;
    assert!(!host.login_dropped.load(Ordering::SeqCst));

    rig.key(Key::plain(KeyCode::Esc));
    rig.wait_for("the cancellation", |rig| {
        rig.all().contains(en(Text::SignInCancelled)) && rig.idle()
    })
    .await;
    assert!(
        host.login_dropped.load(Ordering::SeqCst),
        "the future is dropped"
    );
    assert!(!host.login_finished.load(Ordering::SeqCst));
    // Typing still works, and nothing about the sign-in arrives later.
    rig.type_text("still here");
    rig.wait_for("typing", |rig| {
        rig.screen().join("\n").contains("> still here")
    })
    .await;
    assert!(!rig.all().contains("Signed in to"), "{}", rig.all());
    assert_eq!(host.requests().len(), 1);

    rig.key(Key::ctrl('u'));
    rig.submit("/exit");
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exit_shuts_the_session_down_and_leaves_the_resume_line() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;
    let handle = host.handle(0);
    let short = &handle.info().id.as_str()[handle.info().id.as_str().len() - 8..];

    rig.submit("/exit");
    rig.finished().await.unwrap();
    assert!(closed(&handle));
    let resume = Language::En.fill(Text::ResumeHint, &[("id", short)]);
    let all = rig.all();
    assert!(all.contains(&resume), "{all}");
    // The live area is gone: no input box, no status bar.
    assert!(
        !rig.screen().join("\n").contains(en(Text::HintIdle)),
        "{all}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_c_twice_exits_even_with_shift_held() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;

    // Ctrl+Shift+C arrives as an upper-case C.
    rig.key(Key::ctrl('C'));
    rig.wait_for("the exit hint", |rig| {
        rig.screen().join("\n").contains(en(Text::HintExitAgain))
    })
    .await;
    rig.key(Key::ctrl('c'));
    rig.finished().await.unwrap();
    assert!(closed(&host.handle(0)));
    assert!(
        rig.all().contains("Resume with: yular --resume"),
        "{}",
        rig.all()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resize_leaves_nothing_behind() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;
    rig.type_text("a line typed before the terminal got narrower");
    rig.wait_for("typing", |rig| rig.screen().join("\n").contains("narrower"))
        .await;

    rig.vt.resize(50, HEIGHT, true);
    rig.send(Input::Resize {
        width: 50,
        height: HEIGHT,
    });
    rig.wait_for("the narrow frame", |rig| {
        rig.screen()
            .iter()
            .all(|row| unicode_width::UnicodeWidthStr::width(row.as_str()) <= 50)
            && rig.bar().contains("fake-model")
    })
    .await;
    // Settle: no paint is still on its way.
    tokio::time::sleep(Duration::from_millis(100)).await;
    rig.update();
    let screen = rig.screen();
    let bars = screen
        .iter()
        .filter(|row| row.contains("fake-model · API key · ~/project"))
        .count();
    assert_eq!(bars, 1, "{screen:#?}");
    let hints = screen
        .iter()
        .filter(|row| row.contains("shift+enter"))
        .count();
    assert_eq!(hints, 1, "{screen:#?}");
    let typed = screen.iter().filter(|row| row.contains("got")).count();
    assert_eq!(typed, 1, "{screen:#?}");

    rig.key(Key::ctrl('u'));
    rig.submit("/exit");
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_that_arrive_in_a_burst_are_pasted_and_enter_alone_sends() {
    let host = FakeHost::new();
    host.provider.push(reply(&["Got both lines."]));
    let mut rig = Rig::start_with(host.clone(), None, true).await;
    rig.wait_for("the first frame", Rig::idle).await;

    // A paste as the Windows console delivers it: keys, the newline an Enter.
    rig.submit("first line");
    rig.type_text("second line");
    rig.wait_for("the pasted text", |rig| {
        let screen = rig.screen().join("\n");
        screen.contains("> first line") && screen.contains("second line")
    })
    .await;
    assert!(!rig.all().contains("Got both lines."));

    // Well after the paste, an Enter on its own sends.
    tokio::time::sleep(paste::PASTE_TAIL * 2).await;
    rig.key(Key::plain(KeyCode::Enter));
    rig.wait_for("the reply", |rig| {
        rig.all().contains("Got both lines.") && rig.idle()
    })
    .await;
    let all = rig.all();
    assert!(all.contains("> first line\n  second line"), "{all}");

    // "/exit" and Enter sent at once would be a paste too.
    rig.key(Key::ctrl('d'));
    rig.finished().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_output_ends_the_loop_and_shuts_the_session_down() {
    let host = FakeHost::new();
    let opened = host.open(new_session()).await.unwrap();
    let startup = Startup {
        version: "0.0.1".into(),
        language: Language::En,
        cwd: "~/project".into(),
        allow_all: false,
        initial: Ok(opened),
        notices: Vec::new(),
    };
    let (keys, input) = channel::unbounded();
    let terminal = Terminal {
        input,
        out: Failing {
            written: 0,
            limit: 10,
        },
        colors: false,
        size: (WIDTH, HEIGHT),
        detect_paste: false,
        close_wait: CLOSE_WAIT,
    };
    let result = tokio::time::timeout(PATIENCE, drive(host.clone(), startup, terminal))
        .await
        .expect("the loop returns");
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    assert!(closed(&host.handle(0)));
    drop(keys);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_the_input_ends_the_loop() {
    let host = FakeHost::new();
    let mut rig = Rig::start(host.clone(), None).await;
    rig.wait_for("the first frame", Rig::idle).await;
    rig.keys.close_channel();
    rig.finished().await.unwrap();
    assert!(closed(&host.handle(0)));
}

/// Waits for the session's event that `found` picks.
async fn wait_for_event(
    events: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    found: impl Fn(&Event) -> bool,
) {
    tokio::time::timeout(PATIENCE, async {
        while let Some(envelope) = events.recv().await {
            if found(&envelope.event) {
                return;
            }
        }
        panic!("the session ended first");
    })
    .await
    .expect("the event arrives");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exit_gives_up_on_a_session_whose_tool_call_never_returns() {
    let host = FakeHost::new();
    host.provider.push(stuck_call());
    let wait = Duration::from_millis(300);
    let mut rig = Rig::launch(host.clone(), None, false, wait).await;
    rig.wait_for("the first frame", Rig::idle).await;
    let mut events = host.handle(0).subscribe();

    rig.submit("go");
    wait_for_event(&mut events, |event| {
        matches!(event, Event::ToolCallStarted { .. })
    })
    .await;
    let asked = Instant::now();
    rig.key(Key::ctrl('d'));
    rig.finished().await.unwrap();
    let waited = asked.elapsed();
    assert!(waited >= wait, "{waited:?}");
    assert!(waited < CLOSE_WAIT, "{waited:?}");
    // It returned because the wait ran out, not because the session closed.
    assert!(!closed(&host.handle(0)));
    // What was on screen is not left frozen there.
    let screen = rig.screen().join("\n");
    assert!(!screen.contains(en(Text::HintBusy)), "{screen}");
    assert!(!screen.contains(en(Text::Working)), "{screen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_does_not_close_in_time_is_not_opened_twice() {
    let host = FakeHost::new();
    host.provider.push(stuck_call());
    let first = host.open(new_session()).await.unwrap();
    let id = first.session.info().id.clone();
    let startup = Startup {
        version: "0.0.1".into(),
        language: Language::En,
        cwd: "~/project".into(),
        allow_all: false,
        initial: Ok(first),
        notices: Vec::new(),
    };
    let (_keys, input) = channel::unbounded::<io::Result<Input>>();
    let terminal = Terminal {
        input,
        out: Output::default(),
        colors: false,
        size: (WIDTH, HEIGHT),
        detect_paste: false,
        close_wait: Duration::from_millis(300),
    };
    let (mut driver, _input) = Driver::new(host.clone(), startup, terminal);
    let old = host.handle(0);
    let mut events = old.subscribe();
    old.send(Command::SendInput { text: "go".into() }).unwrap();
    wait_for_event(&mut events, |event| {
        matches!(event, Event::ToolCallStarted { .. })
    })
    .await;
    let refusal = HostError::new(en(Text::SessionStillClosing));

    // Reopening it (`/model`) is refused without asking the host.
    driver.apply(vec![Effect::Open {
        request: OpenRequest {
            target: OpenTarget::Current(id.clone()),
            provider: None,
            model: Some("other-model".into()),
        },
        close_current: true,
    }]);
    let Step::Done(Done::Opened { result, lingering }) = next_step(&mut driver.blocking).await
    else {
        panic!("an open");
    };
    assert_eq!(result.err(), Some(refusal.clone()));
    assert!(lingering.is_some());
    driver.blocking = None;
    driver.done(Done::Opened {
        result: Err(refusal.clone()),
        lingering,
    });
    assert_eq!(host.requests().len(), 1);
    assert_eq!(
        driver
            .session
            .as_ref()
            .map(|live| live.handle.info().id.clone()),
        None
    );
    assert_eq!(driver.lingering.len(), 1);

    // Resumed by a fragment of its id, it is opened, found to be the
    // lingering one, and closed again unused.
    let fragment = id.as_str()[id.as_str().len() - 8..].to_owned();
    driver.apply(vec![Effect::Open {
        request: OpenRequest {
            target: OpenTarget::Resume(fragment),
            provider: None,
            model: None,
        },
        close_current: false,
    }]);
    let Step::Done(done) = next_step(&mut driver.blocking).await else {
        panic!("an open");
    };
    driver.blocking = None;
    let Done::Opened { result, lingering } = done else {
        panic!("an open");
    };
    assert_eq!(result.err(), Some(refusal));
    assert!(lingering.is_none());
    assert_eq!(host.requests().len(), 2);
    tokio::time::timeout(PATIENCE, host.handle(1).closed())
        .await
        .expect("the duplicate is closed");

    // Another session opens as usual.
    driver.apply(vec![Effect::Open {
        request: new_session(),
        close_current: false,
    }]);
    let Step::Done(done) = next_step(&mut driver.blocking).await else {
        panic!("an open");
    };
    driver.blocking = None;
    driver.done(done);
    let opened = driver.session.as_ref().expect("a session").handle.clone();
    assert_ne!(opened.info().id, id);

    // Leaving closes the new one and gives up on the old one at once.
    tokio::time::timeout(PATIENCE, driver.close())
        .await
        .expect("closing returns");
    assert!(closed(&opened));
    assert!(!closed(&old));
}

#[test]
fn ctrl_and_alt_letters_are_lower_cased_and_others_kept() {
    assert_eq!(
        normalize(Input::Key(Key::ctrl('C'))),
        Input::Key(Key::ctrl('c'))
    );
    let alt_b = Key::alt(KeyCode::Char('B'));
    assert_eq!(
        normalize(Input::Key(alt_b)),
        Input::Key(Key::alt(KeyCode::Char('b')))
    );
    assert_eq!(
        normalize(Input::Key(Key::char('C'))),
        Input::Key(Key::char('C'))
    );
    let paste = Input::Paste("ABC".into());
    assert_eq!(normalize(paste.clone()), paste);
}

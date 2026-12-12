//! A panic inside a tool or a turn costs that call or turn, never the session.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use common::*;
use serde_json::{Value, json};
use yular_core::{OpenMode, SessionHandle, start_session};
use yular_protocol::*;
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

/// Panics in the method named by the call's `panic` input.
#[derive(Default)]
struct CrashTool {
    calls: AtomicUsize,
    cleaned_up: Arc<AtomicBool>,
}

struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Tool for CrashTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "crash".into(),
            description: "Test tool that panics".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn summarize(&self, input: &Value) -> String {
        if input["panic"] == "summarize" {
            panic!("summary exploded");
        }
        "crash file".into()
    }
    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        if input["panic"] == "access" {
            panic!("access exploded");
        }
        Access::Read {
            path: ctx.cwd.join("file"),
        }
    }
    async fn call(&self, input: Value, _: &ToolContext) -> ToolOutput {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if input["panic"] == "call" {
            // Held across an await, so it lives in the future's state.
            let _guard = SetOnDrop(self.cleaned_up.clone());
            tokio::task::yield_now().await;
            panic!("tool exploded");
        }
        ToolOutput::ok("crash output")
    }
}

async fn open_with_crash_tool(f: &Fixture, tool: Arc<CrashTool>) -> SessionHandle {
    let mut setup = f.setup(OpenMode::New);
    setup.tools.push(tool);
    let handle = start_session(setup).await.unwrap();
    f.provider
        .watch_store(f.store.clone(), handle.info().id.clone());
    handle
}

fn finished(events: &[EventEnvelope]) -> Vec<(String, ToolStatus, String)> {
    events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            Event::ToolCallFinished {
                id,
                status,
                content,
            } => Some((id.clone(), *status, content.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_tool_that_panics_while_running_fails_only_its_own_call() {
    let f = Fixture::new(vec![
        response(
            vec![
                call("a", "crash", json!({"panic": "call"})),
                call("b", "read", json!({"path": "file"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
        text("next turn"),
    ]);
    let tool = Arc::new(CrashTool::default());
    let h = open_with_crash_tool(&f, tool.clone()).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 2, .. }
    ));
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.event {
            Event::ToolCallStarted { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["a", "b"]);
    let finished = finished(&events);
    assert_eq!(finished[0].0, "a");
    assert_eq!(finished[0].1, ToolStatus::Error);
    assert!(finished[0].2.contains("crash tool crashed while running"));
    assert!(finished[0].2.contains("tool exploded"));
    assert_eq!(finished[1].1, ToolStatus::Ok);
    // The panicking future still released what it held.
    assert!(tool.cleaned_up.load(Ordering::SeqCst));

    let history = f.history(&h);
    let saved = results(&history);
    assert_eq!(saved[0].status, ToolStatus::Error);
    assert_eq!(saved[0].content, finished[0].2);
    assert_eq!(saved[1].status, ToolStatus::Ok);

    send(&h, "again");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { turn: 2, .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_tool_that_panics_before_running_fails_without_starting() {
    let f = Fixture::new(vec![
        response(
            vec![
                call("a", "crash", json!({"panic": "summarize"})),
                call("b", "crash", json!({"panic": "access"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
        text("next turn"),
    ]);
    let tool = Arc::new(CrashTool::default());
    let h = open_with_crash_tool(&f, tool.clone()).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event, Event::ToolCallStarted { .. }))
    );
    // A summary that could not be made falls back to the tool's name.
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::ToolCallRequested { call } if call.id == "a" && call.summary == "crash"
    )));
    let finished = finished(&events);
    assert_eq!(finished.len(), 2);
    for ((_, status, content), message) in
        finished.iter().zip(["summary exploded", "access exploded"])
    {
        assert_eq!(*status, ToolStatus::Error);
        assert!(content.contains("crash tool crashed before running"));
        assert!(content.contains(message));
    }
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(results(&f.history(&h)).len(), 2);

    send(&h, "again");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { turn: 2, .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_provider_panic_fails_the_turn_and_the_next_input_still_works() {
    // The panic can come on the first model call or after tool results
    // were already saved; both must leave a usable, valid history.
    for after_tools in [false, true] {
        let mut scripts = Vec::new();
        if after_tools {
            scripts.push(tools(&[("a", "read")]));
        }
        scripts.push(Script::Panic("stream exploded".into()));
        scripts.push(text("recovered"));
        let f = Fixture::new(scripts);
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        send(&h, "first");
        let events = finish(&mut rx).await;
        let Event::TurnFailed { error, steps, .. } = &events.last().unwrap().event else {
            panic!("expected a failed turn: {:?}", events.last())
        };
        assert_eq!(error.kind, ErrorKind::Internal);
        assert!(error.message.contains("panic"));
        assert!(error.message.contains("stream exploded"));
        assert_eq!(*steps, if after_tools { 2 } else { 1 });
        let history = f.history(&h);
        assert_eq!(history.len(), if after_tools { 3 } else { 1 });
        let record = f.store.session_record(&h.info().id).unwrap();
        assert_eq!(record.turn_count, 1);

        send(&h, "again");
        let events = finish(&mut rx).await;
        assert!(matches!(
            events.last().unwrap().event,
            Event::TurnFinished { turn: 2, .. }
        ));
        // As after any failed turn, the new input joins the pending user
        // message instead of starting a second one.
        let requests = f.provider.requests.lock().unwrap().clone();
        let last = requests.last().unwrap().messages.last().unwrap().clone();
        assert_eq!(last.role, Role::User);
        assert_eq!(last.content.last(), Some(&ContentBlock::text("again")));
        drop(requests);
        f.history(&h);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn a_panic_message_is_reported_as_one_short_line() {
    let long = format!(
        "first line {}\nsecond line with /private/path",
        "x".repeat(1000)
    );
    let f = Fixture::new(vec![Script::Panic(long), text("recovered")]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    let events = finish(&mut rx).await;
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!("expected a failed turn")
    };
    assert!(error.message.contains("first line"));
    assert!(!error.message.contains('\n'));
    assert!(!error.message.contains("private"));
    assert!(error.message.chars().count() < 400);
    assert!(error.message.ends_with('…'));
    close(&h, &mut rx).await;
}

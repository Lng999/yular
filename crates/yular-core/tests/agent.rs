//! Tests for the agent loop, driven by a scripted fake provider and fake tools.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use yular_core::{
    Agent, AgentConfig, AgentError, Approver, EventSink, TurnOutcome, default_system_prompt,
};
use yular_protocol::{
    AgentEvent, ApprovalDecision, ApprovalRequest, ContentBlock, HistoryError, Message, Role,
    StopReason, ToolResult, ToolSpec, ToolStatus, ToolUse, Usage, validate_history,
};
use yular_providers::{Completion, EventStream, Provider, ProviderError, Request, StreamEvent};
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

/// What the fake provider does for one call to `stream()`.
enum Script {
    /// `stream()` itself fails.
    FailToStart(ProviderError),
    /// `stream()` succeeds and the stream yields these items.
    Stream(Vec<Result<StreamEvent, ProviderError>>),
}

/// A provider that plays back queued responses and records every request.
#[derive(Default)]
struct ScriptedProvider {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
}

impl ScriptedProvider {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn push(&self, script: Script) {
        self.scripts.lock().unwrap().push_back(script);
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn id(&self) -> &'static str {
        "fake"
    }

    fn default_model(&self) -> &'static str {
        "fake-model"
    }

    async fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("the provider was called more often than the test scripted");
        match script {
            Script::FailToStart(error) => Err(error),
            Script::Stream(items) => Ok(Box::pin(futures::stream::iter(items))),
        }
    }
}

/// A tool that records its calls and returns a fixed output.
struct FakeTool {
    name: String,
    read_only: bool,
    output: ToolOutput,
    calls: Mutex<Vec<(Value, ToolContext)>>,
}

impl FakeTool {
    fn new(name: &str, read_only: bool, output: ToolOutput) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_owned(),
            read_only,
            output,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<(Value, ToolContext)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Tool for FakeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: format!("The {} tool.", self.name),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn summarize(&self, input: &Value) -> String {
        format!("{} {}", self.name, input["path"].as_str().unwrap_or("?"))
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Unknown
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        self.calls.lock().unwrap().push((input, ctx.clone()));
        self.output.clone()
    }
}

/// A tool that cancels the turn's token while it runs, the way an
/// interruption will, and then stops as the tool contract requires.
struct CancellingTool;

#[async_trait]
impl Tool for CancellingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "slow".to_owned(),
            description: "Takes a while.".to_owned(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, _input: &Value) -> String {
        "slow".to_owned()
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Unknown
    }

    async fn call(&self, _input: Value, ctx: &ToolContext) -> ToolOutput {
        ctx.cancel.cancel();
        ToolOutput::cancelled()
    }
}

/// An approver that answers from a queue and records what it was asked.
/// Being asked more often than scripted fails the test.
#[derive(Default)]
struct ScriptedApprover {
    decisions: Mutex<VecDeque<ApprovalDecision>>,
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl ScriptedApprover {
    fn new(decisions: Vec<ApprovalDecision>) -> Self {
        Self {
            decisions: Mutex::new(decisions.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ApprovalRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Approver for ScriptedApprover {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalDecision {
        self.requests.lock().unwrap().push(request.clone());
        self.decisions
            .lock()
            .unwrap()
            .pop_front()
            .expect("approval was asked for more often than the test scripted")
    }
}

/// A sink that keeps every event.
#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<AgentEvent>>,
}

impl RecordingSink {
    fn take(&self) -> Vec<AgentEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: AgentEvent) {
        self.events.lock().unwrap().push(event);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const SYSTEM: &str = "You are a test.";

fn test_cwd() -> PathBuf {
    std::env::temp_dir().join("yular-core-test")
}

fn config(max_steps: usize) -> AgentConfig {
    AgentConfig {
        model: "fake-model".to_owned(),
        system_prompt: SYSTEM.to_owned(),
        max_output_tokens: 1000,
        max_steps,
        cwd: test_cwd(),
    }
}

fn agent(provider: &Arc<ScriptedProvider>, tools: Vec<Arc<FakeTool>>) -> Agent {
    let tools = tools
        .into_iter()
        .map(|tool| tool as Arc<dyn Tool>)
        .collect();
    Agent::new(provider.clone(), tools, config(10))
}

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        ..Usage::default()
    }
}

fn completed(content: Vec<ContentBlock>, stop_reason: StopReason, usage: Usage) -> StreamEvent {
    StreamEvent::Completed(Completion {
        message: Message {
            role: Role::Assistant,
            content,
        },
        stop_reason,
        usage,
    })
}

/// A response that streams `text` in one delta and ends the turn.
fn text_reply(text: &str, usage: Usage) -> Script {
    Script::Stream(vec![
        Ok(StreamEvent::TextDelta(text.to_owned())),
        Ok(completed(
            vec![text_block(text)],
            StopReason::EndTurn,
            usage,
        )),
    ])
}

/// A response that asks for the given tool calls.
fn tool_reply(calls: &[(&str, &str, Value)], usage: Usage) -> Script {
    Script::Stream(vec![Ok(completed(
        calls
            .iter()
            .map(|(id, name, input)| tool_use_block(id, name, input.clone()))
            .collect(),
        StopReason::ToolUse,
        usage,
    ))])
}

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::text(text)
}

fn tool_use_block(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse(ToolUse {
        id: id.to_owned(),
        name: name.to_owned(),
        input,
    })
}

fn tool_results(message: &Message) -> Vec<ToolResult> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult(result) => Some(result.clone()),
            _ => None,
        })
        .collect()
}

/// Checks the rules every history must follow to be sendable to a provider.
fn assert_valid_history(history: &[Message]) {
    assert_eq!(validate_history(history), Ok(()), "{history:#?}");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_text_only_turn_streams_text_and_records_the_answer() {
    let provider = ScriptedProvider::new(vec![Script::Stream(vec![
        Ok(StreamEvent::ReasoningDelta("hmm".into())),
        Ok(StreamEvent::TextDelta("Hel".into())),
        Ok(StreamEvent::TextDelta("lo".into())),
        Ok(completed(
            vec![text_block("Hello")],
            StopReason::EndTurn,
            usage(10, 2),
        )),
    ])]);
    let mut agent = agent(&provider, vec![]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    let outcome = agent.run_turn("hi".into(), &sink, &approver).await.unwrap();

    assert_eq!(
        outcome,
        TurnOutcome {
            stop_reason: StopReason::EndTurn,
            usage: usage(10, 2),
            steps: 1,
        }
    );
    assert_eq!(
        sink.take(),
        vec![
            AgentEvent::ReasoningDelta { text: "hmm".into() },
            AgentEvent::TextDelta { text: "Hel".into() },
            AgentEvent::TextDelta { text: "lo".into() },
            AgentEvent::StepFinished {
                usage: usage(10, 2)
            },
            AgentEvent::TurnFinished {
                stop_reason: StopReason::EndTurn,
                usage: usage(10, 2),
            },
        ]
    );
    assert_eq!(
        agent.history(),
        &[
            Message::user_text("hi"),
            Message {
                role: Role::Assistant,
                content: vec![text_block("Hello")],
            },
        ]
    );
}

#[tokio::test]
async fn the_conversation_carries_over_between_turns() {
    let provider = ScriptedProvider::new(vec![
        text_reply("one", usage(1, 1)),
        text_reply("two", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    agent
        .run_turn("first".into(), &sink, &approver)
        .await
        .unwrap();
    agent
        .run_turn("second".into(), &sink, &approver)
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests[1].messages.len(), 3);
    assert_eq!(requests[1].messages[2], Message::user_text("second"));
    assert_eq!(agent.history().len(), 4);
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn a_read_only_tool_runs_without_approval() {
    let read = FakeTool::new("read", true, ToolOutput::ok("file contents"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            &[("call_1", "read", json!({ "path": "a.txt" }))],
            usage(5, 1),
        ),
        text_reply("Done.", usage(7, 1)),
    ]);
    let mut agent = agent(&provider, vec![read.clone()]);
    let sink = RecordingSink::default();
    // No scripted decisions: being asked would fail the test.
    let approver = ScriptedApprover::default();

    let outcome = agent
        .run_turn("read a.txt".into(), &sink, &approver)
        .await
        .unwrap();

    assert_eq!(outcome.steps, 2);
    assert!(approver.requests().is_empty());
    let calls = read.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, json!({ "path": "a.txt" }));
    assert_eq!(calls[0].1.cwd, test_cwd());
    assert!(!calls[0].1.cancel.is_cancelled());

    assert_eq!(
        sink.take(),
        vec![
            AgentEvent::StepFinished { usage: usage(5, 1) },
            AgentEvent::ToolCallStarted {
                id: "call_1".into(),
                name: "read".into(),
                summary: "read a.txt".into(),
            },
            AgentEvent::ToolCallFinished {
                id: "call_1".into(),
                content: "file contents".into(),
                is_error: false,
            },
            AgentEvent::TextDelta {
                text: "Done.".into()
            },
            AgentEvent::StepFinished { usage: usage(7, 1) },
            AgentEvent::TurnFinished {
                stop_reason: StopReason::EndTurn,
                usage: usage(12, 2),
            },
        ]
    );

    let history = agent.history();
    assert_eq!(history.len(), 4);
    assert_eq!(
        tool_results(&history[2]),
        vec![ToolResult {
            tool_use_id: "call_1".into(),
            content: "file contents".into(),
            status: ToolStatus::Ok,
        }]
    );
    assert_valid_history(history);
}

#[tokio::test]
async fn every_request_carries_the_system_prompt_the_tools_and_the_full_history() {
    let read = FakeTool::new("read", true, ToolOutput::ok("contents"));
    let write = FakeTool::new("write", false, ToolOutput::ok("written"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({ "path": "a" }))], usage(1, 1)),
        text_reply("ok", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read.clone(), write.clone()]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    agent.run_turn("go".into(), &sink, &approver).await.unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.model, "fake-model");
        assert_eq!(request.system.as_deref(), Some(SYSTEM));
        assert_eq!(request.max_output_tokens, 1000);
        assert_eq!(request.tools, vec![read.spec(), write.spec()]);
    }
    assert_eq!(requests[0].messages, vec![Message::user_text("go")]);
    // The second call sees everything so far: the input, the tool call and its result.
    assert_eq!(requests[1].messages, agent.history()[..3].to_vec());
}

#[tokio::test]
async fn an_empty_system_prompt_is_not_sent() {
    let provider = ScriptedProvider::new(vec![text_reply("ok", usage(1, 1))]);
    let mut config = config(10);
    config.system_prompt = String::new();
    let mut agent = Agent::new(provider.clone(), vec![], config);

    agent
        .run_turn(
            "hi".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap();

    assert_eq!(provider.requests()[0].system, None);
}

#[tokio::test]
async fn a_mutating_tool_asks_for_approval_and_then_runs() {
    let write = FakeTool::new("write", false, ToolOutput::ok("written"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            &[("call_1", "write", json!({ "path": "b.txt" }))],
            usage(1, 1),
        ),
        text_reply("Wrote it.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![write.clone()]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::new(vec![ApprovalDecision::Allow]);

    agent
        .run_turn("write b".into(), &sink, &approver)
        .await
        .unwrap();

    assert_eq!(
        approver.requests(),
        vec![ApprovalRequest {
            tool_use_id: "call_1".into(),
            tool_name: "write".into(),
            summary: "write b.txt".into(),
            input: json!({ "path": "b.txt" }),
        }]
    );
    assert_eq!(write.calls().len(), 1);
    let events = sink.take();
    assert!(events.contains(&AgentEvent::ToolCallStarted {
        id: "call_1".into(),
        name: "write".into(),
        summary: "write b.txt".into(),
    }));
    assert!(events.contains(&AgentEvent::ToolCallFinished {
        id: "call_1".into(),
        content: "written".into(),
        is_error: false,
    }));
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn a_tool_error_is_reported_to_the_model_as_an_error() {
    let read = FakeTool::new("read", true, ToolOutput::error("no such file"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({ "path": "x" }))], usage(1, 1)),
        text_reply("It does not exist.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read]);

    agent
        .run_turn(
            "read x".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap();

    assert_eq!(
        tool_results(&agent.history()[2]),
        vec![ToolResult {
            tool_use_id: "call_1".into(),
            content: "no such file".into(),
            status: ToolStatus::Error,
        }]
    );
}

async fn run_denied_turn(reason: Option<&str>) -> (Agent, Vec<AgentEvent>, Arc<FakeTool>) {
    let write = FakeTool::new("write", false, ToolOutput::ok("written"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            &[("call_1", "write", json!({ "path": "b.txt" }))],
            usage(1, 1),
        ),
        text_reply("Understood, I will not write it.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![write.clone()]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::new(vec![ApprovalDecision::Deny {
        reason: reason.map(str::to_owned),
    }]);

    let outcome = agent
        .run_turn("write b".into(), &sink, &approver)
        .await
        .unwrap();

    // The loop went on to a second model call after the denial.
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_valid_history(agent.history());
    (agent, sink.take(), write)
}

#[tokio::test]
async fn a_denial_without_a_reason_skips_the_tool_and_continues() {
    let (agent, events, write) = run_denied_turn(None).await;

    assert!(write.calls().is_empty());
    let result = &tool_results(&agent.history()[2])[0];
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("denied"), "{}", result.content);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolCallStarted { .. }))
    );
    assert!(events.contains(&AgentEvent::ToolCallFinished {
        id: "call_1".into(),
        content: result.content.clone(),
        is_error: true,
    }));
}

#[tokio::test]
async fn a_denial_with_a_reason_passes_the_reason_to_the_model() {
    let (agent, _, write) = run_denied_turn(Some("use the other file")).await;

    assert!(write.calls().is_empty());
    let result = &tool_results(&agent.history()[2])[0];
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("denied"), "{}", result.content);
    assert!(
        result.content.contains("use the other file"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn an_unknown_tool_gets_an_error_naming_the_real_tools() {
    let read = FakeTool::new("read", true, ToolOutput::ok(""));
    let write = FakeTool::new("write", false, ToolOutput::ok(""));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "delete", json!({}))], usage(1, 1)),
        text_reply("Sorry.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read, write]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    agent
        .run_turn("delete it".into(), &sink, &approver)
        .await
        .unwrap();

    assert!(approver.requests().is_empty());
    let result = &tool_results(&agent.history()[2])[0];
    assert_eq!(result.status, ToolStatus::Error);
    assert!(result.content.contains("delete"), "{}", result.content);
    assert!(result.content.contains("read, write"), "{}", result.content);
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn several_tool_uses_are_handled_in_order() {
    let read = FakeTool::new("read", true, ToolOutput::ok("read ok"));
    let write = FakeTool::new("write", false, ToolOutput::ok("write ok"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            &[
                ("call_1", "write", json!({ "path": "1" })),
                ("call_2", "read", json!({ "path": "2" })),
                ("call_3", "write", json!({ "path": "3" })),
                ("call_4", "missing", json!({})),
                ("call_5", "write", json!({ "path": "5" })),
            ],
            usage(1, 1),
        ),
        text_reply("Done.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read.clone(), write.clone()]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::new(vec![
        ApprovalDecision::Allow,
        ApprovalDecision::Deny { reason: None },
        ApprovalDecision::Allow,
    ]);

    agent.run_turn("go".into(), &sink, &approver).await.unwrap();

    // Approval is asked for the mutating calls only, in order.
    let asked: Vec<String> = approver
        .requests()
        .into_iter()
        .map(|request| request.tool_use_id)
        .collect();
    assert_eq!(asked, ["call_1", "call_3", "call_5"]);

    // The denied call (3) did not run; the calls after it still did.
    let written: Vec<Value> = write.calls().into_iter().map(|(input, _)| input).collect();
    assert_eq!(written, [json!({ "path": "1" }), json!({ "path": "5" })]);
    assert_eq!(read.calls().len(), 1);

    // One user message answers all five, in the same order.
    let history = agent.history();
    let results = tool_results(&history[2]);
    let ids: Vec<&str> = results.iter().map(|r| r.tool_use_id.as_str()).collect();
    assert_eq!(ids, ["call_1", "call_2", "call_3", "call_4", "call_5"]);
    let statuses: Vec<ToolStatus> = results.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        [
            ToolStatus::Ok,
            ToolStatus::Ok,
            ToolStatus::Denied,
            ToolStatus::Error,
            ToolStatus::Ok
        ]
    );
    assert_eq!(history[2].content.len(), 5);
    assert_valid_history(history);

    // Each call's events come in order, and each call finishes before the next starts.
    let tool_events: Vec<String> = sink
        .take()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCallStarted { id, .. } => Some(format!("start {id}")),
            AgentEvent::ToolCallFinished { id, .. } => Some(format!("finish {id}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_events,
        [
            "start call_1",
            "finish call_1",
            "start call_2",
            "finish call_2",
            "finish call_3",
            "finish call_4",
            "start call_5",
            "finish call_5",
        ]
    );
}

#[tokio::test]
async fn tool_uses_in_a_cut_off_response_are_answered_but_not_run() {
    let write = FakeTool::new("write", false, ToolOutput::ok("written"));
    let provider = ScriptedProvider::new(vec![Script::Stream(vec![
        Ok(StreamEvent::TextDelta("Writing now".into())),
        Ok(completed(
            vec![
                text_block("Writing now"),
                tool_use_block("call_1", "write", json!({ "path": "a" })),
                tool_use_block("call_2", "write", json!({ "path": "b" })),
            ],
            StopReason::MaxTokens,
            usage(3, 100),
        )),
    ])]);
    let mut agent = agent(&provider, vec![write.clone()]);
    let sink = RecordingSink::default();
    // No scripted decisions: nothing may be submitted for approval.
    let approver = ScriptedApprover::default();

    let outcome = agent
        .run_turn("write".into(), &sink, &approver)
        .await
        .unwrap();

    assert_eq!(outcome.stop_reason, StopReason::MaxTokens);
    assert_eq!(outcome.steps, 1);
    assert!(write.calls().is_empty());
    assert_eq!(provider.requests().len(), 1);

    let history = agent.history();
    assert_eq!(history.len(), 3);
    let results = tool_results(&history[2]);
    assert_eq!(results.len(), 2);
    for result in &results {
        assert_eq!(result.status, ToolStatus::NotRun);
        assert!(result.content.contains("not run"), "{}", result.content);
        assert!(result.content.contains("cut off"), "{}", result.content);
    }
    assert_valid_history(history);

    let events = sink.take();
    assert_eq!(events.len(), 5);
    assert_eq!(
        events[0],
        AgentEvent::TextDelta {
            text: "Writing now".into()
        }
    );
    assert_eq!(
        events[1],
        AgentEvent::StepFinished {
            usage: usage(3, 100)
        }
    );
    assert!(
        matches!(&events[2], AgentEvent::ToolCallFinished { id, is_error: true, .. } if id == "call_1")
    );
    assert!(
        matches!(&events[3], AgentEvent::ToolCallFinished { id, is_error: true, .. } if id == "call_2")
    );
    assert_eq!(
        events[4],
        AgentEvent::TurnFinished {
            stop_reason: StopReason::MaxTokens,
            usage: usage(3, 100),
        }
    );

    // The history ends with the user's tool results, so the next input joins that message.
    provider.push(text_reply("ok", usage(1, 1)));
    agent
        .run_turn("continue".into(), &sink, &approver)
        .await
        .unwrap();
    let last_request = provider.requests().pop().unwrap();
    assert_eq!(last_request.messages.len(), 3);
    assert_eq!(last_request.messages[2].content.len(), 3);
    assert_eq!(last_request.messages[2].content[2], text_block("continue"));
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn the_step_limit_stops_a_model_that_never_finishes() {
    let read = FakeTool::new("read", true, ToolOutput::ok("again"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({}))], usage(1, 1)),
        tool_reply(&[("call_2", "read", json!({}))], usage(1, 1)),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![read.clone()];
    let mut agent = Agent::new(provider.clone(), tools, config(2));
    let sink = RecordingSink::default();

    let error = agent
        .run_turn("loop".into(), &sink, &ScriptedApprover::default())
        .await
        .unwrap_err();

    assert_eq!(error, AgentError::StepLimit { max_steps: 2 });
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(read.calls().len(), 2);
    assert!(
        !sink
            .take()
            .iter()
            .any(|event| matches!(event, AgentEvent::TurnFinished { .. }))
    );
    // Both completed steps are kept, with their results.
    assert_eq!(agent.history().len(), 5);
    assert_valid_history(agent.history());

    // The next turn can continue; its input joins the last tool-result message.
    provider.push(text_reply("ok", usage(1, 1)));
    agent
        .run_turn("go on".into(), &sink, &ScriptedApprover::default())
        .await
        .unwrap();
    assert_eq!(agent.history().len(), 6);
    assert_eq!(
        agent.history()[4].content.last(),
        Some(&text_block("go on"))
    );
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn a_provider_that_fails_to_start_leaves_a_valid_history() {
    let provider = ScriptedProvider::new(vec![
        text_reply("first answer", usage(1, 1)),
        Script::FailToStart(ProviderError::Auth("bad key".into())),
        text_reply("second answer", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    agent
        .run_turn("one".into(), &sink, &approver)
        .await
        .unwrap();
    let error = agent
        .run_turn("two".into(), &sink, &approver)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AgentError::Provider(ProviderError::Auth("bad key".into()))
    );
    assert_valid_history(agent.history());

    agent
        .run_turn("three".into(), &sink, &approver)
        .await
        .unwrap();

    // The failed input and the new one were merged into one user message.
    let last_request = provider.requests().pop().unwrap();
    assert_eq!(
        last_request.messages,
        vec![
            Message::user_text("one"),
            Message {
                role: Role::Assistant,
                content: vec![text_block("first answer")],
            },
            Message {
                role: Role::User,
                content: vec![text_block("two"), text_block("three")],
            },
        ]
    );
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn a_failure_mid_stream_drops_the_partial_answer() {
    let provider = ScriptedProvider::new(vec![
        Script::Stream(vec![
            Ok(StreamEvent::TextDelta("Half an ans".into())),
            Err(ProviderError::Network("connection reset".into())),
        ]),
        text_reply("Full answer", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    let error = agent
        .run_turn("one".into(), &sink, &approver)
        .await
        .unwrap_err();

    assert_eq!(
        error,
        AgentError::Provider(ProviderError::Network("connection reset".into()))
    );
    // The partial text was shown as it arrived, but nothing else happened.
    assert_eq!(
        sink.take(),
        vec![AgentEvent::TextDelta {
            text: "Half an ans".into()
        }]
    );
    assert_eq!(agent.history(), &[Message::user_text("one")]);

    agent
        .run_turn("two".into(), &sink, &approver)
        .await
        .unwrap();

    assert_eq!(
        provider.requests()[1].messages,
        vec![Message {
            role: Role::User,
            content: vec![text_block("one"), text_block("two")],
        }]
    );
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn a_failure_after_tool_results_keeps_them_answered() {
    let read = FakeTool::new("read", true, ToolOutput::ok("contents"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({}))], usage(1, 1)),
        Script::FailToStart(ProviderError::Overloaded("busy".into())),
        text_reply("ok", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    let error = agent
        .run_turn("read".into(), &sink, &approver)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AgentError::Provider(ProviderError::Overloaded(_))
    ));
    assert_eq!(agent.history().len(), 3);
    assert_valid_history(agent.history());

    agent
        .run_turn("try again".into(), &sink, &approver)
        .await
        .unwrap();

    let history = agent.history();
    assert_eq!(history.len(), 4);
    assert_eq!(tool_results(&history[2]).len(), 1);
    assert_eq!(history[2].content.last(), Some(&text_block("try again")));
    assert_valid_history(history);
}

#[tokio::test]
async fn a_stream_that_ends_without_completing_is_a_provider_error() {
    let provider = ScriptedProvider::new(vec![Script::Stream(vec![Ok(StreamEvent::TextDelta(
        "partial".into(),
    ))])]);
    let mut agent = agent(&provider, vec![]);

    let error = agent
        .run_turn(
            "hi".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AgentError::Provider(ProviderError::Protocol(_))
    ));
    assert_eq!(agent.history(), &[Message::user_text("hi")]);
}

#[tokio::test]
async fn an_empty_assistant_message_is_not_added_to_the_history() {
    let provider = ScriptedProvider::new(vec![
        Script::Stream(vec![Ok(completed(
            vec![],
            StopReason::EndTurn,
            usage(4, 0),
        ))]),
        text_reply("Now with words.", usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![]);
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    let outcome = agent.run_turn("hi".into(), &sink, &approver).await.unwrap();

    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(
        sink.take(),
        vec![
            AgentEvent::StepFinished { usage: usage(4, 0) },
            AgentEvent::TurnFinished {
                stop_reason: StopReason::EndTurn,
                usage: usage(4, 0),
            },
        ]
    );
    assert_eq!(agent.history(), &[Message::user_text("hi")]);

    agent
        .run_turn("hello?".into(), &sink, &approver)
        .await
        .unwrap();
    assert_eq!(agent.history()[0].content.len(), 2);
    assert_valid_history(agent.history());
}

#[tokio::test]
async fn usage_is_summed_across_steps() {
    let read = FakeTool::new("read", true, ToolOutput::ok(""));
    let step = |input, output, cache_read, cache_creation| Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_creation,
    };
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({}))], step(100, 10, 0, 50)),
        tool_reply(&[("call_2", "read", json!({}))], step(20, 5, 150, 0)),
        text_reply("done", step(3, 7, 170, 1)),
    ]);
    let mut agent = agent(&provider, vec![read]);
    let sink = RecordingSink::default();

    let outcome = agent
        .run_turn("go".into(), &sink, &ScriptedApprover::default())
        .await
        .unwrap();

    assert_eq!(outcome.steps, 3);
    assert_eq!(outcome.usage, step(123, 22, 320, 51));
    let step_usages: Vec<Usage> = sink
        .take()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::StepFinished { usage } => Some(usage),
            AgentEvent::TurnFinished { usage, .. } => {
                assert_eq!(usage, step(123, 22, 320, 51));
                None
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        step_usages,
        [
            step(100, 10, 0, 50),
            step(20, 5, 150, 0),
            step(3, 7, 170, 1)
        ]
    );
}

#[tokio::test]
async fn a_channel_can_be_used_as_an_event_sink() {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    sender.emit(AgentEvent::TextDelta { text: "a".into() });
    assert_eq!(
        receiver.recv().await,
        Some(AgentEvent::TextDelta { text: "a".into() })
    );

    // A closed receiver is ignored rather than treated as an error.
    drop(receiver);
    sender.emit(AgentEvent::TextDelta { text: "b".into() });
}

#[test]
fn the_default_system_prompt_names_yular_the_directory_and_the_system() {
    let cwd = test_cwd();
    let prompt = default_system_prompt(&cwd);
    assert!(prompt.contains("yular"));
    assert!(prompt.contains(&cwd.display().to_string()));
    assert!(prompt.contains("Operating system:"));
    assert!(prompt.contains("edit"));
}

#[tokio::test]
async fn text_without_visible_characters_is_dropped_from_the_answer() {
    let read = FakeTool::new("read", true, ToolOutput::ok("contents"));
    let provider = ScriptedProvider::new(vec![
        Script::Stream(vec![Ok(completed(
            vec![
                text_block("\n"),
                tool_use_block("call_1", "read", json!({ "path": "a" })),
                text_block(""),
            ],
            StopReason::ToolUse,
            usage(1, 1),
        ))]),
        Script::Stream(vec![Ok(completed(
            vec![text_block("  \t ")],
            StopReason::EndTurn,
            usage(1, 1),
        ))]),
    ]);
    let mut agent = agent(&provider, vec![read]);

    agent
        .run_turn(
            "read a".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap();

    let history = agent.history();
    // The tool call stays; the blank text around it is gone. The final
    // answer had nothing visible at all, so it was not stored.
    assert_eq!(history.len(), 3);
    assert_eq!(
        history[1].content,
        vec![tool_use_block("call_1", "read", json!({ "path": "a" }))]
    );
    assert_valid_history(history);
}

#[tokio::test]
async fn blank_input_is_refused_and_leaves_the_history_alone() {
    let provider = ScriptedProvider::new(vec![]);
    let mut agent = agent(&provider, vec![]);

    let error = agent
        .run_turn(
            " \n ".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        AgentError::InvalidHistory(HistoryError::BlankText { index: 0 })
    );
    assert!(agent.history().is_empty());
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn an_invalid_history_is_never_sent() {
    // A provider that reuses a tool-use id produces a history no provider
    // accepts. The core notices before the next request instead of sending
    // it.
    let read = FakeTool::new("read", true, ToolOutput::ok("contents"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "read", json!({}))], usage(1, 1)),
        tool_reply(&[("call_1", "read", json!({}))], usage(1, 1)),
    ]);
    let mut agent = agent(&provider, vec![read]);

    let error = agent
        .run_turn(
            "go".into(),
            &RecordingSink::default(),
            &ScriptedApprover::default(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        AgentError::InvalidHistory(HistoryError::DuplicateToolUseId {
            index: 3,
            id: "call_1".into(),
        })
    );
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn a_tool_stopped_by_the_turns_token_is_reported_as_cancelled() {
    let read = FakeTool::new("read", true, ToolOutput::ok("contents"));
    let provider = ScriptedProvider::new(vec![
        tool_reply(&[("call_1", "slow", json!({}))], usage(1, 1)),
        text_reply("Stopped.", usage(1, 1)),
        tool_reply(&[("call_2", "read", json!({}))], usage(1, 1)),
        text_reply("Read.", usage(1, 1)),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(CancellingTool), read.clone()];
    let mut agent = Agent::new(provider.clone(), tools, config(10));
    let sink = RecordingSink::default();
    let approver = ScriptedApprover::default();

    agent.run_turn("go".into(), &sink, &approver).await.unwrap();

    let result = &tool_results(&agent.history()[2])[0];
    assert_eq!(result.status, ToolStatus::Cancelled);
    assert_eq!(result.content, ToolOutput::cancelled().content);
    assert!(sink.take().contains(&AgentEvent::ToolCallFinished {
        id: "call_1".into(),
        content: result.content.clone(),
        is_error: true,
    }));

    // The next turn gets a fresh token.
    agent
        .run_turn("again".into(), &sink, &approver)
        .await
        .unwrap();
    let calls = read.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].1.cancel.is_cancelled());
    assert_valid_history(agent.history());
}

//! The state machine driven end to end: keys and events in, effects and
//! plain-text frames out.

use std::str::FromStr;

use serde_json::json;
use yular_protocol::{
    ContentBlock, ErrorInfo, Message, RememberOption, Role, ToolResult, ToolStatus, ToolUse,
};

use super::*;
use crate::host::{McpServerStatus, SessionSummary};

const WIDTH: usize = 80;
const HEIGHT: usize = 30;

fn id(n: u32) -> SessionId {
    SessionId::from_str(&format!("0192f0c4-6b1e-7c3a-9d2f-{n:012x}")).unwrap()
}

fn view(n: u32) -> SessionView {
    SessionView {
        id: id(n),
        provider: "anthropic".into(),
        model: "claude-test".into(),
        credential: "API key".into(),
        cwd: "~/proj".into(),
        resumed: false,
        message_count: 0,
        warnings: Vec::new(),
        history: Vec::new(),
        notice: None,
        resumable: true,
    }
}

fn startup(initial: Result<SessionView, HostError>) -> StartupView {
    StartupView {
        version: "0.0.1".into(),
        language: Language::En,
        cwd: "~/proj".into(),
        allow_all: false,
        initial,
        notices: Vec::new(),
    }
}

fn enter() -> Key {
    Key::plain(KeyCode::Enter)
}

fn esc() -> Key {
    Key::plain(KeyCode::Esc)
}

/// An app with a clock, recording everything committed.
struct Harness {
    app: App,
    now: Instant,
    committed: Vec<String>,
    live: Vec<String>,
}

impl Harness {
    fn new(initial: Result<SessionView, HostError>) -> Harness {
        Harness::with(startup(initial))
    }

    fn with(startup: StartupView) -> Harness {
        let now = Instant::now();
        let mut harness = Harness {
            app: App::new(startup, now),
            now,
            committed: Vec::new(),
            live: Vec::new(),
        };
        harness.render();
        harness
    }

    fn session() -> Harness {
        Harness::new(Ok(view(1)))
    }

    fn render_at(&mut self, width: usize, height: usize) -> Frame {
        let frame = self.app.render(width, height);
        self.committed
            .extend(frame.commit.iter().map(|line| line.to_ansi(false)));
        self.live = frame.live.iter().map(|line| line.to_ansi(false)).collect();
        frame
    }

    fn render(&mut self) {
        self.render_at(WIDTH, HEIGHT);
    }

    fn key(&mut self, key: Key) -> Vec<Effect> {
        self.app.tick(self.now);
        let effects = self.app.input(Input::Key(key));
        self.render();
        effects
    }

    fn keys(&mut self, keys: &[Key]) -> Vec<Effect> {
        keys.iter().flat_map(|key| self.key(*key)).collect()
    }

    fn type_text(&mut self, text: &str) -> Vec<Effect> {
        text.chars().flat_map(|c| self.key(Key::char(c))).collect()
    }

    /// Types `text` and presses Enter.
    fn submit(&mut self, text: &str) -> Vec<Effect> {
        let mut effects = self.type_text(text);
        effects.extend(self.key(enter()));
        effects
    }

    fn event(&mut self, event: Event) -> Vec<Effect> {
        let session_id = self.app.session_id().cloned().unwrap_or_else(|| id(0));
        self.app.tick(self.now);
        let effects = self.app.event(EventEnvelope {
            session_id,
            seq: 1,
            event,
        });
        self.render();
        effects
    }

    fn events(&mut self, events: Vec<Event>) -> Vec<Effect> {
        events.into_iter().flat_map(|e| self.event(e)).collect()
    }

    fn advance(&mut self, by: Duration) {
        self.now += by;
        self.app.tick(self.now);
        self.render();
    }

    fn committed_text(&self) -> String {
        self.committed.join("\n")
    }

    fn live_text(&self) -> String {
        self.live.join("\n")
    }

    fn editor(&self) -> &str {
        self.app.editor.text()
    }

    /// Starts a turn with `prompt` and confirms it.
    fn start_turn(&mut self, prompt: &str) {
        let effects = self.submit(prompt);
        assert_eq!(
            effects,
            [Effect::Send(Command::SendInput {
                text: prompt.into()
            })]
        );
        self.event(Event::TurnStarted { turn: 1 });
    }

    fn finish_turn(&mut self) -> Vec<Effect> {
        self.event(Event::TurnFinished {
            turn: 1,
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
            steps: 1,
        })
    }
}

fn open(
    target: OpenTarget,
    provider: Option<AuthProvider>,
    model: Option<&str>,
    close: bool,
) -> Effect {
    Effect::Open {
        request: OpenRequest {
            target,
            provider,
            model: model.map(str::to_owned),
        },
        close_current: close,
    }
}

// --- Startup and a simple turn ---------------------------------------------------

#[test]
fn the_banner_shows_the_mascot_version_model_and_directory() {
    let harness = Harness::session();
    let text = harness.committed_text();
    assert!(text.contains("(  o o  )"), "{text}");
    assert!(text.contains("yular v0.0.1"));
    assert!(text.contains("claude-test · API key"));
    assert!(text.contains("~/proj"));
    assert!(text.contains("/help"));
    assert!(harness.committed[0].starts_with('╭'));
}

#[test]
fn a_credential_notice_is_shown_whenever_its_session_opens() {
    let notice = "Using ChatGPT plan. Manage usage: https://chatgpt.com/settings/usage";
    let mut harness = Harness::new(Ok(SessionView {
        notice: Some(notice.into()),
        ..view(1)
    }));
    assert_eq!(harness.committed_text().matches(notice).count(), 1);

    let effects = harness.submit("/model gpt-other");
    assert!(matches!(effects[..], [Effect::Open { .. }]));
    harness.app.open_finished(Ok(SessionView {
        model: "gpt-other".into(),
        notice: Some(notice.into()),
        ..view(1)
    }));
    harness.render();
    assert_eq!(harness.committed_text().matches(notice).count(), 2);
}

#[test]
fn a_simple_question_and_answer_turn() {
    let mut harness = Harness::session();
    harness.start_turn("hello");
    assert!(harness.committed_text().contains("> hello"));
    assert!(harness.live_text().contains("Thinking…"));
    assert!(harness.live_text().contains("esc to interrupt"));

    harness.event(Event::TextDelta {
        text: "Hi **there**".into(),
    });
    assert!(harness.live_text().contains("● Hi there"));
    assert!(harness.live_text().contains("Working…"));
    assert!(!harness.committed_text().contains("Hi there"));

    harness.advance(Duration::from_secs(3));
    assert!(harness.live_text().contains("3s"));

    harness.event(Event::StepFinished {
        usage: Usage {
            input_tokens: 1_200,
            output_tokens: 340,
            cache_read_input_tokens: 100,
            cache_creation_input_tokens: 0,
        },
    });
    assert!(harness.live_text().contains("↓ 340 tokens"));
    let effects = harness.finish_turn();
    assert!(effects.is_empty());
    assert!(harness.committed_text().contains("● Hi there"));
    let live = harness.live_text();
    assert!(!live.contains("Hi there"));
    assert!(!live.contains("Working"));
    let bar = harness.live.last().unwrap();
    assert!(bar.contains("claude-test · API key · ~/proj"), "{bar}");
    assert!(bar.contains("↑1.3k ↓340"), "{bar}");
    assert!(bar.contains("ctx 1.6k"), "{bar}");
    assert!(bar.contains("EN"));
    assert_eq!(harness.app.next_tick(), None);
}

#[test]
fn the_input_box_is_framed_with_a_prompt_and_the_cursor_in_it() {
    let mut harness = Harness::session();
    harness.type_text("abc");
    let frame = harness.render_at(40, 20);
    let live: Vec<String> = frame.live.iter().map(|l| l.text()).collect();
    let row = live.iter().position(|line| line.contains("> abc")).unwrap();
    assert!(live[row - 1].starts_with('╭'));
    assert!(live[row].starts_with("│ > abc"));
    assert_eq!(frame.cursor, Some((row, 7)));
}

#[test]
fn newlines_come_from_shift_enter_alt_enter_ctrl_j_and_a_trailing_backslash() {
    let mut harness = Harness::session();
    harness.type_text("a");
    harness.key(Key::shift(KeyCode::Enter));
    harness.type_text("b");
    harness.key(Key::alt(KeyCode::Enter));
    harness.type_text("c");
    harness.key(Key::ctrl('j'));
    harness.type_text("d\\");
    let effects = harness.key(enter());
    assert!(effects.is_empty());
    assert_eq!(harness.editor(), "a\nb\nc\nd\n");
}

#[test]
fn pasted_text_is_inserted_and_never_sent() {
    let mut harness = Harness::session();
    let effects = harness.app.input(Input::Paste("one\ntwo\n".into()));
    assert!(effects.is_empty());
    assert_eq!(harness.editor(), "one\ntwo\n");
}

#[test]
fn editing_keys_move_and_delete() {
    let mut harness = Harness::session();
    harness.type_text("foo bar baz");
    harness.key(Key::ctrl('w'));
    assert_eq!(harness.editor(), "foo bar ");
    harness.key(Key::ctrl('a'));
    harness.key(Key::ctrl('k'));
    assert_eq!(harness.editor(), "");
    harness.type_text("one two");
    harness.key(Key::alt(KeyCode::Left));
    harness.type_text("X");
    assert_eq!(harness.editor(), "one Xtwo");
    harness.key(Key::ctrl('e'));
    harness.key(Key::ctrl('u'));
    assert_eq!(harness.editor(), "");
}

#[test]
fn up_recalls_earlier_messages() {
    let mut harness = Harness::session();
    harness.start_turn("first");
    harness.finish_turn();
    harness.key(Key::plain(KeyCode::Up));
    assert_eq!(harness.editor(), "first");
}

// --- Tools ---------------------------------------------------------------------

fn call(id: &str, name: &str, summary: &str, input: serde_json::Value) -> Event {
    Event::ToolCallRequested {
        call: ToolCall {
            id: id.into(),
            name: name.into(),
            summary: summary.into(),
            input,
        },
    }
}

fn finished(id: &str, status: ToolStatus, content: &str) -> Event {
    Event::ToolCallFinished {
        id: id.into(),
        status,
        content: content.into(),
    }
}

#[test]
fn a_turn_with_tools_shows_a_diff_and_results() {
    let mut harness = Harness::session();
    harness.start_turn("fix it");
    harness.event(Event::TextDelta {
        text: "Let me look.".into(),
    });
    harness.event(call(
        "t1",
        "edit",
        "edit src/main.rs",
        json!({"path": "src/main.rs", "old_string": "a\nold line\nc", "new_string": "a\nnew line\nc"}),
    ));
    // The reply so far is printed before the tool.
    assert!(harness.committed_text().contains("● Let me look."));
    harness.event(Event::ToolCallStarted { id: "t1".into() });
    assert!(harness.live_text().contains("● edit src/main.rs"));
    harness.event(finished("t1", ToolStatus::Ok, "edited"));
    let text = harness.committed_text();
    assert!(text.contains("● edit src/main.rs"), "{text}");
    assert!(text.contains("⎿ src/main.rs: +1 −1"), "{text}");
    assert!(text.contains("- old line"));
    assert!(text.contains("+ new line"));
    assert!(text.find("- old line") < text.find("+ new line"));
    assert!(!harness.live_text().contains("edit src/main.rs"));

    harness.events(vec![
        call("t2", "shell", "shell: ls", json!({"command": "ls"})),
        Event::ToolCallStarted { id: "t2".into() },
        finished(
            "t2",
            ToolStatus::Ok,
            &(1..=10)
                .map(|n| format!("file{n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        call("t3", "read", "read big.rs", json!({"path": "big.rs"})),
        Event::ToolCallStarted { id: "t3".into() },
        finished("t3", ToolStatus::Ok, "l1\nl2\nl3\nl4\nl5\nl6"),
        call("t4", "read", "read gone.rs", json!({"path": "gone.rs"})),
        Event::ToolCallStarted { id: "t4".into() },
        finished("t4", ToolStatus::Error, "\nerror: no such file\nmore"),
        call(
            "t5",
            "write",
            "write new.txt (2 lines)",
            json!({"path": "new.txt", "content": "x\ny"}),
        ),
        Event::ToolCallStarted { id: "t5".into() },
        finished("t5", ToolStatus::Ok, "written"),
        call(
            "t6",
            "shell",
            "shell: rm -rf /",
            json!({"command": "rm -rf /"}),
        ),
        finished("t6", ToolStatus::Denied, "The user denied this call."),
        finished("nobody", ToolStatus::Cancelled, ""),
        call("t7", "mystery", "", json!(null)),
        finished("t7", ToolStatus::Ok, ""),
    ]);
    let text = harness.committed_text();
    // The shell shows its last lines, the read its first.
    assert!(text.contains("… +4 lines\n    file5"), "{text}");
    assert!(text.contains("file10"));
    assert!(text.contains("⎿ l1"));
    assert!(text.contains("    … +2 lines"));
    assert!(!text.contains("l5"));
    assert!(text.contains("⎿ error: no such file"));
    assert!(!text.contains("more"));
    assert!(text.contains("⎿ + x"));
    assert!(text.contains("● shell: rm -rf /\n  ⎿ Denied"));
    assert!(text.contains("unknown tool call nobody\n  ⎿ Cancelled"));
    assert!(text.contains("● mystery\n  ⎿ (no output)"));
}

// --- Approvals -------------------------------------------------------------------

fn approval(options: Vec<RememberOption>) -> Event {
    Event::ApprovalRequested {
        request: ApprovalRequest {
            request_id: "q1".into(),
            tool_use_id: "t1".into(),
            tool_name: "edit".into(),
            summary: "edit src/lib.rs".into(),
            input: json!({"path": "src/lib.rs", "old_string": "x = 1", "new_string": "x = 2"}),
            access: AccessInfo::Write {
                path: "/p/src/lib.rs".into(),
            },
            options,
        },
    }
}

fn remember_options() -> Vec<RememberOption> {
    vec![
        RememberOption {
            id: "file-session".into(),
            label: "This file".into(),
            scope: GrantScope::Session,
        },
        RememberOption {
            id: "dir-project".into(),
            label: "Files in src/".into(),
            scope: GrantScope::Project,
        },
    ]
}

fn resolve(decision: ApprovalDecision) -> Vec<Effect> {
    vec![Effect::Send(Command::ResolveApproval {
        request_id: "q1".into(),
        decision,
    })]
}

fn asked() -> Harness {
    let mut harness = Harness::session();
    harness.start_turn("change it");
    harness.event(approval(remember_options()));
    harness
}

#[test]
fn the_approval_dialog_shows_the_question_the_diff_and_every_answer() {
    let harness = asked();
    let live = harness.live_text();
    assert!(live.contains("Change a file"), "{live}");
    assert!(live.contains("edit src/lib.rs"));
    assert!(live.contains("- x = 1"));
    assert!(live.contains("+ x = 2"));
    assert!(live.contains("❯ 1. Yes"));
    assert!(live.contains("2. Yes, and remember: This file (this session)"));
    assert!(live.contains("3. Yes, and remember: Files in src/ (this project)"));
    assert!(live.contains("4. No"));
    assert!(live.contains("5. No, and tell yular what to do instead"));
    assert!(live.contains("esc to deny"));
    assert!(!live.contains("esc to interrupt"));
    assert!(!live.contains("│ > "));
}

#[test]
fn every_approval_answer_resolves_the_request() {
    let mut harness = asked();
    assert_eq!(harness.key(enter()), resolve(ApprovalDecision::Allow));
    assert!(
        harness
            .committed_text()
            .contains("edit src/lib.rs — Allowed")
    );
    assert!(!harness.live_text().contains("Yes, and remember"));

    let mut harness = asked();
    harness.key(Key::plain(KeyCode::Down));
    assert!(harness.live_text().contains("❯ 2. Yes, and remember"));
    assert_eq!(
        harness.key(enter()),
        resolve(ApprovalDecision::AllowAndRemember {
            option_id: "file-session".into()
        })
    );
    assert!(
        harness
            .committed_text()
            .contains("Allowed and remembered: This file")
    );

    let mut harness = asked();
    assert_eq!(
        harness.key(Key::char('3')),
        resolve(ApprovalDecision::AllowAndRemember {
            option_id: "dir-project".into()
        })
    );

    let mut harness = asked();
    assert_eq!(
        harness.key(Key::char('4')),
        resolve(ApprovalDecision::Deny { reason: None })
    );
    assert!(harness.committed_text().contains("— Denied"));

    let mut harness = asked();
    assert_eq!(
        harness.key(Key::char('y')),
        resolve(ApprovalDecision::Allow)
    );
    let mut harness = asked();
    assert_eq!(
        harness.key(Key::char('n')),
        resolve(ApprovalDecision::Deny { reason: None })
    );
    let mut harness = asked();
    assert_eq!(
        harness.key(esc()),
        resolve(ApprovalDecision::Deny { reason: None })
    );
}

#[test]
fn denying_with_a_reason_asks_for_it_first() {
    let mut harness = asked();
    assert!(harness.key(Key::char('5')).is_empty());
    assert!(
        harness
            .live_text()
            .contains("What should yular do instead?")
    );
    // Esc goes back to the answers; choosing again opens the box again.
    harness.key(esc());
    assert!(
        !harness
            .live_text()
            .contains("What should yular do instead?")
    );
    assert!(harness.live_text().contains("❯ 5. No, and tell"));
    harness.keys(&[Key::plain(KeyCode::Up), Key::plain(KeyCode::Down), enter()]);
    assert!(harness.type_text("use a new file").is_empty());
    let frame = harness.render_at(WIDTH, HEIGHT);
    let (row, col) = frame.cursor.unwrap();
    assert!(frame.live[row].text().contains("> use a new file"));
    assert_eq!(col, 4 + "use a new file".len());
    assert_eq!(
        harness.key(enter()),
        resolve(ApprovalDecision::Deny {
            reason: Some("use a new file".into())
        })
    );
    assert!(harness.committed_text().contains("Denied: use a new file"));
}

#[test]
fn an_approval_without_options_offers_yes_and_no() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    harness.event(approval(Vec::new()));
    assert!(!harness.live_text().contains("remember"));
    assert!(harness.live_text().contains("2. No"));
    harness.key(Key::char('3'));
    assert!(
        harness
            .live_text()
            .contains("What should yular do instead?")
    );
    assert_eq!(
        harness.key(enter()),
        resolve(ApprovalDecision::Deny { reason: None })
    );
}

#[test]
fn an_interrupted_turn_closes_the_dialog() {
    let mut harness = asked();
    assert_eq!(
        harness.key(Key::ctrl('c')),
        [Effect::Send(Command::Interrupt)]
    );
    assert!(!harness.live_text().contains("Change a file"));
    let mut harness = asked();
    harness.event(Event::TurnInterrupted {
        turn: 1,
        usage: Usage::default(),
        steps: 1,
    });
    assert!(!harness.live_text().contains("Change a file"));
    assert!(harness.committed_text().contains("Interrupted"));
    assert!(harness.live_text().contains("│ > "));
}

// --- Queue, interrupting, exiting ------------------------------------------------------

#[test]
fn input_sent_during_a_turn_is_queued_and_sent_when_it_ends() {
    let mut harness = Harness::session();
    harness.start_turn("first");
    assert!(harness.submit("second").is_empty());
    assert!(harness.live_text().contains("↳ second  · queued"));
    assert!(!harness.committed_text().contains("> second"));
    assert!(harness.live_text().contains("enter to queue"));
    let effects = harness.finish_turn();
    assert_eq!(
        effects,
        [Effect::Send(Command::SendInput {
            text: "second".into()
        })]
    );
    assert!(harness.committed_text().contains("> second"));
    assert!(!harness.live_text().contains("queued"));
    assert!(harness.app.is_busy());
}

#[test]
fn a_failed_or_interrupted_turn_puts_the_queue_back_into_the_input_box() {
    let mut harness = Harness::session();
    harness.start_turn("first");
    harness.submit("a");
    harness.submit("b");
    harness.type_text("c");
    harness.event(Event::TurnInterrupted {
        turn: 1,
        usage: Usage::default(),
        steps: 1,
    });
    assert_eq!(harness.editor(), "a\nb\nc");
    assert!(!harness.live_text().contains("queued"));

    harness.key(Key::ctrl('c'));
    harness.start_turn("again");
    harness.submit("later");
    let effects = harness.event(Event::TurnFailed {
        turn: 2,
        error: ErrorInfo {
            kind: ErrorKind::RateLimited,
            message: "slow down".into(),
            retry_after_ms: Some(1_500),
        },
        usage: Usage::default(),
        steps: 1,
    });
    assert!(effects.is_empty());
    assert_eq!(harness.editor(), "later");
    let text = harness.committed_text();
    assert!(text.contains("Error: slow down"));
    assert!(text.contains("try again in 2s"));
}

#[test]
fn turn_failures_point_to_the_fix() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    harness.event(Event::TurnFailed {
        turn: 1,
        error: ErrorInfo {
            kind: ErrorKind::Auth,
            message: "invalid key".into(),
            retry_after_ms: None,
        },
        usage: Usage::default(),
        steps: 1,
    });
    assert!(
        harness
            .committed_text()
            .contains("Error: invalid key\n  Sign in again with /login.")
    );
    harness.start_turn("y");
    harness.event(Event::TurnFinished {
        turn: 2,
        stop_reason: StopReason::MaxTokens,
        usage: Usage::default(),
        steps: 1,
    });
    assert!(harness.committed_text().contains("output token limit"));
    harness.events(vec![
        Event::CommandRejected {
            reason: "busy".into(),
        },
        Event::Warning {
            message: "could not save".into(),
        },
    ]);
    let text = harness.committed_text();
    assert!(text.contains("Not accepted: busy"));
    assert!(text.contains("Warning: could not save"));
}

#[test]
fn a_rejected_input_ends_the_turn_that_never_started() {
    let mut harness = Harness::session();
    harness.submit("hi");
    assert!(harness.app.is_busy());
    harness.event(Event::CommandRejected {
        reason: "a turn is running".into(),
    });
    assert!(!harness.app.is_busy());
}

#[test]
fn esc_and_ctrl_c_interrupt_a_running_turn_once() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    assert_eq!(harness.key(esc()), [Effect::Send(Command::Interrupt)]);
    assert!(harness.live_text().contains("Interrupting…"));
    assert!(harness.key(esc()).is_empty());
    assert!(harness.key(Key::ctrl('c')).is_empty());

    let mut harness = Harness::session();
    harness.start_turn("x");
    assert_eq!(
        harness.key(Key::ctrl('c')),
        [Effect::Send(Command::Interrupt)]
    );
}

fn retrying(attempt: u32, delay_ms: u64) -> Event {
    Event::Retrying {
        attempt,
        max_attempts: 5,
        delay_ms,
        error: ErrorInfo {
            kind: ErrorKind::Overloaded,
            message: "provider overloaded: Overloaded\nmore detail".into(),
            retry_after_ms: None,
        },
    }
}

#[test]
fn a_retry_counts_down_in_the_status_line_and_leaves_a_muted_note() {
    let mut harness = Harness::session();
    harness.start_turn("hello");
    harness.event(retrying(1, 2_000));
    let live = harness.live_text();
    assert!(live.contains("Retrying in 2s…"), "{live}");
    assert!(live.contains("attempt 2/5"), "{live}");
    assert!(live.contains("esc to interrupt"), "{live}");
    let committed = harness.committed_text();
    assert!(
        committed.contains(
            "Temporary error: provider overloaded: Overloaded — retrying (attempt 2 of 5)"
        ),
        "{committed}"
    );
    assert!(!committed.contains("more detail"), "{committed}");

    harness.advance(Duration::from_millis(1_200));
    assert!(harness.live_text().contains("Retrying in 1s…"));
    // Once the wait is over the next attempt is running.
    harness.advance(Duration::from_secs(1));
    let live = harness.live_text();
    assert!(live.contains("Thinking…"), "{live}");
    assert!(!live.contains("Retrying"), "{live}");

    // A second retry, then the answer streams normally.
    harness.event(retrying(2, 4_000));
    assert!(harness.live_text().contains("attempt 3/5"));
    harness.event(Event::TextDelta { text: "Hi".into() });
    let live = harness.live_text();
    assert!(live.contains("Working…"), "{live}");
    assert!(!live.contains("Retrying"), "{live}");
    harness.finish_turn();
    assert!(!harness.app.is_busy());
}

#[test]
fn a_retry_wait_can_be_interrupted_with_esc() {
    let mut harness = Harness::session();
    harness.start_turn("hello");
    harness.event(retrying(1, 8_000));
    assert_eq!(harness.key(esc()), [Effect::Send(Command::Interrupt)]);
    let live = harness.live_text();
    assert!(live.contains("Interrupting…"), "{live}");
    assert!(!live.contains("Retrying"), "{live}");
}

#[test]
fn a_retry_is_shown_in_turkish_too() {
    let mut harness = Harness::with(StartupView {
        language: Language::Tr,
        ..startup(Ok(view(1)))
    });
    harness.start_turn("merhaba");
    harness.event(retrying(1, 1_000));
    let live = harness.live_text();
    assert!(live.contains("1 sn sonra yeniden denenecek…"), "{live}");
    assert!(live.contains("deneme 2/5"), "{live}");
    assert!(live.contains("kesmek için esc"), "{live}");
    assert!(
        harness.committed_text().contains(
            "Geçici hata: provider overloaded: Overloaded — yeniden denenecek (deneme 2/5)"
        )
    );
}

#[test]
fn ctrl_c_clears_the_input_before_anything_else() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    harness.type_text("draft");
    assert!(harness.key(Key::ctrl('c')).is_empty());
    assert_eq!(harness.editor(), "");
    assert!(harness.app.is_busy());
}

#[test]
fn ctrl_c_twice_exits_and_prints_how_to_resume() {
    let mut harness = Harness::session();
    assert!(harness.key(Key::ctrl('c')).is_empty());
    assert!(harness.live_text().contains("Press Ctrl+C again to exit"));
    assert_eq!(harness.app.next_tick(), Some(EXIT_WINDOW));
    assert_eq!(harness.key(Key::ctrl('c')), [Effect::Exit]);
    assert!(harness.app.is_exiting());
    let text = harness.committed_text();
    assert!(
        text.contains("Resume with: yular --resume 00000001"),
        "{text}"
    );
    // Nothing is handled after exiting.
    assert!(harness.submit("more").is_empty());
}

#[test]
fn a_second_ctrl_c_after_the_window_only_warns_again() {
    let mut harness = Harness::session();
    harness.key(Key::ctrl('c'));
    harness.advance(EXIT_WINDOW + Duration::from_millis(1));
    assert!(!harness.live_text().contains("Press Ctrl+C again"));
    assert!(harness.key(Key::ctrl('c')).is_empty());
    assert!(harness.live_text().contains("Press Ctrl+C again"));
}

#[test]
fn ctrl_d_exits_only_on_an_empty_input_and_ctrl_l_redraws() {
    let mut harness = Harness::session();
    harness.type_text("ab");
    harness.key(Key::plain(KeyCode::Home));
    assert!(harness.key(Key::ctrl('d')).is_empty());
    assert_eq!(harness.editor(), "b");
    assert_eq!(harness.key(Key::ctrl('l')), [Effect::ClearScreen]);
    harness.key(Key::ctrl('c'));
    assert_eq!(harness.key(Key::ctrl('d')), [Effect::Exit]);
}

// --- The slash menu --------------------------------------------------------------

#[test]
fn the_slash_menu_filters_as_you_type() {
    let mut harness = Harness::session();
    harness.type_text("/");
    let live = harness.live_text();
    assert!(live.contains("❯ /help"), "{live}");
    assert!(live.contains("Show the commands and keys"));
    harness.type_text("lo");
    let live = harness.live_text();
    assert!(live.contains("❯ /login [anthropic|openai]"), "{live}");
    assert!(live.contains("/logout"));
    assert!(!live.contains("/help"));
    harness.type_text("x");
    assert!(harness.live_text().contains("No matching command"));
}

#[test]
fn tab_completes_and_arrows_choose() {
    let mut harness = Harness::session();
    harness.type_text("/lo");
    harness.key(Key::plain(KeyCode::Down));
    assert!(harness.live_text().contains("❯ /logout"));
    harness.key(Key::plain(KeyCode::Tab));
    assert_eq!(harness.editor(), "/logout ");
    // With a space typed the menu is gone.
    assert!(!harness.live_text().contains("/login"));

    let mut harness = Harness::session();
    harness.type_text("/st");
    harness.key(Key::plain(KeyCode::Tab));
    assert_eq!(harness.editor(), "/status");
}

#[test]
fn enter_runs_the_selected_command_and_esc_closes_the_menu() {
    let mut harness = Harness::session();
    harness.type_text("/he");
    assert!(harness.key(enter()).is_empty());
    let text = harness.committed_text();
    assert!(text.contains("> /help"));
    assert!(text.contains("Commands"));
    assert!(text.contains("/resume [id]"));
    assert!(text.contains("(/sessions)"));
    assert!(text.contains("Keys"));

    let mut harness = Harness::session();
    harness.type_text("/");
    harness.key(esc());
    assert!(!harness.live_text().contains("/help"));
    assert!(harness.live_text().contains("/ for commands"));
    harness.type_text("h");
    assert!(harness.live_text().contains("❯ /help"));
}

#[test]
fn unknown_commands_and_bad_arguments_are_reported() {
    let mut harness = Harness::session();
    harness.type_text("/zz");
    harness.key(esc());
    assert!(harness.key(enter()).is_empty());
    assert!(harness.committed_text().contains("Unknown command /zz."));
    harness.submit("/provider");
    let text = harness.committed_text();
    assert!(
        text.contains("/provider needs an argument. Usage: /provider <anthropic|openai> [model]"),
        "{text}"
    );
    harness.submit("/login gemini");
    assert!(
        harness
            .committed_text()
            .contains("/login does not take gemini.")
    );
}

#[test]
fn a_path_is_a_message_not_a_command() {
    let mut harness = Harness::session();
    let effects = harness.submit("/usr/bin is missing");
    assert_eq!(
        effects,
        [Effect::Send(Command::SendInput {
            text: "/usr/bin is missing".into()
        })]
    );
}

// --- Slash commands and host results --------------------------------------------------

#[test]
fn help_and_status_work_during_a_turn_but_session_commands_do_not() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    for command in [
        "/model m",
        "/provider openai",
        "/resume",
        "/new",
        "/login",
        "/logout",
    ] {
        assert!(harness.submit(command).is_empty(), "{command}");
    }
    assert!(
        harness
            .committed_text()
            .contains("A turn is running; press esc")
    );
    assert_eq!(harness.submit("/status"), [Effect::AuthStatus]);
}

#[test]
fn status_shows_the_session_and_the_sign_in_report() {
    let mut harness = Harness::session();
    assert_eq!(harness.submit("/status"), [Effect::AuthStatus]);
    let text = harness.committed_text();
    for expected in [
        "Version: 0.0.1",
        "Session: 0192f0c4-6b1e-7c3a-9d2f-000000000001",
        "Model: claude-test",
        "Provider: anthropic",
        "Credential: API key",
        "Directory: ~/proj",
        "Auto-approve: off",
        "Language: English",
    ] {
        assert!(text.contains(expected), "{expected} in {text}");
    }
    harness
        .app
        .auth_status_received(vec!["Anthropic: API key (env)".into()]);
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Sign-in:\n    Anthropic: API key (env)")
    );
}

#[test]
fn model_shows_or_reopens_the_session_with_another_model() {
    let mut harness = Harness::session();
    assert!(harness.submit("/model").is_empty());
    assert!(
        harness
            .committed_text()
            .contains("Model: claude-test. Change it with /model <id>.")
    );
    assert_eq!(
        harness.submit("/model claude-big"),
        [open(
            OpenTarget::Current(id(1)),
            None,
            Some("claude-big"),
            true
        )]
    );
    assert!(harness.live_text().contains("Opening the session…"));
    // While it opens there is no session to talk to.
    assert!(harness.submit("hi").is_empty());
    assert!(
        harness
            .committed_text()
            .contains("Wait for the current operation")
    );
    let mut reopened = view(1);
    reopened.model = "claude-big".into();
    reopened.resumed = true;
    assert!(harness.app.open_finished(Ok(reopened)).is_empty());
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Session 00000001 reopened · claude-big · API key")
    );
    assert!(harness.live.last().unwrap().contains("claude-big"));
}

#[test]
fn provider_reopens_the_session_with_the_other_provider() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/provider openai gpt-x"),
        [open(
            OpenTarget::Current(id(1)),
            Some(AuthProvider::OpenAi),
            Some("gpt-x"),
            true
        )]
    );
    harness
        .app
        .open_finished(Err(HostError::new("no OpenAI credentials")));
    harness.render();
    let text = harness.committed_text();
    assert!(text.contains("Could not open the session: no OpenAI credentials"));
    assert!(text.contains("return to it with /resume 00000001"));
    assert!(harness.live.last().unwrap().contains("no session"));
    assert_eq!(harness.app.session_id(), None);
}

#[test]
fn resume_lists_sessions_and_opens_the_chosen_one_with_its_history() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/resume"),
        [Effect::ListSessions { all: false }]
    );
    assert!(harness.live_text().contains("Loading sessions…"));
    let summary = |n: u32, title: &str| SessionSummary {
        id: id(n),
        title: title.into(),
        updated_at_ms: 1_000_000 - 5 * 60_000,
        message_count: 4,
        cwd: "~/other".into(),
        provider: "anthropic".into(),
        model: "claude-test".into(),
    };
    harness.app.sessions_listed(
        Ok(vec![summary(2, "fix the\nparser"), summary(3, "")]),
        1_000_000,
    );
    harness.render();
    let live = harness.live_text();
    assert!(live.contains("Resume a session"), "{live}");
    assert!(
        live.contains("❯ 1. fix the parser  00000002 · 5m ago · 4 messages"),
        "{live}"
    );
    assert!(live.contains("2. (untitled)"));
    assert!(!live.contains("~/other"));
    // `a` lists every directory.
    assert_eq!(
        harness.key(Key::char('a')),
        [Effect::ListSessions { all: true }]
    );
    harness
        .app
        .sessions_listed(Ok(vec![summary(2, "fix the parser")]), 1_000_000);
    harness.render();
    assert!(harness.live_text().contains("(all directories)"));
    assert!(harness.live_text().contains("~/other"));
    assert_eq!(
        harness.key(enter()),
        [open(
            OpenTarget::Resume(id(2).to_string()),
            None,
            None,
            true
        )]
    );
    let mut resumed = view(2);
    resumed.resumed = true;
    resumed.message_count = 2;
    resumed.history = vec![
        Message::user_text("what is 2+2?"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text("It is **4**.")],
        },
    ];
    harness.app.open_finished(Ok(resumed));
    harness.render();
    let text = harness.committed_text();
    assert!(text.contains("──────"));
    assert!(text.contains("> what is 2+2?"));
    assert!(text.contains("● It is 4."));
    assert!(text.contains("Resumed session 00000002 (2 messages)"));
    assert_eq!(harness.app.session_id(), Some(&id(2)));
}

#[test]
fn resume_with_an_id_opens_it_directly_and_errors_are_shown() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/resume ab12"),
        [open(OpenTarget::Resume("ab12".into()), None, None, true)]
    );
    harness
        .app
        .open_finished(Err(HostError::new("no session matches ab12")));
    harness.render();
    assert!(harness.committed_text().contains("no session matches ab12"));

    let mut harness = Harness::session();
    assert!(harness.submit("/resume 00000001").is_empty());
    assert!(harness.committed_text().contains("already open"));
    harness.submit("/sessions");
    harness
        .app
        .sessions_listed(Err(HostError::new("disk full")), 0);
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Could not list the sessions: disk full")
    );
    harness.submit("/resume");
    harness.app.sessions_listed(Ok(Vec::new()), 0);
    harness.render();
    assert!(
        harness
            .live_text()
            .contains("No saved sessions in this directory.")
    );
    harness.key(esc());
    assert!(harness.live_text().contains("│ > "));
}

#[test]
fn new_starts_a_fresh_session_after_a_divider() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/new"),
        [open(
            OpenTarget::New,
            Some(AuthProvider::Anthropic),
            None,
            true
        )]
    );
    assert!(harness.committed_text().contains(&"─".repeat(WIDTH)));
    harness.app.open_finished(Ok(view(5)));
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("New session 00000005 · claude-test · API key")
    );
    assert_eq!(harness.submit("/clear").len(), 1);
}

#[test]
fn login_reports_progress_and_reopens_the_session_it_affects() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/login anthropic"),
        [Effect::Login(AuthProvider::Anthropic)]
    );
    assert!(
        harness
            .live_text()
            .contains("Waiting for the browser… (esc to cancel)")
    );
    harness
        .app
        .host_progress("Open https://claude.ai/oauth?x=1".into());
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Open https://claude.ai/oauth?x=1")
    );
    assert_eq!(
        harness.app.login_finished(Ok(())),
        [open(OpenTarget::Current(id(1)), None, None, true)]
    );
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Signed in to Anthropic (Claude).")
    );
    harness.app.open_finished(Ok(view(1)));
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Session 00000001 reopened")
    );

    // Another provider only gets a note.
    assert_eq!(harness.submit("/login"), []);
    assert!(harness.live_text().contains("Sign in to which provider?"));
    assert_eq!(
        harness.key(Key::char('2')),
        [Effect::Login(AuthProvider::OpenAi)]
    );
    assert!(harness.app.login_finished(Ok(())).is_empty());
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("switch with /provider openai")
    );

    // A failure is shown.
    harness.submit("/login openai");
    harness
        .app
        .login_finished(Err(HostError::new("state mismatch")));
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Sign-in failed: state mismatch")
    );
}

#[test]
fn esc_cancels_a_sign_in_and_its_late_result_is_ignored() {
    let mut harness = Harness::session();
    harness.submit("/login openai");
    assert_eq!(harness.key(esc()), [Effect::CancelHost]);
    assert!(harness.committed_text().contains("Sign-in cancelled."));
    assert!(!harness.live_text().contains("Waiting for the browser"));
    assert!(harness.app.login_finished(Ok(())).is_empty());
    assert_eq!(harness.app.next_tick(), None);
}

#[test]
fn logout_reopens_a_session_that_used_the_provider() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/logout anthropic --forget"),
        [Effect::Logout {
            provider: AuthProvider::Anthropic,
            forget: true
        }]
    );
    assert!(harness.live_text().contains("Signing out…"));
    assert_eq!(
        harness.app.logout_finished(Ok(())),
        [open(OpenTarget::Current(id(1)), None, None, true)]
    );
    harness
        .app
        .open_finished(Err(HostError::new("no credentials")));
    harness.render();
    let text = harness.committed_text();
    assert!(text.contains("Signed out of Anthropic (Claude)."));
    assert!(text.contains("Could not open the session: no credentials"));
    assert_eq!(harness.app.session_id(), None);

    let mut harness = Harness::session();
    harness.submit("/logout");
    assert_eq!(
        harness.keys(&[Key::plain(KeyCode::Down), enter()]),
        [Effect::Logout {
            provider: AuthProvider::OpenAi,
            forget: false
        }]
    );
    assert!(harness.app.logout_finished(Ok(())).is_empty());
    harness.submit("/logout openai");
    harness.app.logout_finished(Err(HostError::new("nope")));
    harness.render();
    assert!(harness.committed_text().contains("Sign-out failed: nope"));
}

#[test]
fn starting_without_a_session_then_signing_in_opens_one() {
    let mut harness = Harness::new(Err(HostError::sign_in_needed("no credentials found")));
    let text = harness.committed_text();
    assert!(text.contains("no session — sign in with /login"), "{text}");
    assert!(text.contains("Error: no credentials found"));
    assert!(text.contains("Sign in with /login to start."));
    assert!(harness.live.last().unwrap().contains("no session · ~/proj"));

    // A message is kept, not lost.
    assert!(harness.submit("hello").is_empty());
    assert_eq!(harness.editor(), "hello");
    assert!(
        harness
            .committed_text()
            .contains("No session is open. Sign in with /login first")
    );
    assert!(harness.submit("/model x").is_empty());

    harness.key(Key::ctrl('c'));
    assert_eq!(
        harness.submit("/login anthropic"),
        [Effect::Login(AuthProvider::Anthropic)]
    );
    assert_eq!(
        harness.app.login_finished(Ok(())),
        [open(
            OpenTarget::New,
            Some(AuthProvider::Anthropic),
            None,
            false
        )]
    );
    harness.app.open_finished(Ok(view(7)));
    harness.render();
    assert!(harness.committed_text().contains("New session 00000007"));
    assert_eq!(
        harness.submit("hello"),
        [Effect::Send(Command::SendInput {
            text: "hello".into()
        })]
    );
}

#[test]
fn language_switches_at_once_and_is_saved() {
    let mut harness = Harness::session();
    assert_eq!(
        harness.submit("/language tr"),
        [Effect::SaveLanguage(Language::Tr)]
    );
    assert_eq!(harness.app.language(), Language::Tr);
    assert!(harness.committed_text().contains("Dil: Türkçe"));
    let live = harness.live_text();
    assert!(live.contains("komutlar için /"), "{live}");
    assert!(harness.live.last().unwrap().contains("TR"));
    harness.type_text("/");
    assert!(harness.live_text().contains("Komutları ve tuşları göster"));
    harness.key(Key::ctrl('c'));
    harness.start_turn("merhaba");
    assert!(harness.live_text().contains("Düşünüyor…"));
    assert!(harness.live_text().contains("kesmek için esc"));
    harness.app.language_saved(Err(HostError::new("read-only")));
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("Dil kaydedilemedi: read-only")
    );
}

#[test]
fn language_without_an_argument_offers_a_picker() {
    let mut harness = Harness::session();
    assert!(harness.submit("/lang").is_empty());
    let live = harness.live_text();
    assert!(live.contains("Interface language"));
    assert!(live.contains("❯ 1. English  en"));
    assert!(live.contains("2. Türkçe  tr"));
    assert_eq!(
        harness.keys(&[Key::plain(KeyCode::Down), enter()]),
        [Effect::SaveLanguage(Language::Tr)]
    );
}

#[test]
fn exit_prints_how_to_resume() {
    let mut harness = Harness::session();
    assert_eq!(harness.submit("/quit"), [Effect::Exit]);
    assert!(harness.committed_text().contains("yular --resume 00000001"));
}

#[test]
fn exiting_a_session_that_is_not_saved_prints_no_way_to_resume_it() {
    let mut harness = Harness::new(Ok(SessionView {
        resumable: false,
        ..view(1)
    }));
    assert_eq!(harness.submit("/exit"), [Effect::Exit]);
    let text = harness.committed_text();
    assert!(!text.contains("--resume"), "{text}");
}

#[test]
fn status_says_when_the_session_is_not_saved() {
    let mut harness = Harness::new(Ok(SessionView {
        resumable: false,
        ..view(1)
    }));
    harness.submit("/status");
    let text = harness.committed_text();
    assert!(
        text.contains("Session: 0192f0c4-6b1e-7c3a-9d2f-000000000001 (not saved"),
        "{text}"
    );

    let mut harness = Harness::session();
    harness.submit("/status");
    let text = harness.committed_text();
    assert!(!text.contains("not saved"), "{text}");
}

#[test]
fn a_startup_failure_signing_in_would_not_fix_shows_no_sign_in_hint() {
    let harness = Harness::new(Err(HostError::new("no session matches yokboyle")));
    let text = harness.committed_text();
    assert!(
        text.contains("Error: no session matches yokboyle"),
        "{text}"
    );
    assert!(!text.contains(Language::En.text(Text::StartHint)), "{text}");

    let harness = Harness::new(Err(HostError::sign_in_needed("no credentials found")));
    assert!(
        harness
            .committed_text()
            .contains(Language::En.text(Text::StartHint))
    );
}

#[test]
fn a_failed_open_without_a_session_hints_at_signing_in_only_when_that_fixes_it() {
    let mut harness = Harness::new(Err(HostError::new("no session matches x")));
    harness.submit("/resume ab12");
    harness
        .app
        .open_finished(Err(HostError::new("no session matches ab12")));
    harness.render();
    let text = harness.committed_text();
    assert!(text.contains("Could not open the session: no session matches ab12"));
    assert!(!text.contains(Language::En.text(Text::StartHint)), "{text}");

    harness.submit("/new");
    harness
        .app
        .open_finished(Err(HostError::sign_in_needed("no credentials")));
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains(Language::En.text(Text::StartHint))
    );
}

// --- Resumed history ------------------------------------------------------------------

#[test]
fn a_resumed_session_shows_the_end_of_its_history() {
    let mut history = Vec::new();
    for n in 0..12 {
        history.push(Message::user_text(format!("question {n}")));
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text(format!("answer {n}"))],
        });
    }
    history.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse(ToolUse {
            id: "u1".into(),
            name: "read".into(),
            input: json!({"path": "src/x.rs"}),
        })],
    });
    history.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult(ToolResult {
            tool_use_id: "u1".into(),
            content: "missing file".into(),
            status: ToolStatus::Error,
        })],
    });
    let mut view = view(9);
    view.resumed = true;
    view.message_count = history.len() as u64;
    view.history = history;
    let harness = Harness::new(Ok(view));
    let text = harness.committed_text();
    assert!(text.contains("… 6 earlier messages"), "{text}");
    assert!(!text.contains("question 2\n"));
    assert!(text.contains("> question 3"));
    assert!(text.contains("● answer 11"));
    assert!(text.contains("● read src/x.rs\n  ⎿ missing file"));
    assert!(text.contains("Resumed session 00000009 (26 messages)"));
    assert!(text.find("> question 3") < text.find("Resumed session"));
}

// --- Streaming ---------------------------------------------------------------------------

const REPLY: &str = "# Plan\n\nFirst we read the file.\nIt is long.\n\n```rust\nfn main() {\n\n    println!(\"hi\");\n}\n```\n\n- one\n- two\n\n\n\n1. a\n\n2. b\n\n> quoted\n\n~~~\nfence\n\n~~~\nLast **words** here.";

/// The lines committed for a reply sent in `pieces`, rendering after each.
fn stream(pieces: &[&str]) -> Vec<String> {
    let mut harness = Harness::session();
    harness.start_turn("go");
    let start = harness.committed.len();
    for piece in pieces {
        harness.event(Event::TextDelta {
            text: (*piece).into(),
        });
    }
    harness.finish_turn();
    assert!(!harness.live_text().contains("Last"));
    harness.committed[start..].to_vec()
}

/// Cuts `text` into pieces at pseudo-random character boundaries.
fn split(text: &str, seed: u64) -> Vec<&str> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < text.len() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let mut end = (start + 1 + (state >> 33) as usize % 12).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        pieces.push(&text[start..end]);
        start = end;
    }
    pieces
}

#[test]
fn a_streamed_reply_is_committed_without_loss_or_repetition() {
    let whole = stream(&[REPLY]);
    assert!(whole.iter().any(|line| line.contains("Last words here.")));
    assert_eq!(
        whole
            .iter()
            .filter(|line| line.contains("First we read"))
            .count(),
        1
    );
    for seed in 0..40 {
        assert_eq!(stream(&split(REPLY, seed)), whole, "seed {seed}");
    }
    let by_char: Vec<String> = REPLY.chars().map(String::from).collect();
    let by_char: Vec<&str> = by_char.iter().map(String::as_str).collect();
    assert_eq!(stream(&by_char), whole);
}

#[test]
fn finished_blocks_are_committed_while_the_reply_streams() {
    let mut harness = Harness::session();
    harness.start_turn("go");
    harness.event(Event::TextDelta {
        text: "para one\n\npara two".into(),
    });
    assert!(harness.committed_text().contains("● para one"));
    assert!(!harness.committed_text().contains("para two"));
    assert!(harness.live_text().contains("para two"));
    // A blank line inside a code fence does not end a block.
    harness.event(Event::TextDelta {
        text: "\n\n```\ncode\n\nmore code".into(),
    });
    assert!(harness.committed_text().contains("para two"));
    assert!(!harness.committed_text().contains("code"));
    harness.event(Event::TextDelta {
        text: "\n```\n\nafter".into(),
    });
    assert!(harness.committed_text().contains("more code"));
    assert!(!harness.committed_text().contains("after"));
}

#[test]
fn reasoning_is_not_printed() {
    let mut harness = Harness::session();
    harness.start_turn("go");
    harness.event(Event::TextDelta { text: "x".into() });
    harness.event(Event::ReasoningDelta {
        text: "secret thoughts".into(),
    });
    assert!(harness.live_text().contains("Thinking…"));
    harness.finish_turn();
    assert!(!harness.committed_text().contains("secret"));
}

// --- Robustness ----------------------------------------------------------------------

#[test]
fn events_of_another_session_are_ignored() {
    let mut harness = Harness::session();
    let effects = harness.app.event(EventEnvelope {
        session_id: id(99),
        seq: 1,
        event: Event::TurnStarted { turn: 1 },
    });
    assert!(effects.is_empty());
    assert!(!harness.app.is_busy());
}

#[test]
fn a_session_that_closes_by_itself_leaves_no_session() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    harness.submit("queued");
    harness.app.session_closed();
    harness.render();
    assert!(
        harness
            .committed_text()
            .contains("The session closed unexpectedly")
    );
    assert_eq!(harness.editor(), "queued");
    assert!(!harness.app.is_busy());
}

#[test]
fn a_zero_size_frame_keeps_its_lines_for_later() {
    let mut harness = Harness::session();
    for c in "/help".chars() {
        harness.app.input(Input::Key(Key::char(c)));
    }
    harness.app.input(Input::Key(enter()));
    let frame = harness.app.render(0, 10);
    assert!(frame.commit.is_empty() && frame.live.is_empty());
    let frame = harness.app.render(40, 0);
    assert!(frame.commit.is_empty());
    let frame = harness.app.render(40, 10);
    assert!(frame.commit.iter().any(|line| line.text() == "Commands"));
}

/// Checks every frame size for one state of the app.
fn sweep(harness: &mut Harness) {
    for width in 1..=120 {
        for height in 1..=50 {
            let frame = harness.app.render(width, height);
            for line in frame.commit.iter().chain(&frame.live) {
                assert!(line.width() <= width, "{width}x{height}: {:?}", line.text());
            }
            assert!(frame.live.len() <= height.max(1), "{width}x{height}");
            if let Some((row, col)) = frame.cursor {
                assert!(row < frame.live.len(), "{width}x{height}: row {row}");
                assert!(col < width, "{width}x{height}: col {col}");
            }
        }
    }
}

#[test]
fn every_size_renders_without_panicking_or_overflowing() {
    // A busy turn: a reply arriving, a tool running, a queue, a long input.
    let mut harness = Harness::session();
    harness.start_turn("go");
    harness.events(vec![
        Event::TextDelta {
            text: "Here is a table:\n\n| a | b |\n|---|---|\n| 1 | ünïcödé 漢字 |\n\nAnd code:\n```\nx".into(),
        },
        call("t1", "shell", "shell: cargo test --workspace", json!({"command": "cargo test"})),
        Event::ToolCallStarted { id: "t1".into() },
    ]);
    harness.submit("queued message");
    harness.type_text(&"long input with 漢字 ".repeat(30));
    sweep(&mut harness);

    // The approval dialog, typing a reason.
    let mut harness = asked();
    harness.key(Key::char('5'));
    harness.type_text(&"because ".repeat(20));
    sweep(&mut harness);

    // A picker and the slash menu, without a session.
    let mut harness = Harness::new(Err(HostError::new("no credentials ".repeat(10))));
    harness.submit("/lang");
    sweep(&mut harness);
    harness.key(esc());
    harness.type_text("/");
    sweep(&mut harness);

    // Huge single-line tool output and input.
    let mut harness = Harness::session();
    harness.start_turn("go");
    harness.events(vec![
        call(
            "t1",
            "read",
            &"r".repeat(500),
            json!({"path": "x".repeat(500)}),
        ),
        finished("t1", ToolStatus::Ok, &"y".repeat(10_000)),
    ]);
    harness.type_text(&"z".repeat(2_000));
    harness.app.input(Input::Paste("p".repeat(5_000)));
    sweep(&mut harness);
}

// --- /mcp ----------------------------------------------------------------------------

fn mcp_status() -> McpStatus {
    McpStatus {
        config_path: "~/.config/yular/mcp.toml".into(),
        config_found: true,
        problems: vec!["MCP configuration: unknown key `colour` (ignored).".into()],
        servers: vec![
            McpServerStatus {
                name: "docs".into(),
                state: McpServerState::Connected {
                    server: "docs-server".into(),
                    version: "1.2.3".into(),
                },
                tools: vec!["docs__search".into(), "docs__fetch".into()],
            },
            McpServerStatus {
                name: "empty".into(),
                state: McpServerState::Connected {
                    server: "empty-server".into(),
                    version: "0.1".into(),
                },
                tools: Vec::new(),
            },
            McpServerStatus {
                name: "broken".into(),
                state: McpServerState::Failed {
                    reason: "`nope` could not be run: program not found.".into(),
                },
                tools: Vec::new(),
            },
            McpServerStatus {
                name: "off".into(),
                state: McpServerState::Disabled,
                tools: Vec::new(),
            },
        ],
    }
}

#[test]
fn mcp_asks_the_host_and_lists_each_server_with_its_tools_or_why_it_failed() {
    let mut harness = Harness::session();
    assert_eq!(harness.submit("/mcp"), [Effect::McpStatus]);
    assert!(harness.app.mcp_status_received(mcp_status()).is_empty());
    harness.render();
    let text = harness.committed_text();
    for expected in [
        "> /mcp",
        "MCP servers (from ~/.config/yular/mcp.toml):",
        "  docs: connected · docs-server 1.2.3",
        "    tools (2): docs__search, docs__fetch",
        "  empty: connected · empty-server 0.1",
        "    it offers no tools",
        "  broken: did not start: `nope` could not be run: program not found.",
        "  off: disabled (enabled = false)",
        "Warning: MCP configuration: unknown key `colour` (ignored).",
        "MCP tools ask before every call",
    ] {
        assert!(text.contains(expected), "{expected} in {text}");
    }
    assert!(!text.contains("To add one"), "{text}");
}

#[test]
fn mcp_works_during_a_turn_and_without_a_session() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    assert_eq!(harness.submit("/mcp"), [Effect::McpStatus]);

    let mut harness = Harness::new(Err(HostError::sign_in_needed("no credentials")));
    assert_eq!(harness.submit("/mcp"), [Effect::McpStatus]);
}

#[test]
fn mcp_without_a_configuration_says_where_it_goes_and_how_to_add_a_server() {
    let mut harness = Harness::session();
    harness.submit("/mcp");
    harness.app.mcp_status_received(McpStatus {
        config_path: "~/.config/yular/mcp.toml".into(),
        ..McpStatus::default()
    });
    harness.render();
    let text = harness.committed_text();
    assert!(
        text.contains(
            "No MCP servers are configured. yular reads them from ~/.config/yular/mcp.toml."
        ),
        "{text}"
    );
    assert!(
        text.contains("To add one, write a [servers.<name>] table"),
        "{text}"
    );
    assert!(!text.contains("MCP tools ask before every call"), "{text}");

    // A file that exists but configures nothing says so instead.
    harness.submit("/mcp");
    harness.app.mcp_status_received(McpStatus {
        config_path: "~/mcp.toml".into(),
        config_found: true,
        problems: vec!["~/mcp.toml could not be used: not valid TOML".into()],
        servers: Vec::new(),
    });
    harness.render();
    let text = harness.committed_text();
    assert!(
        text.contains("~/mcp.toml configures no MCP servers."),
        "{text}"
    );
    assert!(
        text.contains("Warning: ~/mcp.toml could not be used"),
        "{text}"
    );
}

#[test]
fn mcp_is_shown_in_turkish_too() {
    let mut harness = Harness::session();
    harness.submit("/language tr");
    harness.submit("/mcp");
    harness.app.mcp_status_received(mcp_status());
    harness.render();
    let text = harness.committed_text();
    for expected in [
        "MCP sunucuları (~/.config/yular/mcp.toml dosyasından):",
        "  docs: bağlı · docs-server 1.2.3",
        "    araçlar (2): docs__search, docs__fetch",
        "    hiç araç sunmuyor",
        "  broken: başlatılamadı: `nope` could not be run",
        "  off: devre dışı (enabled = false)",
        "Uyarı: MCP configuration",
        "MCP araçları her çağrıdan önce sorar",
    ] {
        assert!(text.contains(expected), "{expected} in {text}");
    }

    harness.submit("/mcp");
    harness.app.mcp_status_received(McpStatus {
        config_path: "~/mcp.toml".into(),
        ..McpStatus::default()
    });
    harness.render();
    let text = harness.committed_text();
    assert!(
        text.contains(
            "Yapılandırılmış MCP sunucusu yok. yular onları ~/mcp.toml dosyasından okur."
        ),
        "{text}"
    );
    assert!(text.contains("Eklemek için oraya"), "{text}");
}

#[test]
fn mcp_is_in_the_slash_menu_and_in_help() {
    let mut harness = Harness::session();
    harness.type_text("/mc");
    let live = harness.live_text();
    assert!(live.contains("❯ /mcp"), "{live}");
    assert!(
        live.contains("Show the MCP servers and their tools"),
        "{live}"
    );
    harness.key(Key::ctrl('c'));
    harness.submit("/help");
    let text = harness.committed_text();
    assert!(text.contains("/mcp"), "{text}");
    assert!(
        text.contains("Show the MCP servers and their tools"),
        "{text}"
    );
}

#[test]
fn an_mcp_tool_call_asks_with_the_server_the_tool_and_its_arguments() {
    let mut harness = Harness::session();
    harness.start_turn("search the docs");
    harness.event(Event::ApprovalRequested {
        request: ApprovalRequest {
            request_id: "q1".into(),
            tool_use_id: "t1".into(),
            tool_name: "docs__search".into(),
            summary: "docs: search {\"q\":\"retry\"}".into(),
            input: json!({ "q": "retry" }),
            access: AccessInfo::Unknown,
            options: Vec::new(),
        },
    });
    let live = harness.live_text();
    assert!(live.contains("Use the docs__search tool"), "{live}");
    assert!(live.contains("docs: search {\"q\":\"retry\"}"), "{live}");
    assert!(!live.contains("remember"), "{live}");
    assert_eq!(
        harness.key(Key::char('y')),
        resolve(ApprovalDecision::Allow)
    );
    assert!(
        harness
            .committed_text()
            .contains("docs: search {\"q\":\"retry\"} — Allowed")
    );
}

// --- Without a session, hints that fit the reason ------------------------------------

#[test]
fn without_a_session_for_a_reason_other_than_sign_in_nothing_points_only_to_login() {
    let mut harness = Harness::new(Err(HostError::new("no session matches zzzz")));
    let text = harness.committed_text();
    assert!(
        text.contains("no session — /resume, /new or /login"),
        "{text}"
    );
    assert!(!text.contains("no session — sign in with /login"), "{text}");

    assert!(harness.submit("hello").is_empty());
    assert_eq!(harness.editor(), "hello");
    let text = harness.committed_text();
    assert!(
        text.contains("No session is open. Open one with /resume or /new, or sign in with /login"),
        "{text}"
    );
    assert!(!text.contains("Sign in with /login first"), "{text}");

    // Once opening fails for want of credentials, the hint is about signing in.
    harness.key(Key::ctrl('c'));
    harness.submit("/new");
    harness
        .app
        .open_finished(Err(HostError::sign_in_needed("no credentials")));
    harness.render();
    harness.submit("hello");
    assert!(
        harness
            .committed_text()
            .contains("No session is open. Sign in with /login first")
    );
}

#[test]
fn without_a_session_the_hints_are_in_turkish_too() {
    let harness = Harness::with(StartupView {
        language: Language::Tr,
        ..startup(Err(HostError::new("eşleşen oturum yok")))
    });
    assert!(
        harness
            .committed_text()
            .contains("oturum yok — /resume, /new ya da /login")
    );
    let mut harness = Harness::with(StartupView {
        language: Language::Tr,
        ..startup(Err(HostError::sign_in_needed("anahtar yok")))
    });
    assert!(
        harness
            .committed_text()
            .contains("oturum yok — /login ile giriş yapın")
    );
    harness.submit("merhaba");
    assert!(
        harness
            .committed_text()
            .contains("Açık oturum yok. Önce /login ile giriş yapın")
    );

    let mut harness = Harness::with(StartupView {
        language: Language::Tr,
        ..startup(Err(HostError::new("eşleşen oturum yok")))
    });
    harness.submit("merhaba");
    assert!(
        harness
            .committed_text()
            .contains("Açık oturum yok. /resume ya da /new ile bir oturum açın")
    );
}

#[test]
fn a_session_that_closed_by_itself_does_not_send_the_user_to_sign_in() {
    let mut harness = Harness::session();
    harness.app.session_closed();
    harness.render();
    harness.submit("hello");
    let text = harness.committed_text();
    assert!(text.contains("Open one with /resume or /new"), "{text}");
}

// --- Compaction ----------------------------------------------------------------------

fn compaction_started(trigger: CompactionTrigger) -> Event {
    Event::CompactionStarted {
        trigger,
        messages: 124,
    }
}

fn compaction_finished(trigger: CompactionTrigger) -> Event {
    Event::CompactionFinished {
        trigger,
        messages_before: 124,
        messages_after: 9,
        usage: Usage {
            input_tokens: 1_000,
            output_tokens: 200,
            ..Usage::default()
        },
    }
}

/// A harness whose `/compact` has been sent and has started.
fn compacting() -> Harness {
    let mut harness = Harness::session();
    assert_eq!(harness.submit("/compact"), [Effect::Send(Command::Compact)]);
    assert!(harness.app.is_busy());
    harness.event(compaction_started(CompactionTrigger::Manual));
    harness
}

#[test]
fn compact_sends_the_command_and_shows_a_status_line_until_it_finishes() {
    let mut harness = compacting();
    let live = harness.live_text();
    assert!(live.contains("Compacting the conversation…"), "{live}");
    assert!(live.contains("esc to cancel"), "{live}");
    // Nothing explains a compaction the user asked for.
    assert!(!harness.committed_text().contains("getting long"));

    let effects = harness.event(compaction_finished(CompactionTrigger::Manual));
    assert!(effects.is_empty());
    assert!(!harness.app.is_busy());
    assert!(
        harness
            .committed_text()
            .contains("Compacted: 124 → 9 messages")
    );
    assert!(!harness.live_text().contains("Compacting"));
    // Its cost counts towards the session; the old context size is gone.
    harness.submit("/status");
    let text = harness.committed_text();
    assert!(
        text.contains("Tokens: 1.0k in · 200 out · last context 0"),
        "{text}"
    );
}

#[test]
fn input_during_a_compaction_is_queued_and_sent_after_it() {
    let mut harness = compacting();
    assert!(harness.submit("next question").is_empty());
    assert!(harness.live_text().contains("↳ next question  · queued"));
    let effects = harness.event(compaction_finished(CompactionTrigger::Manual));
    assert_eq!(
        effects,
        [Effect::Send(Command::SendInput {
            text: "next question".into()
        })]
    );
    assert!(harness.app.is_busy());
}

#[test]
fn esc_cancels_a_compaction_and_the_queue_comes_back() {
    let mut harness = compacting();
    harness.submit("queued");
    assert_eq!(harness.key(esc()), [Effect::Send(Command::Interrupt)]);
    assert!(harness.live_text().contains("Interrupting…"));
    harness.event(Event::CompactionInterrupted {
        trigger: CompactionTrigger::Manual,
    });
    assert!(!harness.app.is_busy());
    assert_eq!(harness.editor(), "queued");
    assert!(
        harness
            .committed_text()
            .contains("Compacting cancelled; the conversation is unchanged.")
    );
}

#[test]
fn a_failed_compaction_says_why_and_leaves_the_app_idle() {
    let mut harness = compacting();
    harness.event(Event::CompactionFailed {
        trigger: CompactionTrigger::Manual,
        error: ErrorInfo {
            kind: ErrorKind::Network,
            message: "network error: reset\nmore detail".into(),
            retry_after_ms: None,
        },
        usage: Usage::default(),
    });
    assert!(!harness.app.is_busy());
    let text = harness.committed_text();
    assert!(
        text.contains("Compacting failed, the conversation is unchanged: network error: reset"),
        "{text}"
    );
    assert!(!text.contains("more detail"));
}

#[test]
fn a_refused_compaction_leaves_the_app_idle() {
    let mut harness = Harness::session();
    harness.submit("/compact");
    harness.event(Event::CommandRejected {
        reason: "there is nothing to compact yet".into(),
    });
    assert!(!harness.app.is_busy());
    assert!(
        harness
            .committed_text()
            .contains("Not accepted: there is nothing to compact yet")
    );
}

#[test]
fn compact_is_refused_during_a_turn_and_session_commands_during_a_compaction() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    assert!(harness.submit("/compact").is_empty());
    assert!(
        harness
            .committed_text()
            .contains("A turn is running; press esc to interrupt it first.")
    );

    let mut harness = compacting();
    assert!(harness.submit("/new").is_empty());
    assert!(harness.submit("/compact").is_empty());
    assert!(
        harness
            .committed_text()
            .contains("The conversation is being compacted; press esc to cancel it first.")
    );

    let mut harness = Harness::new(Err(HostError::new("no session")));
    assert!(harness.submit("/compact").is_empty());
    assert!(!harness.app.is_busy());
}

#[test]
fn a_compaction_inside_a_turn_says_why_and_the_turn_goes_on() {
    let mut harness = Harness::session();
    harness.start_turn("go");
    harness.event(Event::TextDelta {
        text: "Reading.\n\n".into(),
    });
    harness.event(compaction_started(CompactionTrigger::Automatic));
    let live = harness.live_text();
    assert!(live.contains("Compacting the conversation…"), "{live}");
    assert!(live.contains("esc to interrupt"), "{live}");
    assert!(
        harness
            .committed_text()
            .contains("The conversation is getting long; compacting it to make room.")
    );
    harness.event(compaction_finished(CompactionTrigger::Automatic));
    assert!(harness.app.is_busy(), "the turn is still running");
    assert!(harness.live_text().contains("Thinking…"));
    assert!(
        harness
            .committed_text()
            .contains("Compacted: 124 → 9 messages")
    );
    harness.finish_turn();
    assert!(!harness.app.is_busy());

    harness.start_turn("again");
    harness.event(compaction_started(CompactionTrigger::Recovery));
    // Long notes wrap at the frame's width.
    assert!(
        harness
            .committed_text()
            .contains("The conversation no longer fits in the model's context window;")
    );
}

#[test]
fn a_conversation_too_long_for_the_model_points_to_compact_and_new() {
    let mut harness = Harness::session();
    harness.start_turn("x");
    harness.event(Event::TurnFailed {
        turn: 1,
        error: ErrorInfo {
            kind: ErrorKind::ContextOverflow,
            message: "prompt is too long".into(),
            retry_after_ms: None,
        },
        usage: Usage::default(),
        steps: 1,
    });
    let text = harness.committed_text();
    assert!(
        text.contains(
            "Error: prompt is too long\n  The conversation is too long for the model. Summarize it \
             with /compact,"
        ),
        "{text}"
    );
    assert!(text.contains("start over with /new."), "{text}");
}

#[test]
fn compaction_is_shown_in_turkish_too() {
    let mut harness = Harness::with(StartupView {
        language: Language::Tr,
        ..startup(Ok(view(1)))
    });
    harness.submit("/compact");
    harness.event(compaction_started(CompactionTrigger::Manual));
    let live = harness.live_text();
    assert!(live.contains("Konuşma sıkıştırılıyor…"), "{live}");
    assert!(live.contains("iptal için esc"), "{live}");
    harness.event(compaction_finished(CompactionTrigger::Manual));
    assert!(
        harness
            .committed_text()
            .contains("Sıkıştırıldı: 124 → 9 mesaj")
    );
    harness.start_turn("devam");
    harness.event(compaction_started(CompactionTrigger::Automatic));
    harness.event(Event::CompactionFailed {
        trigger: CompactionTrigger::Automatic,
        error: ErrorInfo {
            kind: ErrorKind::Network,
            message: "reset".into(),
            retry_after_ms: None,
        },
        usage: Usage::default(),
    });
    harness.event(Event::TurnFailed {
        turn: 2,
        error: ErrorInfo {
            kind: ErrorKind::ContextOverflow,
            message: "too long".into(),
            retry_after_ms: None,
        },
        usage: Usage::default(),
        steps: 1,
    });
    let text = harness.committed_text();
    assert!(
        text.contains("Konuşma uzuyor; yer açmak için sıkıştırılıyor."),
        "{text}"
    );
    assert!(
        text.contains("Sıkıştırma başarısız, konuşma değişmedi: reset"),
        "{text}"
    );
    assert!(
        text.contains("Konuşma model için fazla uzun. /compact ile özetleyin ya da /new"),
        "{text}"
    );
}

#[test]
fn compact_is_in_the_slash_menu_and_in_help() {
    let mut harness = Harness::session();
    harness.type_text("/comp");
    let live = harness.live_text();
    assert!(live.contains("❯ /compact"), "{live}");
    assert!(live.contains("Summarize the older part"), "{live}");
    harness.key(Key::ctrl('c'));
    harness.submit("/help");
    let text = harness.committed_text();
    assert!(text.contains("/compact"), "{text}");
    assert!(text.contains("Summarize the older part"), "{text}");
}

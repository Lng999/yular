//! Compacting a long history: by hand, automatically, and to recover from a
//! request that no longer fits in the context window.

mod common;

use common::*;
use serde_json::json;
use yular_core::{CompactionPolicy, OpenMode, SessionHandle};
use yular_protocol::*;
use yular_providers::{Completion, ProviderError, StreamEvent};

/// How every summary message starts.
const SUMMARY_HEADER: &str = "[Summary of the earlier conversation]";

/// The model's answer `value`, reporting `input` tokens of input (split over
/// the three input counts, which add up).
fn answer_with_input(value: &str, input: u64) -> Script {
    Script::Stream(vec![
        Ok(StreamEvent::TextDelta(value.into())),
        Ok(StreamEvent::Completed(Completion {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(value)],
            },
            stop_reason: StopReason::EndTurn,
            usage: input_usage(input),
        })),
    ])
}

/// A tool call of `read`, reporting `input` tokens of input.
fn read_with_input(id: &str, input: u64) -> Script {
    Script::Stream(vec![Ok(StreamEvent::Completed(Completion {
        message: Message {
            role: Role::Assistant,
            content: vec![call(id, "read", json!({"path": "file"}))],
        },
        stop_reason: StopReason::ToolUse,
        usage: input_usage(input),
    }))])
}

fn input_usage(input: u64) -> Usage {
    Usage {
        input_tokens: input / 2,
        output_tokens: 7,
        cache_read_input_tokens: input - input / 2,
        cache_creation_input_tokens: 0,
    }
}

/// The summary the fake model writes.
fn summary(text: &str) -> Script {
    common::text(text)
}

fn overflow() -> Script {
    Script::Fail(ProviderError::ContextOverflow(
        "prompt is too long: 215000 tokens > 200000 maximum".into(),
    ))
}

fn compaction_ended(event: &Event) -> bool {
    matches!(
        event,
        Event::CompactionFinished { .. }
            | Event::CompactionFailed { .. }
            | Event::CompactionInterrupted { .. }
    )
}

/// Compacts by hand and returns the events up to the ending.
async fn compact(
    handle: &SessionHandle,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<EventEnvelope>,
) -> Vec<EventEnvelope> {
    handle.send(Command::Compact).unwrap();
    until(rx, compaction_ended).await
}

fn requests(f: &Fixture) -> Vec<yular_providers::Request> {
    f.provider.requests.lock().unwrap().clone()
}

fn is_summary(message: &Message) -> bool {
    message.role == Role::User && message.text().starts_with(SUMMARY_HEADER)
}

/// A user input of about `bytes` bytes.
fn big(word: &str, bytes: usize) -> String {
    format!("{word} {}", "x".repeat(bytes))
}

#[tokio::test]
async fn manual_compaction_summarises_the_head_keeps_the_tail_and_shortens_later_requests() {
    let mut f = Fixture::new(vec![
        tools(&[("a", "read")]),
        common::text(&big("done one", 8_000)),
        tools(&[("b", "read")]),
        common::text("done two"),
        summary("SUMMARY: read a and b."),
        common::text("third answer"),
    ]);
    f.compaction.keep_recent_tokens = 500;
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, &big("second", 8_000));
    finish(&mut rx).await;
    let before = f.history(&h);
    assert_eq!(before.len(), 8);
    let usage_before = f.store.session_record(&id).unwrap().usage;

    let events = compact(&h, &mut rx).await;
    assert_eq!(
        names(&events),
        ["compaction_started", "compaction_finished"],
        "{events:?}"
    );
    assert_eq!(
        events[0].event,
        Event::CompactionStarted {
            trigger: CompactionTrigger::Manual,
            messages: 8
        }
    );
    // The big messages are summarised; the last call with its result and
    // the answer after it are kept: no tool call is split from its result.
    let after = f.history(&h);
    assert_eq!(
        events[1].event,
        Event::CompactionFinished {
            trigger: CompactionTrigger::Manual,
            messages_before: 8,
            messages_after: 4,
            usage: usage(),
        }
    );
    assert_eq!(validate_history(&after), Ok(()));
    assert!(is_summary(&after[0]), "{:?}", after[0]);
    assert!(after[0].text().contains("SUMMARY: read a and b."));
    assert_eq!(after[1..], before[5..]);

    // The summary call: a transcript of the head only, without tools.
    let summary_request = requests(&f).last().unwrap().clone();
    assert!(summary_request.tools.is_empty());
    assert_eq!(summary_request.messages.len(), 1);
    let prompt = summary_request.messages[0].text();
    assert!(prompt.contains("User:\nfirst"));
    assert!(prompt.contains("Assistant called the tool `read` (call a)"));
    assert!(prompt.contains("User:\nsecond"));
    assert!(!prompt.contains("done two"));
    assert!(prompt.contains("The user's goal"));

    // Nothing is lost: the old history is archived. The summary's cost is
    // in the session's total, and it is no turn.
    let archive = f.store.archived_histories(&id).unwrap();
    assert_eq!(archive.len(), 1);
    assert_eq!(archive[0].messages, before);
    let record = f.store.session_record(&id).unwrap();
    assert_eq!(record.turn_count, 2);
    let mut expected = usage_before;
    expected.add(&usage());
    assert_eq!(record.usage, expected);

    // The next turn works and sends the shorter history.
    send(&h, "third");
    let turn = finish(&mut rx).await;
    assert!(matches!(
        turn.last().unwrap().event,
        Event::TurnFinished { turn: 3, .. }
    ));
    let last = requests(&f).last().unwrap().clone();
    assert_eq!(last.messages.len(), 5);
    assert!(is_summary(&last.messages[0]));
    assert_eq!(last.messages[1..4], before[5..]);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_resumed_session_opens_with_the_compacted_history() {
    let f = Fixture::new(vec![
        common::text("one"),
        common::text("two"),
        summary("SUMMARY"),
        common::text("three"),
    ]);
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    finish(&mut rx).await;
    compact(&h, &mut rx).await;
    let compacted = f.history(&h);
    assert!(is_summary(&compacted[0]));
    close(&h, &mut rx).await;

    let h = f.open(OpenMode::Resume(id)).await;
    assert_eq!(h.info().message_count, compacted.len() as u64);
    let mut rx = h.subscribe();
    send(&h, "third");
    finish(&mut rx).await;
    let last = requests(&f).last().unwrap().clone();
    assert_eq!(last.messages[..compacted.len()], compacted[..]);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn compacting_during_a_turn_is_refused() {
    let f = Fixture::new(vec![Script::StallStart]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    until(&mut rx, |event| matches!(event, Event::TurnStarted { .. })).await;
    h.send(Command::Compact).unwrap();
    let Event::CommandRejected { reason } = next(&mut rx).await.event else {
        panic!("expected a rejection");
    };
    assert!(reason.contains("turn is running"), "{reason}");
    h.send(Command::Interrupt).unwrap();
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnInterrupted { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_short_conversation_has_nothing_to_compact() {
    let f = Fixture::new(vec![]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    h.send(Command::Compact).unwrap();
    let Event::CommandRejected { reason } = next(&mut rx).await.event else {
        panic!("expected a rejection");
    };
    assert!(reason.contains("nothing to compact"), "{reason}");
    assert!(requests(&f).is_empty());
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn input_during_a_compaction_is_refused_and_interrupting_it_changes_nothing() {
    let f = Fixture::new(vec![
        common::text("one"),
        Script::StallStart,
        common::text("two"),
    ]);
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    let before = f.history(&h);

    h.send(Command::Compact).unwrap();
    until(&mut rx, |event| {
        matches!(event, Event::CompactionStarted { .. })
    })
    .await;
    // Wait until the summary call is under way.
    while requests(&f).len() < 2 {
        tokio::task::yield_now().await;
    }
    send(&h, "too early");
    let Event::CommandRejected { reason } = next(&mut rx).await.event else {
        panic!("expected a rejection");
    };
    assert!(reason.contains("being compacted"), "{reason}");
    h.send(Command::Compact).unwrap();
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    h.send(Command::Interrupt).unwrap();
    assert_eq!(
        next(&mut rx).await.event,
        Event::CompactionInterrupted {
            trigger: CompactionTrigger::Manual
        }
    );
    assert_eq!(f.history(&h), before);
    assert!(f.store.archived_histories(&id).unwrap().is_empty());

    send(&h, "second");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    assert_eq!(requests(&f).last().unwrap().messages.len(), 3);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_failed_summary_call_leaves_the_history_alone() {
    let f = Fixture::new(vec![
        common::text("one"),
        Script::Fail(ProviderError::Auth("bad key".into())),
        common::text("two"),
    ]);
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    let before = f.history(&h);
    let record_before = f.store.session_record(&id).unwrap();

    let events = compact(&h, &mut rx).await;
    let Event::CompactionFailed {
        trigger,
        error,
        usage,
    } = &events.last().unwrap().event
    else {
        panic!("{events:?}");
    };
    assert_eq!(*trigger, CompactionTrigger::Manual);
    assert_eq!(error.kind, ErrorKind::Auth);
    assert_eq!(*usage, Usage::default());
    assert_eq!(f.history(&h), before);
    assert_eq!(f.store.session_record(&id).unwrap(), record_before);

    send(&h, "second");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn passing_the_threshold_compacts_before_the_next_turn_calls_the_model() {
    let mut f = Fixture::new(vec![
        answer_with_input("one", 1_000),
        summary("SUMMARY"),
        common::text("two"),
    ]);
    f.compaction.threshold_tokens = 999;
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;

    send(&h, "second");
    let events = finish(&mut rx).await;
    assert_eq!(
        names(&events),
        [
            "turn_started",
            "compaction_started",
            "compaction_finished",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    assert!(matches!(
        events[1].event,
        Event::CompactionStarted {
            trigger: CompactionTrigger::Automatic,
            messages: 3
        }
    ));
    let Event::TurnFinished { usage, steps, .. } = &events.last().unwrap().event else {
        panic!();
    };
    // The summary's cost is no step and not part of the turn's usage.
    assert_eq!((*steps, *usage), (1, common::usage()));
    let last = requests(&f).last().unwrap().clone();
    assert!(is_summary(&last.messages[0]));
    assert_eq!(
        last.messages[1..],
        [
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text("one")]
            },
            Message::user_text("second")
        ]
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn passing_the_threshold_mid_turn_compacts_at_the_step_boundary() {
    let mut f = Fixture::new(vec![
        read_with_input("a", 5_000),
        summary("SUMMARY"),
        common::text("done"),
    ]);
    f.compaction.threshold_tokens = 4_000;
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    let mut setup_allows = true;
    // Reading is asked about; allow it.
    send(&h, "go");
    let mut events = Vec::new();
    loop {
        let event = next(&mut rx).await;
        if let Event::ApprovalRequested { request } = &event.event {
            if setup_allows {
                resolve(&h, &request.request_id, ApprovalDecision::Allow);
                setup_allows = false;
            }
        }
        let done = terminal(&event.event);
        events.push(event);
        if done {
            break;
        }
    }
    let names = names(&events);
    let finished_call = names
        .iter()
        .position(|name| name == "tool_call_finished")
        .unwrap();
    assert_eq!(
        names[finished_call + 1..],
        [
            "compaction_started",
            "compaction_finished",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    let Event::TurnFinished { steps, .. } = events.last().unwrap().event else {
        panic!();
    };
    assert_eq!(steps, 2);
    // The call and its result are kept together after the summary.
    let history = f.history(&h);
    assert_eq!(validate_history(&history), Ok(()));
    assert!(is_summary(&history[0]));
    assert_eq!(history[1].tool_uses().count(), 1);
    assert_eq!(results(&history).len(), 1);
    assert_eq!(history.len(), 4);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn an_automatic_compaction_that_did_not_help_is_not_repeated_in_the_turn() {
    let mut f = Fixture::new(vec![
        read_with_input("a", 5_000),
        summary("SUMMARY"),
        // Still over the threshold after compacting: the rest of the turn
        // goes on without compacting again.
        read_with_input("b", 5_000),
        answer_with_input("done", 5_000),
    ]);
    f.compaction.threshold_tokens = 4_000;
    let mut setup = f.setup(OpenMode::New);
    setup.allow_all = true;
    let h = yular_core::start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 3, .. }
    ));
    let compactions = names(&events)
        .into_iter()
        .filter(|name| name == "compaction_started")
        .count();
    assert_eq!(compactions, 1);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn an_overflow_is_recovered_by_compacting_once_and_making_the_same_call_again() {
    let f = Fixture::new(vec![
        common::text("one"),
        overflow(),
        summary("SUMMARY"),
        common::text("recovered"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    let events = finish(&mut rx).await;
    assert_eq!(
        names(&events),
        [
            "turn_started",
            "compaction_started",
            "compaction_finished",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    assert!(matches!(
        events[1].event,
        Event::CompactionStarted {
            trigger: CompactionTrigger::Recovery,
            ..
        }
    ));
    let Event::TurnFinished { steps, .. } = events.last().unwrap().event else {
        panic!();
    };
    assert_eq!(steps, 1, "the call made again is the same step");
    let requests = requests(&f);
    // The refused call, the summary, the same call again: shorter.
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1].messages.len(), 3);
    assert!(requests[2].tools.is_empty());
    assert!(is_summary(&requests[3].messages[0]));
    assert_eq!(requests[3].messages.len(), 3);
    assert_eq!(
        requests[3].messages.last().unwrap(),
        &Message::user_text("second")
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_second_overflow_ends_the_turn_clearly_and_the_session_is_not_stuck() {
    let f = Fixture::new(vec![
        common::text("one"),
        overflow(),
        summary("SUMMARY"),
        overflow(),
        // `/compact` by hand still works afterwards, and so does input.
        summary("SHORTER SUMMARY"),
        common::text("finally"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    let events = finish(&mut rx).await;
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!("{events:?}");
    };
    assert_eq!(error.kind, ErrorKind::ContextOverflow);
    assert!(error.message.contains("compacted"), "{}", error.message);
    assert!(
        error.message.contains("prompt is too long"),
        "{}",
        error.message
    );
    assert_eq!(
        names(&events)
            .iter()
            .filter(|name| name.starts_with("compaction_"))
            .count(),
        2,
        "compacted once only"
    );

    let events = compact(&h, &mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::CompactionFinished { .. }
    ));
    send(&h, "again");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_failed_recovery_ends_the_turn_with_the_overflow_and_compact_then_unsticks_it() {
    let f = Fixture::new(vec![
        common::text("one"),
        overflow(),
        Script::Fail(ProviderError::Network("reset".into())),
        // The stuck session: every turn's call overflows until compacted.
        summary("SUMMARY"),
        common::text("unstuck"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    let events = finish(&mut rx).await;
    let names = names(&events);
    assert_eq!(
        names,
        [
            "turn_started",
            "compaction_started",
            "compaction_failed",
            "turn_failed"
        ]
    );
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!();
    };
    assert_eq!(error.kind, ErrorKind::ContextOverflow);
    // The input that did not fit is saved, waiting at the end.
    let stuck = f.history(&h);
    assert_eq!(stuck.last().unwrap(), &Message::user_text("second"));

    let events = compact(&h, &mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::CompactionFinished { .. }
    ));
    send(&h, "go on");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    let last = requests(&f).last().unwrap().clone();
    assert!(last.messages.len() < stuck.len() + 1);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn without_automatic_compaction_an_overflow_simply_fails() {
    let mut f = Fixture::new(vec![common::text("one"), overflow()]);
    f.compaction = CompactionPolicy::manual_only();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    let events = finish(&mut rx).await;
    assert_eq!(names(&events), ["turn_started", "turn_failed"]);
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!();
    };
    assert_eq!(error.kind, ErrorKind::ContextOverflow);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_very_long_history_is_shortened_for_the_summary_request() {
    // About 6 × 5,000 = 30,000 tokens of history for a request of 20,000.
    let mut f = Fixture::new(vec![]);
    f.compaction.summary_input_tokens = 20_000;
    f.compaction.keep_recent_tokens = 100;
    for index in 0..6 {
        f.provider.push(common::text(&format!("answer {index}")));
    }
    // The first summary request is still too long for the provider: it is
    // made again at half the size.
    f.provider.push(overflow());
    f.provider.push(summary("SUMMARY"));
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    for index in 0..6 {
        send(&h, &big(&format!("input {index}"), 20_000));
        finish(&mut rx).await;
    }
    let events = compact(&h, &mut rx).await;
    assert!(
        matches!(
            events.last().unwrap().event,
            Event::CompactionFinished { .. }
        ),
        "{events:?}"
    );
    let requests = requests(&f);
    let first = requests[requests.len() - 2].messages[0].text();
    let second = requests[requests.len() - 1].messages[0].text();
    // About 20,000 tokens of four bytes, then about half of that.
    assert!(first.len() < 20_000 * 4 + 500, "{}", first.len());
    assert!(
        second.len() < first.len() * 3 / 4,
        "{} {}",
        second.len(),
        first.len()
    );
    for prompt in [&first, &second] {
        assert!(
            prompt.contains("earlier messages were left out"),
            "{prompt}"
        );
        // The newest part of the head is what is kept.
        assert!(prompt.contains("input 5"));
        assert!(!prompt.contains("input 0"));
    }
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn opaque_reasoning_in_the_kept_tail_is_unchanged() {
    let reasoning = ContentBlock::Reasoning(Reasoning {
        provider: "fake".into(),
        text: "hmm".into(),
        opaque: json!({"signature": "c2ln", "encrypted_content": "abc=="}),
    });
    let f = Fixture::new(vec![
        common::text("one"),
        response(
            vec![reasoning.clone(), ContentBlock::text("two")],
            StopReason::EndTurn,
        ),
        summary("SUMMARY"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "first");
    finish(&mut rx).await;
    send(&h, "second");
    finish(&mut rx).await;
    let before = f.history(&h);
    compact(&h, &mut rx).await;
    let after = f.history(&h);
    // The kept part starts with the reasoning answer, byte for byte.
    let kept = after
        .iter()
        .find(|message| message.content.contains(&reasoning))
        .expect("the reasoning block is kept");
    assert_eq!(kept, &before[3]);
    // And the summary request leaves reasoning out of the transcript.
    let prompt = requests(&f).last().unwrap().messages[0].text();
    assert!(!prompt.contains("c2ln"));
    close(&h, &mut rx).await;
}

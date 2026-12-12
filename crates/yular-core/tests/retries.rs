//! Retrying model calls that failed for a temporary reason, with waits
//! shortened to milliseconds so the tests stay fast.

mod common;

use std::time::Duration;

use common::*;
use yular_core::{OpenMode, RetryPolicy, SessionHandle, start_session};
use yular_protocol::*;
use yular_providers::{ProviderError, StreamEvent};

/// The default policy with waits of 1, 2, 4 and 8 milliseconds.
fn fast() -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(8),
        ..RetryPolicy::default()
    }
}

async fn open_with(f: &Fixture, retry: RetryPolicy, max_steps: u32) -> SessionHandle {
    let mut setup = f.setup(OpenMode::New);
    setup.retry = retry;
    setup.max_steps = max_steps;
    let handle = start_session(setup).await.unwrap();
    f.provider
        .watch_store(f.store.clone(), handle.info().id.clone());
    handle
}

fn retries(events: &[EventEnvelope]) -> Vec<(u32, u32, u64, ErrorInfo)> {
    events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            Event::Retrying {
                attempt,
                max_attempts,
                delay_ms,
                error,
            } => Some((*attempt, *max_attempts, *delay_ms, error.clone())),
            _ => None,
        })
        .collect()
}

fn overloaded() -> Script {
    Script::Fail(ProviderError::Overloaded("busy".into()))
}

#[tokio::test]
async fn a_temporary_failure_is_retried_and_the_turn_saves_one_input_and_one_answer() {
    let f = Fixture::new(vec![overloaded(), text("answer")]);
    let h = open_with(&f, fast(), 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    assert_eq!(
        names(&events),
        [
            "turn_started",
            "retrying",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    let retried = retries(&events);
    assert_eq!(retried.len(), 1);
    let (attempt, max_attempts, delay_ms, error) = &retried[0];
    assert_eq!((*attempt, *max_attempts, *delay_ms), (1, 5, 1));
    assert_eq!(error.kind, ErrorKind::Overloaded);
    assert!(error.message.contains("busy"), "{}", error.message);
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 1, .. }
    ));
    assert_eq!(
        f.history(&h),
        [
            Message::user_text("hello"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text("answer")],
            },
        ]
    );
    // Both attempts sent the same saved history.
    let requests = f.provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn when_every_attempt_fails_the_turn_fails_after_four_retries_with_the_last_error() {
    let mut scripts: Vec<_> = (0..4)
        .map(|_| Script::Fail(ProviderError::Network("reset".into())))
        .collect();
    scripts.push(Script::Fail(ProviderError::Api {
        status: 503,
        message: "unavailable".into(),
    }));
    scripts.push(text("later"));
    let f = Fixture::new(scripts);
    let h = open_with(&f, fast(), 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    let retried = retries(&events);
    assert_eq!(
        retried
            .iter()
            .map(|(attempt, max, delay, _)| (*attempt, *max, *delay))
            .collect::<Vec<_>>(),
        [(1, 5, 1), (2, 5, 2), (3, 5, 4), (4, 5, 8)]
    );
    let Event::TurnFailed { error, steps, .. } = &events.last().unwrap().event else {
        panic!("{events:?}")
    };
    assert_eq!(*steps, 1);
    assert_eq!(error.kind, ErrorKind::Provider);
    assert_eq!(
        error.message,
        "provider returned HTTP 503: unavailable (gave up after 5 attempts)"
    );
    assert_eq!(f.provider.requests.lock().unwrap().len(), 5);
    assert_eq!(f.history(&h), [Message::user_text("hello")]);

    // The session is still usable.
    send(&h, "again");
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_delay_the_provider_asks_for_replaces_the_backoff() {
    let f = Fixture::new(vec![
        Script::Fail(ProviderError::RateLimited {
            retry_after: Some(Duration::from_millis(30)),
            message: "slow down".into(),
        }),
        text("answer"),
    ]);
    // Backoff alone would wait ten seconds and time the test out.
    let policy = RetryPolicy {
        base_delay: Duration::from_secs(10),
        ..RetryPolicy::default()
    };
    let h = open_with(&f, policy, 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    let retried = retries(&events);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].2, 30);
    assert_eq!(retried[0].3.kind, ErrorKind::RateLimited);
    assert_eq!(retried[0].3.retry_after_ms, Some(30));
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_requested_delay_over_a_minute_is_not_waited_for() {
    let f = Fixture::new(vec![Script::Fail(ProviderError::RateLimited {
        retry_after: Some(Duration::from_secs(61)),
        message: "come back later".into(),
    })]);
    let h = open_with(&f, RetryPolicy::default(), 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    assert!(retries(&events).is_empty(), "{events:?}");
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!("{events:?}")
    };
    assert_eq!(error.kind, ErrorKind::RateLimited);
    assert_eq!(error.retry_after_ms, Some(61_000));
    assert!(!error.message.contains("gave up"), "{}", error.message);
    assert_eq!(f.provider.requests.lock().unwrap().len(), 1);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn permanent_failures_are_never_retried() {
    for error in [
        ProviderError::Auth("bad key".into()),
        ProviderError::InvalidRequest("prompt is too long".into()),
        ProviderError::Protocol("garbled".into()),
        ProviderError::Api {
            status: 418,
            message: "teapot".into(),
        },
    ] {
        let f = Fixture::new(vec![Script::Fail(error.clone())]);
        let h = open_with(&f, fast(), 5).await;
        let mut rx = h.subscribe();
        send(&h, "hello");
        let events = finish(&mut rx).await;
        assert_eq!(names(&events), ["turn_started", "turn_failed"], "{error}");
        assert_eq!(f.provider.requests.lock().unwrap().len(), 1);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn a_stream_that_breaks_after_showing_content_is_not_retried() {
    for shown in [
        StreamEvent::TextDelta("partial".into()),
        StreamEvent::ReasoningDelta("thinking".into()),
    ] {
        let f = Fixture::new(vec![
            Script::Stream(vec![
                Ok(shown.clone()),
                Err(ProviderError::Network("reset".into())),
            ]),
            text("unused"),
        ]);
        let h = open_with(&f, fast(), 5).await;
        let mut rx = h.subscribe();
        send(&h, "hello");
        let events = finish(&mut rx).await;
        assert!(retries(&events).is_empty(), "{events:?}");
        let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
            panic!("{events:?}")
        };
        assert_eq!(error.kind, ErrorKind::Network);
        assert_eq!(f.provider.requests.lock().unwrap().len(), 1);
        assert_eq!(f.history(&h), [Message::user_text("hello")]);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn a_stream_that_breaks_before_any_content_is_retried() {
    let f = Fixture::new(vec![
        Script::Stream(vec![Err(ProviderError::Network("reset".into()))]),
        text("answer"),
    ]);
    let h = open_with(&f, fast(), 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    assert_eq!(retries(&events).len(), 1);
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn an_interrupt_during_the_wait_ends_the_turn_and_the_next_turn_runs() {
    let f = Fixture::new(vec![overloaded(), text("after")]);
    let policy = RetryPolicy {
        base_delay: Duration::from_secs(60),
        max_delay: Duration::from_secs(60),
        ..RetryPolicy::default()
    };
    let h = open_with(&f, policy, 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    until(&mut rx, |event| matches!(event, Event::Retrying { .. })).await;
    h.send(Command::Interrupt).unwrap();
    let events = finish(&mut rx).await;
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnInterrupted { steps: 1, .. }
    ));
    assert_eq!(f.provider.requests.lock().unwrap().len(), 1);

    send(&h, "again");
    let events = finish(&mut rx).await;
    assert!(retries(&events).is_empty());
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    assert_eq!(f.history(&h).len(), 2);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn retries_do_not_use_up_the_step_limit() {
    let f = Fixture::new(vec![
        overloaded(),
        Script::Fail(ProviderError::Network("reset".into())),
        text("answer"),
    ]);
    let h = open_with(&f, fast(), 1).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    assert_eq!(retries(&events).len(), 2);
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 1, .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_policy_of_one_attempt_turns_retrying_off() {
    let f = Fixture::new(vec![overloaded()]);
    let h = open_with(&f, RetryPolicy::disabled(), 5).await;
    let mut rx = h.subscribe();
    send(&h, "hello");
    let events = finish(&mut rx).await;
    assert_eq!(names(&events), ["turn_started", "turn_failed"]);
    let Event::TurnFailed { error, .. } = &events.last().unwrap().event else {
        panic!("{events:?}")
    };
    assert_eq!(error.message, "provider overloaded: busy");
    close(&h, &mut rx).await;
}

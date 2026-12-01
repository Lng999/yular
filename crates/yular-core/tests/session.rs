//! Session behavior tested through commands, events and durable checkpoints.

mod common;

use common::*;
use serde_json::json;
use std::sync::Arc;
use yular_core::{OpenMode, start_session};
use yular_protocol::*;
use yular_providers::{ProviderError, StreamEvent};
use yular_store::{SessionUpdate, SqliteStore};
use yular_tools::Tool;

#[tokio::test]
async fn ordered_events_have_one_sequence_shared_by_every_subscriber() {
    let f = Fixture::new(vec![
        tools(&[("one", "read"), ("two", "missing")]),
        text("done"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut a = h.subscribe();
    let mut b = h.subscribe();
    send(&h, "task\nsecond line");
    let events = finish(&mut a).await;
    assert_eq!(
        names(&events),
        [
            "turn_started",
            "reasoning_delta",
            "step_finished",
            "tool_call_requested",
            "tool_call_started",
            "tool_call_finished",
            "tool_call_requested",
            "tool_call_finished",
            "text_delta",
            "step_finished",
            "turn_finished",
        ]
    );
    assert_seq(&events, 1, &h.info().id);
    for expected in &events {
        assert_eq!(next(&mut b).await, *expected);
    }
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished {
            turn: 1,
            steps: 2,
            ..
        }
    ));
    let mut expected_usage = usage();
    expected_usage.add(&usage());
    let record = f.store.session_record(&h.info().id).unwrap();
    assert_eq!(record.usage, expected_usage);
    assert_eq!(record.turn_count, 1);
    assert_eq!(record.title.as_deref(), Some("task"));
    let results = results(&f.history(&h));
    assert_eq!(results[0].status, ToolStatus::Ok);
    assert_eq!(results[1].status, ToolStatus::Error);
    assert!(results[1].content.contains("read, write, shell"));
    // Subscribing after the turn never replays it.
    let mut late = h.subscribe();
    assert!(late.try_recv().is_err());
    close(&h, &mut a).await;
    assert!(b.recv().await.is_none());
    assert!(late.recv().await.is_none());
}

#[tokio::test]
async fn approvals_allow_deny_and_remember_only_an_offered_choice() {
    let f = Fixture::new(vec![
        tools(&[
            ("a", "write"),
            ("b", "write"),
            ("c", "write"),
            ("d", "write"),
        ]),
        text("done"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    let mut events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    assert!(matches!(request.access, AccessInfo::Write { .. }));
    let first = request.request_id.clone();
    resolve(&h, "wrong", ApprovalDecision::Allow);
    let rejected = next(&mut rx).await;
    assert!(matches!(rejected.event, Event::CommandRejected { .. }));
    events.push(rejected);
    resolve(
        &h,
        &first,
        ApprovalDecision::AllowAndRemember {
            option_id: "not-offered".into(),
        },
    );
    let rejected = next(&mut rx).await;
    assert!(matches!(rejected.event, Event::CommandRejected { .. }));
    events.push(rejected);
    resolve(
        &h,
        &first,
        ApprovalDecision::Deny {
            reason: Some("another file".into()),
        },
    );
    events.extend(until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await);
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    resolve(&h, &request.request_id, ApprovalDecision::Allow);
    events.extend(until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await);
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    let option = request
        .options
        .iter()
        .find(|option| option.id == "file-session")
        .unwrap();
    assert_eq!(option.scope, GrantScope::Session);
    resolve(
        &h,
        &request.request_id,
        ApprovalDecision::AllowAndRemember {
            option_id: option.id.clone(),
        },
    );
    events.extend(finish(&mut rx).await);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, Event::ApprovalRequested { .. }))
            .count(),
        3
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, Event::ApprovalResolved { .. }))
            .count(),
        3
    );
    assert_seq(&events, 1, &h.info().id);
    assert_eq!(
        names(&events),
        [
            "turn_started",
            "reasoning_delta",
            "step_finished",
            "tool_call_requested",
            "approval_requested",
            "command_rejected",
            "command_rejected",
            "approval_resolved",
            "tool_call_finished",
            "tool_call_requested",
            "approval_requested",
            "approval_resolved",
            "tool_call_started",
            "tool_call_finished",
            "tool_call_requested",
            "approval_requested",
            "approval_resolved",
            "tool_call_started",
            "tool_call_finished",
            "tool_call_requested",
            "tool_call_started",
            "tool_call_finished",
            "text_delta",
            "step_finished",
            "turn_finished",
        ]
    );
    assert_eq!(f.write.calls.lock().unwrap().len(), 3);
    let results = results(&f.history(&h));
    assert_eq!(results[0].status, ToolStatus::Denied);
    assert!(results[0].content.contains("another file"));
    assert!(
        results[1..]
            .iter()
            .all(|result| result.status == ToolStatus::Ok)
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn project_grants_live_outside_the_repository_and_apply_to_new_sessions() {
    let f = Fixture::new(vec![
        tools(&[("a", "shell")]),
        text("done"),
        tools(&[("b", "shell")]),
        text("again"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    let option = request
        .options
        .iter()
        .find(|option| option.id == "command-project")
        .unwrap();
    assert_eq!(option.scope, GrantScope::Project);
    resolve(
        &h,
        &request.request_id,
        ApprovalDecision::AllowAndRemember {
            option_id: option.id.clone(),
        },
    );
    finish(&mut rx).await;
    close(&h, &mut rx).await;
    let grants: Vec<_> = std::fs::read_dir(f.dirs.data_dir.join("grants"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(grants.len(), 1);
    assert!(!grants[0].starts_with(&f.cwd));
    assert!(
        std::fs::read_to_string(&grants[0])
            .unwrap()
            .contains("git status")
    );
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "again");
    assert!(
        !finish(&mut rx)
            .await
            .iter()
            .any(|e| matches!(e.event, Event::ApprovalRequested { .. }))
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn project_denies_and_protected_paths_beat_allow_all_and_project_allows_warn() {
    let f = Fixture::new(vec![]);
    *f.provider.scripts.lock().unwrap() = [
        response(
            vec![
                call("a", "shell", json!({"command":"git push"})),
                call(
                    "b",
                    "read",
                    json!({"path":f.dirs.config_dir.join("credentials.json")}),
                ),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
    ]
    .into();
    std::fs::create_dir_all(f.cwd.join(".yular")).unwrap();
    std::fs::write(f.cwd.join(".yular/permissions.toml"),
        "[[rule]]\neffect = \"deny\"\ntool = \"shell\"\ncommand = \"git push\"\n\n[[rule]]\neffect = \"allow\"\ntool = \"write\"\n").unwrap();
    let mut setup = f.setup(OpenMode::New);
    setup.allow_all = true;
    let h = start_session(setup).await.unwrap();
    assert!(
        h.info()
            .warnings
            .iter()
            .any(|warning| warning.contains("ignored") && warning.contains("permissions.toml"))
    );
    let mut rx = h.subscribe();
    send(&h, "go");
    finish(&mut rx).await;
    let results = results(&f.history(&h));
    assert!(
        results
            .iter()
            .all(|result| result.status == ToolStatus::Denied)
    );
    assert!(f.read.calls.lock().unwrap().is_empty());
    assert!(f.shell.calls.lock().unwrap().is_empty());
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_broken_permission_file_prevents_opening_and_names_the_file() {
    let f = Fixture::new(vec![]);
    let file = f.dirs.config_dir.join("permissions.toml");
    std::fs::write(&file, "[[rule]]\neffect = \"dnye\"").unwrap();
    let error = match start_session(f.setup(OpenMode::New)).await {
        Ok(_) => panic!("opened invalid rules"),
        Err(error) => error,
    };
    // The session resolves its directories, so the message names the
    // resolved path: on Windows that expands short names such as RUNNER~1.
    let resolved = yular_core::normalise_canonical_path(&file.canonicalize().unwrap());
    assert!(
        error.to_string().contains(&resolved.display().to_string()),
        "{error}"
    );
    assert!(
        f.store
            .list_sessions(&Default::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_data_directory_in_a_repository_is_refused_only_inside_the_project() {
    // A home directory kept in git puts every data directory inside a
    // repository; that must not stop yular from opening other projects.
    let f = Fixture::new(vec![]);
    std::fs::create_dir(f.temp.path().join(".git")).unwrap();
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    close(&h, &mut rx).await;

    // Inside the project being opened, the repository itself could supply
    // the grants file, so that is still refused before anything is stored.
    let mut setup = f.setup(OpenMode::New);
    setup.dirs.data_dir = f.cwd.join("yular-data");
    let error = match start_session(setup).await {
        Ok(_) => panic!("opened with grants inside the project"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("grants"), "{error}");
}

#[tokio::test]
async fn truncated_tool_responses_never_run_and_empty_text_is_not_stored() {
    for reason in [
        StopReason::MaxTokens,
        StopReason::Refusal,
        StopReason::EndTurn,
        StopReason::Other("other".into()),
    ] {
        let f = Fixture::new(vec![
            response(
                vec![
                    ContentBlock::text(" \n"),
                    call("a", "write", json!({})),
                    call("b", "read", json!({})),
                ],
                reason.clone(),
            ),
            response(vec![ContentBlock::text(" \t")], StopReason::EndTurn),
        ]);
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        send(&h, "go");
        let events = finish(&mut rx).await;
        assert_eq!(
            names(&events),
            [
                "turn_started",
                "reasoning_delta",
                "step_finished",
                "tool_call_requested",
                "tool_call_finished",
                "tool_call_requested",
                "tool_call_finished",
                "turn_finished"
            ]
        );
        assert!(
            results(&f.history(&h))
                .iter()
                .all(|result| result.status == ToolStatus::NotRun)
        );
        assert!(f.write.calls.lock().unwrap().is_empty());
        send(&h, "continue");
        finish(&mut rx).await;
        let history = f.history(&h);
        assert_eq!(history.len(), 3);
        assert_eq!(
            history[2].content.last(),
            Some(&ContentBlock::text("continue"))
        );
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn tool_failure_unknown_access_and_absent_tools_are_reported() {
    let f = Fixture::new(vec![
        response(
            vec![call("a", "read", json!({"fail":true}))],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    finish(&mut rx).await;
    assert_eq!(results(&f.history(&h))[0].status, ToolStatus::Error);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn duplicate_ids_within_a_response_or_earlier_history_discard_the_whole_response() {
    for within in [true, false] {
        let scripts = if within {
            vec![tools(&[("same", "read"), ("same", "read")])]
        } else {
            vec![tools(&[("same", "read")]), tools(&[("same", "read")])]
        };
        let f = Fixture::new(scripts);
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        send(&h, "go");
        let events = finish(&mut rx).await;
        assert!(matches!(
            &events.last().unwrap().event,
            Event::TurnFailed {
                error: ErrorInfo {
                    kind: ErrorKind::Provider,
                    ..
                },
                ..
            }
        ));
        assert_eq!(f.history(&h).len(), if within { 1 } else { 3 });
        assert_eq!(
            f.read.calls.lock().unwrap().len(),
            if within { 0 } else { 1 }
        );
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn provider_failures_preserve_pending_input_and_forward_error_categories_and_delay() {
    let failures = [
        (
            Script::Fail(ProviderError::Auth("bad key".into())),
            ErrorKind::Auth,
        ),
        (
            Script::Fail(ProviderError::RateLimited {
                retry_after: Some(std::time::Duration::from_millis(1500)),
                message: "slow".into(),
            }),
            ErrorKind::RateLimited,
        ),
        (
            Script::Fail(ProviderError::Overloaded("busy".into())),
            ErrorKind::Overloaded,
        ),
        (
            Script::Fail(ProviderError::InvalidRequest("bad model".into())),
            ErrorKind::InvalidRequest,
        ),
        (
            Script::Fail(ProviderError::Api {
                status: 500,
                message: "broken".into(),
            }),
            ErrorKind::Provider,
        ),
        (
            Script::Stream(vec![
                Ok(StreamEvent::TextDelta("partial".into())),
                Err(ProviderError::Network("reset".into())),
            ]),
            ErrorKind::Network,
        ),
        (
            Script::Stream(vec![Ok(StreamEvent::TextDelta("partial".into()))]),
            ErrorKind::Provider,
        ),
    ];
    for (script, kind) in failures {
        let f = Fixture::new(vec![script, text("recovered")]);
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        send(&h, "first");
        let events = finish(&mut rx).await;
        let Event::TurnFailed {
            error,
            steps,
            usage,
            ..
        } = &events.last().unwrap().event
        else {
            panic!()
        };
        assert_eq!(error.kind, kind);
        assert_eq!(*steps, 1);
        assert_eq!(*usage, Usage::default());
        assert_eq!(
            error.retry_after_ms,
            if kind == ErrorKind::RateLimited {
                Some(1500)
            } else {
                None
            }
        );
        assert_eq!(f.history(&h), [Message::user_text("first")]);
        send(&h, "again");
        finish(&mut rx).await;
        let requests = f.provider.requests.lock().unwrap().clone();
        assert_eq!(
            requests[1].messages[0].content,
            [ContentBlock::text("first"), ContentBlock::text("again")]
        );
        drop(requests);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn step_limit_records_completed_usage_and_tool_results() {
    let f = Fixture::new(vec![tools(&[("a", "read")]), text("next turn")]);
    let mut setup = f.setup(OpenMode::New);
    setup.max_steps = 1;
    let h = start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    send(&h, "loop");
    let events = finish(&mut rx).await;
    assert!(
        matches!(&events.last().unwrap().event,Event::TurnFailed {error:ErrorInfo {kind:ErrorKind::StepLimit,..},steps:1,usage:u,..} if *u==usage())
    );
    assert_eq!(f.history(&h).len(), 3);
    send(&h, "continue");
    assert!(matches!(
        finish(&mut rx).await.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn idle_and_running_commands_are_rejected_without_changing_history() {
    let f = Fixture::new(vec![Script::StallStream, text("next")]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    h.send(Command::Interrupt).unwrap();
    send(&h, " \n");
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    resolve(&h, "none", ApprovalDecision::Allow);
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    assert!(f.history(&h).is_empty());
    send(&h, "first");
    until(&mut rx, |e| matches!(e, Event::TextDelta { .. })).await;
    let before = f.history(&h);
    send(&h, "queued?");
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    resolve(&h, "none", ApprovalDecision::Allow);
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    assert_eq!(f.history(&h), before);
    h.send(Command::Interrupt).unwrap();
    finish(&mut rx).await;
    send(&h, "works");
    finish(&mut rx).await;
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn interruption_at_each_wait_saves_valid_history_and_allows_a_further_turn() {
    for phase in ["start", "stream", "approval", "tool"] {
        let first = match phase {
            "start" => Script::StallStart,
            "stream" => Script::StallStream,
            _ => tools(&[("first", "read"), ("pending", "write"), ("later", "read")]),
        };
        let f = Fixture::new(vec![first, text("recovered")]);
        let mut setup = f.setup(OpenMode::New);
        if phase == "tool" {
            setup.allow_all = true;
            setup.tools = vec![
                f.read.clone(),
                FakeTool::new("write", true) as Arc<dyn Tool>,
            ];
        }
        let h = start_session(setup).await.unwrap();
        f.provider.watch_store(f.store.clone(), h.info().id.clone());
        let mut rx = h.subscribe();
        send(&h, "first");
        match phase {
            "start" => {
                until(&mut rx, |e| matches!(e, Event::TurnStarted { .. })).await;
            }
            "stream" => {
                until(&mut rx, |e| matches!(e, Event::TextDelta { .. })).await;
            }
            "approval" => {
                until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
            }
            _ => {
                until(
                    &mut rx,
                    |e| matches!(e,Event::ToolCallStarted {id} if id=="pending"),
                )
                .await;
            }
        }
        h.send(Command::Interrupt).unwrap();
        let ending = finish(&mut rx).await;
        assert!(matches!(
            ending.last().unwrap().event,
            Event::TurnInterrupted { .. }
        ));
        let history = f.history(&h);
        if phase == "approval" || phase == "tool" {
            assert_eq!(
                results(&history)
                    .iter()
                    .map(|r| r.status)
                    .collect::<Vec<_>>(),
                [ToolStatus::Ok, ToolStatus::Cancelled, ToolStatus::Cancelled]
            );
            assert_eq!(
                ending
                    .iter()
                    .filter(|e| matches!(e.event, Event::ToolCallFinished { .. }))
                    .count(),
                2
            );
        } else {
            assert_eq!(history, [Message::user_text("first")]);
            // Interrupt can win before stream() is entered in the start case.
            if f.provider.requests.lock().unwrap().is_empty() {
                f.provider.scripts.lock().unwrap().pop_front();
            }
        }
        send(&h, "next");
        assert!(matches!(
            finish(&mut rx).await.last().unwrap().event,
            Event::TurnFinished { .. }
        ));
        let record = f.store.session_record(&h.info().id).unwrap();
        assert_eq!(record.turn_count, 2);
        f.history(&h);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn shutdown_and_dropping_all_handles_interrupt_running_work_and_close_subscribers() {
    for explicit in [false, true] {
        let f = Fixture::new(vec![Script::StallStream]);
        let h = f.open(OpenMode::New).await;
        let mut rx = h.subscribe();
        send(&h, "first");
        until(&mut rx, |e| matches!(e, Event::TextDelta { .. })).await;
        let id = h.info().id.clone();
        if explicit {
            h.send(Command::Shutdown).unwrap();
            h.closed().await;
        } else {
            drop(h);
        }
        assert!(matches!(
            finish(&mut rx).await.last().unwrap().event,
            Event::TurnInterrupted { .. }
        ));
        assert!(rx.recv().await.is_none());
        let stored = f.store.load_session(&id).unwrap();
        assert_eq!(stored.messages, [Message::user_text("first")]);
        assert_eq!(stored.record.turn_count, 1);
    }
}

#[tokio::test]
async fn closed_sessions_resume_exact_history_and_prompt_in_memory_and_sqlite() {
    for sqlite in [false, true] {
        let mut f = Fixture::new(vec![
            text("one answer"),
            text("two answer"),
            text("three answer"),
        ]);
        if sqlite {
            f.store = Arc::new(SqliteStore::open(f.dirs.data_dir.join("sessions.db")).unwrap());
        }
        std::fs::write(f.cwd.join("AGENTS.md"), "Original instructions.").unwrap();
        let h = f.open(OpenMode::New).await;
        let id = h.info().id.clone();
        let mut rx = h.subscribe();
        send(&h, "one");
        finish(&mut rx).await;
        send(&h, "two");
        finish(&mut rx).await;
        let old = f.history(&h);
        let prompt = f.store.session_record(&id).unwrap().system_prompt;
        drop(h);
        assert!(rx.recv().await.is_none());
        std::fs::write(f.cwd.join("AGENTS.md"), "Changed instructions.").unwrap();
        let h = f.open(OpenMode::Resume(id.clone())).await;
        assert!(h.info().resumed);
        assert_eq!(h.info().message_count, 4);
        let mut rx = h.subscribe();
        send(&h, "three");
        let events = finish(&mut rx).await;
        assert_seq(&events, 1, &id);
        assert!(matches!(events[0].event, Event::TurnStarted { turn: 3 }));
        let requests = f.provider.requests.lock().unwrap().clone();
        assert_eq!(requests[2].messages[..old.len()], old);
        assert_eq!(requests[2].system.as_deref(), Some(prompt.as_str()));
        drop(requests);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn failed_and_interrupted_sessions_resume_pending_input_and_model_updates_are_saved() {
    for interrupted in [false, true] {
        let f = Fixture::new(vec![
            if interrupted {
                Script::StallStream
            } else {
                Script::Fail(ProviderError::Network("failed".into()))
            },
            text("resumed"),
        ]);
        let h = f.open(OpenMode::New).await;
        let id = h.info().id.clone();
        let mut rx = h.subscribe();
        send(&h, "pending");
        if interrupted {
            until(&mut rx, |e| matches!(e, Event::TextDelta { .. })).await;
            h.send(Command::Interrupt).unwrap();
        }
        finish(&mut rx).await;
        close(&h, &mut rx).await;
        let mut setup = f.setup(OpenMode::Resume(id.clone()));
        setup.model = Some("another-model".into());
        let h = start_session(setup).await.unwrap();
        let mut rx = h.subscribe();
        send(&h, "continue");
        finish(&mut rx).await;
        assert_eq!(f.store.session_record(&id).unwrap().model, "another-model");
        let requests = f.provider.requests.lock().unwrap().clone();
        assert_eq!(requests.last().unwrap().model, "another-model");
        assert_eq!(
            requests.last().unwrap().messages[0].content,
            [
                ContentBlock::text("pending"),
                ContentBlock::text("continue")
            ]
        );
        drop(requests);
        close(&h, &mut rx).await;
    }
}

#[tokio::test]
async fn invalid_saved_history_and_implicit_provider_changes_are_refused() {
    let f = Fixture::new(vec![]);
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    close(&h, &mut rx).await;
    f.store
        .append_messages(
            &id,
            0,
            &[Message {
                role: Role::Assistant,
                content: vec![],
            }],
        )
        .unwrap();
    assert!(matches!(
        start_session(f.setup(OpenMode::Resume(id.clone()))).await,
        Err(yular_core::CoreError::InvalidHistory(_))
    ));
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    close(&h, &mut rx).await;
    f.store
        .update_session(
            &id,
            SessionUpdate {
                provider: Some("other".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(start_session(f.setup(OpenMode::Resume(id))).await.is_err());
}

#[tokio::test]
async fn a_remember_write_failure_warns_but_the_approved_tool_still_runs() {
    let f = Fixture::new(vec![tools(&[("a", "shell")]), text("done")]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    // Turn the would-be grants directory into a file after engine loading.
    // This works under Windows too and requires no permission manipulation.
    std::fs::write(
        f.dirs.data_dir.join("grants"),
        "cannot create a directory here",
    )
    .unwrap();
    resolve(
        &h,
        &request.request_id,
        ApprovalDecision::AllowAndRemember {
            option_id: "command-project".into(),
        },
    );
    let events = finish(&mut rx).await;
    assert_eq!(
        names(&events),
        [
            "warning",
            "approval_resolved",
            "tool_call_started",
            "tool_call_finished",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    assert_eq!(f.shell.calls.lock().unwrap().len(), 1);
    assert_eq!(results(&f.history(&h))[0].status, ToolStatus::Ok);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_session_grant_is_not_reused_after_closing_the_actor() {
    let f = Fixture::new(vec![
        tools(&[("a", "shell")]),
        text("done"),
        tools(&[("b", "shell")]),
        text("done"),
    ]);
    let h = f.open(OpenMode::New).await;
    let id = h.info().id.clone();
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    let previous_request = request.request_id.clone();
    resolve(
        &h,
        &request.request_id,
        ApprovalDecision::AllowAndRemember {
            option_id: "command-session".into(),
        },
    );
    finish(&mut rx).await;
    close(&h, &mut rx).await;
    assert!(!f.dirs.data_dir.join("grants").exists());
    let h = f.open(OpenMode::Resume(id)).await;
    let mut rx = h.subscribe();
    send(&h, "go again");
    let events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    assert_ne!(request.request_id, previous_request);
    resolve(&h, &previous_request, ApprovalDecision::Allow);
    assert!(matches!(
        next(&mut rx).await.event,
        Event::CommandRejected { .. }
    ));
    resolve(
        &h,
        &request.request_id,
        ApprovalDecision::Deny { reason: None },
    );
    finish(&mut rx).await;
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn unknown_access_is_asked_without_options_and_no_tools_names_none() {
    let f = Fixture::new(vec![tools(&[("a", "unknown")]), text("done")]);
    let mut setup = f.setup(OpenMode::New);
    setup.tools = vec![FakeTool::new("unknown", false)];
    let h = start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    send(&h, "go");
    let events = until(&mut rx, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Event::ApprovalRequested { request } = &events.last().unwrap().event else {
        panic!()
    };
    assert!(request.options.is_empty());
    assert_eq!(request.access, AccessInfo::Unknown);
    resolve(&h, &request.request_id, ApprovalDecision::Allow);
    finish(&mut rx).await;
    close(&h, &mut rx).await;

    let f = Fixture::new(vec![tools(&[("a", "unknown")]), text("done")]);
    let mut setup = f.setup(OpenMode::New);
    setup.tools.clear();
    let h = start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    send(&h, "go");
    finish(&mut rx).await;
    assert!(results(&f.history(&h))[0].content.contains("none"));
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn the_first_input_sets_a_title_of_at_most_eighty_characters() {
    let f = Fixture::new(vec![text("ok"), text("again")]);
    let h = f.open(OpenMode::New).await;
    let mut rx = h.subscribe();
    send(&h, &format!("{}\nsecond line", "é".repeat(90)));
    finish(&mut rx).await;
    assert_eq!(
        f.store.session_record(&h.info().id).unwrap().title,
        Some("é".repeat(80))
    );
    send(&h, "do not rename");
    finish(&mut rx).await;
    assert_eq!(
        f.store.session_record(&h.info().id).unwrap().title,
        Some("é".repeat(80))
    );
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn a_zero_step_budget_fails_the_turn_without_calling_the_provider() {
    let f = Fixture::new(vec![]);
    let mut setup = f.setup(OpenMode::New);
    setup.max_steps = 0;
    let h = start_session(setup).await.unwrap();
    let mut rx = h.subscribe();
    send(&h, "task");
    let events = finish(&mut rx).await;
    assert_eq!(names(&events), ["turn_started", "turn_failed"]);
    assert!(matches!(
        &events[1].event,
        Event::TurnFailed {
            error: ErrorInfo {
                kind: ErrorKind::StepLimit,
                ..
            },
            steps: 0,
            ..
        }
    ));
    assert!(f.provider.requests.lock().unwrap().is_empty());
    assert_eq!(f.history(&h), [Message::user_text("task")]);
    close(&h, &mut rx).await;
}

#[tokio::test]
async fn two_actors_merging_pending_input_cannot_silently_overwrite_each_other() {
    for sqlite in [false, true] {
        let mut f = Fixture::new(vec![
            Script::Fail(ProviderError::Network("failed".into())),
            Script::StallStream,
        ]);
        if sqlite {
            f.store = Arc::new(SqliteStore::open(f.dirs.data_dir.join("sessions.db")).unwrap());
        }
        let original = f.open(OpenMode::New).await;
        let id = original.info().id.clone();
        let mut original_events = original.subscribe();
        send(&original, "pending");
        finish(&mut original_events).await;
        close(&original, &mut original_events).await;

        let first = f.open(OpenMode::Resume(id.clone())).await;
        let second = f.open(OpenMode::Resume(id.clone())).await;
        let mut first_events = first.subscribe();
        let mut second_events = second.subscribe();
        send(&second, "second input");
        until(&mut second_events, |event| {
            matches!(event, Event::TextDelta { .. })
        })
        .await;
        let saved = f.store.load_session(&id).unwrap();
        assert_eq!(saved.record.message_count, 1);
        assert_eq!(
            saved.messages[0].content,
            [
                ContentBlock::text("pending"),
                ContentBlock::text("second input")
            ]
        );

        send(&first, "stale input");
        let events = finish(&mut first_events).await;
        assert!(matches!(&events.last().unwrap().event,
            Event::TurnFailed { error, .. } if error.kind == ErrorKind::Store
                && error.message.contains("another yular process")
                && error.message.contains("reopen")));
        assert_eq!(f.store.load_session(&id).unwrap().messages, saved.messages);
        assert_eq!(f.provider.requests.lock().unwrap().len(), 2);
        send(&first, "try again");
        let rejected = next(&mut first_events).await;
        assert!(matches!(rejected.event, Event::CommandRejected { .. }));

        second.send(Command::Interrupt).unwrap();
        finish(&mut second_events).await;
        assert_eq!(f.store.load_session(&id).unwrap().messages, saved.messages);
        close(&first, &mut first_events).await;
        close(&second, &mut second_events).await;
    }
}

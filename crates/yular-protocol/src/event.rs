//! Ordered events emitted by a session actor.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ApprovalDecision, SessionId, StopReason, ToolStatus, Usage};

/// The version of the command/event wire protocol.
///
/// Version 2 added [`Event::Retrying`]. Version 3 added
/// [`Command::Compact`](crate::Command::Compact), the four compaction events
/// ([`Event::CompactionStarted`] and its endings) and
/// [`ErrorKind::ContextOverflow`]. Events have no catch-all variant, so a
/// client built for an older version cannot read the newer events; the
/// version tells it so before the first one arrives.
pub const PROTOCOL_VERSION: u32 = 3;

/// An event and its identity within one actor's lifetime.
///
/// `seq` starts at 1 each time a session actor starts and increases by exactly
/// 1 per event. Every subscriber sees the same number for the same event.
/// Subscriptions receive only events emitted after subscribing; nothing is
/// replayed, including when an existing saved session is resumed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// The saved session this actor owns.
    pub session_id: SessionId,
    /// The event's sequence number in this actor's lifetime.
    pub seq: u64,
    /// What happened.
    pub event: Event,
}

/// Progress, questions and endings reported to front ends.
///
/// Every started turn ends with exactly one of `TurnFinished`, `TurnFailed`
/// or `TurnInterrupted`; no event belonging to that turn follows its ending.
/// `ToolCallFinished` answers every accepted tool call, whether it ran, failed,
/// was denied, was not run, or was cancelled. `ToolCallStarted` is emitted
/// only for calls that actually run. An invalid provider response (including
/// duplicate tool ids) is rejected as a whole before accepting its calls.
/// `Retrying` never ends a turn: the same turn goes on with another attempt
/// of the model call, or ends with `TurnInterrupted` if it is interrupted
/// while waiting, or with `TurnFailed` if the attempts run out.
///
/// Every `CompactionStarted` is followed by exactly one of
/// `CompactionFinished`, `CompactionFailed` or `CompactionInterrupted`,
/// with only `Retrying` (for the summary call) in between. A compaction
/// asked for with `Command::Compact` is not a turn: no turn event belongs to
/// it. An automatic or recovery compaction happens inside a turn, between
/// two model calls; its events come between the turn's start and its one
/// ending, and the turn goes on (or ends) after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A turn has begun. Its input has been saved, unless saving it failed:
    /// then `TurnFailed` follows at once, before any model call.
    TurnStarted {
        /// Monotonically increasing turn number within this session.
        turn: u64,
    },
    /// A piece of the model's answer, possibly from a step that later fails.
    TextDelta {
        /// The new text.
        text: String,
    },
    /// A piece of the model's exposed reasoning.
    ReasoningDelta {
        /// The new text.
        text: String,
    },
    /// The model requested a tool, before any permission decision.
    ToolCallRequested {
        /// The requested call.
        call: ToolCall,
    },
    /// A permission decision is needed from a front end.
    ApprovalRequested {
        /// The question and the choices the engine offered.
        request: ApprovalRequest,
    },
    /// The pending question was settled. Interrupted questions are abandoned.
    ApprovalResolved {
        /// The question's id.
        request_id: String,
        /// The accepted answer.
        decision: ApprovalDecision,
    },
    /// This approved call is now running.
    ToolCallStarted {
        /// The model's tool-use id.
        id: String,
    },
    /// The result that will be given to the model, even if the tool never ran.
    ToolCallFinished {
        /// The model's tool-use id.
        id: String,
        /// What happened to the call.
        status: ToolStatus,
        /// The complete result content.
        content: String,
    },
    /// A model call failed for a temporary reason (rate limit, overload,
    /// network, a temporary server error) and will be made again after
    /// `delay_ms`. Emitted before the wait starts.
    ///
    /// Only an attempt that failed before any `TextDelta`, `ReasoningDelta`
    /// or tool request of its own was emitted is retried, so nothing a front
    /// end has shown ever needs to be taken back. Retries belong to the same
    /// step: they do not count as further steps.
    Retrying {
        /// The attempt that just failed, counting from 1; the next one is
        /// `attempt + 1`.
        attempt: u32,
        /// The most attempts this call gets, the first included.
        max_attempts: u32,
        /// How long the core waits before the next attempt, in milliseconds.
        delay_ms: u64,
        /// Why the attempt failed.
        error: ErrorInfo,
    },
    /// A model response completed, before its content is processed or saved.
    StepFinished {
        /// Usage for this model call alone.
        usage: Usage,
    },
    /// A turn completed successfully and its summary was recorded.
    TurnFinished {
        /// The turn number.
        turn: u64,
        /// Why the final model call stopped.
        stop_reason: StopReason,
        /// Usage summed over completed steps.
        usage: Usage,
        /// Model calls attempted, including failed or interrupted calls. A
        /// call that was retried counts once.
        steps: u32,
    },
    /// A turn failed.
    TurnFailed {
        /// The attempted turn number.
        turn: u64,
        /// The failure, including any retry delay.
        error: ErrorInfo,
        /// Usage summed over completed steps.
        usage: Usage,
        /// Model calls attempted.
        steps: u32,
    },
    /// A turn stopped after cancellation and its summary was recorded.
    TurnInterrupted {
        /// The turn number.
        turn: u64,
        /// Usage summed over completed steps.
        usage: Usage,
        /// Model calls attempted.
        steps: u32,
    },
    /// The core started replacing the older part of the history with a
    /// summary (see [`CompactionTrigger`] for why). Nothing is saved until
    /// it finishes.
    CompactionStarted {
        /// Why the history is being compacted.
        trigger: CompactionTrigger,
        /// How many messages the history holds now.
        messages: u64,
    },
    /// The history was replaced and saved: a summary message followed by
    /// the most recent messages, unchanged. The replaced messages stay in
    /// the session store's archive.
    CompactionFinished {
        /// Why the history was compacted.
        trigger: CompactionTrigger,
        /// How many messages the history held before.
        messages_before: u64,
        /// How many it holds now, the summary included.
        messages_after: u64,
        /// What the summary call cost. It is added to the session's total,
        /// but not to any turn's usage.
        usage: Usage,
    },
    /// The history could not be compacted and was left as it was.
    CompactionFailed {
        /// Why the history was being compacted.
        trigger: CompactionTrigger,
        /// What went wrong.
        error: ErrorInfo,
        /// What the summary call cost, if it completed.
        usage: Usage,
    },
    /// The compaction was cancelled (`Interrupt` or `Shutdown`); the
    /// history was left as it was.
    CompactionInterrupted {
        /// Why the history was being compacted.
        trigger: CompactionTrigger,
    },
    /// A command cannot be acted on in the current state.
    CommandRejected {
        /// Why it was refused.
        reason: String,
    },
    /// A recoverable problem, such as a choice that could not be saved.
    Warning {
        /// An explanation for the user.
        message: String,
    },
}

/// Why a history is being compacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The user asked for it (`Command::Compact`), outside any turn.
    Manual,
    /// The last model call's input passed the session's threshold, so the
    /// history was compacted before the next call of the turn.
    Automatic,
    /// The provider reported that the request no longer fits in the
    /// model's context window; the core compacts once and makes the same
    /// model call again.
    Recovery,
}

/// A model tool use with the tool's human-readable summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The model's id for this call.
    pub id: String,
    /// The tool name.
    pub name: String,
    /// A short description for display.
    pub summary: String,
    /// The arguments as supplied by the model.
    pub input: Value,
}

/// A question about one call; only these remember options may be selected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Unique for this question, including across actor restarts.
    pub request_id: String,
    /// The model's tool-use id.
    pub tool_use_id: String,
    /// The tool name.
    pub tool_name: String,
    /// A short description for display.
    pub summary: String,
    /// The original arguments.
    pub input: Value,
    /// The effect the permission engine checked.
    pub access: AccessInfo,
    /// The engine's choices, in display order; may be empty.
    pub options: Vec<RememberOption>,
}

/// The effect of a call, without a dependency on tool or permission crates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AccessInfo {
    /// Read a file.
    Read {
        /// The absolute path.
        path: String,
    },
    /// Change a file.
    Write {
        /// The absolute path.
        path: String,
    },
    /// Start a command; its effects are not contained by path rules.
    Execute {
        /// The command line.
        command: String,
    },
    /// The arguments do not describe a known effect.
    Unknown,
}

/// A way to remember this answer, supplied by the permission engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberOption {
    /// The engine's stable identifier.
    pub id: String,
    /// The engine's display label.
    pub label: String,
    /// How long the grant lasts.
    pub scope: GrantScope,
}

/// The lifetime of a remembered grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GrantScope {
    /// Until the actor is closed.
    Session,
    /// Across sessions in this project.
    Project,
}

/// A frontend-neutral failure description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorInfo {
    /// The kind of failure.
    pub kind: ErrorKind,
    /// Its explanation.
    pub message: String,
    /// A delay requested by the provider, in milliseconds.
    pub retry_after_ms: Option<u64>,
}

/// Failure categories that front ends can handle without parsing text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ErrorKind {
    /// Credentials were rejected.
    Auth,
    /// The provider asked for fewer requests.
    RateLimited,
    /// The provider is temporarily busy.
    Overloaded,
    /// The request itself was rejected.
    InvalidRequest,
    /// The conversation no longer fits in the model's context window. The
    /// core compacts it once and tries again before reporting this (unless
    /// automatic compaction is turned off). Compacting it again
    /// (`Command::Compact`) or starting a new session helps; sending it
    /// unchanged cannot.
    ContextOverflow,
    /// The connection failed.
    Network,
    /// Another provider failure, including malformed responses.
    Provider,
    /// The turn reached its model-call limit.
    StepLimit,
    /// Saving or loading session state failed.
    Store,
    /// An internal invariant could not be satisfied.
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Command;
    use serde_json::json;

    #[test]
    fn commands_and_nested_decisions_use_type_tags_and_round_trip() {
        let commands = [
            Command::SendInput {
                text: "hello".into(),
            },
            Command::ResolveApproval {
                request_id: "approval-1".into(),
                decision: ApprovalDecision::Allow,
            },
            Command::ResolveApproval {
                request_id: "approval-1".into(),
                decision: ApprovalDecision::AllowAndRemember {
                    option_id: "file-session".into(),
                },
            },
            Command::ResolveApproval {
                request_id: "approval-1".into(),
                decision: ApprovalDecision::Deny {
                    reason: Some("another file".into()),
                },
            },
            Command::Compact,
            Command::Interrupt,
            Command::Shutdown,
        ];
        for command in commands {
            let value = serde_json::to_value(&command).unwrap();
            assert!(value["type"].is_string());
            assert_eq!(serde_json::from_value::<Command>(value).unwrap(), command);
        }
        assert_eq!(
            serde_json::to_value(ApprovalDecision::Allow).unwrap(),
            json!({"type":"allow"})
        );
        assert_eq!(
            serde_json::to_value(GrantScope::Project).unwrap(),
            json!({"type":"project"})
        );
    }

    #[test]
    fn every_event_survives_the_future_socket_boundary_unchanged() {
        let usage = Usage::default();
        let events = [
            Event::TurnStarted { turn: 1 },
            Event::TextDelta {
                text: "text".into(),
            },
            Event::ReasoningDelta {
                text: "reason".into(),
            },
            Event::ToolCallRequested {
                call: ToolCall {
                    id: "a".into(),
                    name: "read".into(),
                    summary: "read file".into(),
                    input: json!({"path":"file"}),
                },
            },
            Event::ApprovalRequested {
                request: ApprovalRequest {
                    request_id: "approval-1".into(),
                    tool_use_id: "a".into(),
                    tool_name: "read".into(),
                    summary: "read file".into(),
                    input: json!({"path":"file"}),
                    access: AccessInfo::Unknown,
                    options: vec![RememberOption {
                        id: "file-session".into(),
                        label: "This file".into(),
                        scope: GrantScope::Session,
                    }],
                },
            },
            Event::ApprovalResolved {
                request_id: "approval-1".into(),
                decision: ApprovalDecision::Allow,
            },
            Event::ToolCallStarted { id: "a".into() },
            Event::ToolCallFinished {
                id: "a".into(),
                status: ToolStatus::Denied,
                content: "no".into(),
            },
            Event::Retrying {
                attempt: 1,
                max_attempts: 5,
                delay_ms: 1000,
                error: ErrorInfo {
                    kind: ErrorKind::Overloaded,
                    message: "busy".into(),
                    retry_after_ms: None,
                },
            },
            Event::StepFinished { usage },
            Event::TurnFinished {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                usage,
                steps: 1,
            },
            Event::TurnFailed {
                turn: 1,
                error: ErrorInfo {
                    kind: ErrorKind::RateLimited,
                    message: "wait".into(),
                    retry_after_ms: Some(1234),
                },
                usage,
                steps: 1,
            },
            Event::TurnInterrupted {
                turn: 1,
                usage,
                steps: 1,
            },
            Event::CompactionStarted {
                trigger: CompactionTrigger::Manual,
                messages: 124,
            },
            Event::CompactionFinished {
                trigger: CompactionTrigger::Automatic,
                messages_before: 124,
                messages_after: 9,
                usage,
            },
            Event::CompactionFailed {
                trigger: CompactionTrigger::Recovery,
                error: ErrorInfo {
                    kind: ErrorKind::ContextOverflow,
                    message: "prompt is too long".into(),
                    retry_after_ms: None,
                },
                usage,
            },
            Event::CompactionInterrupted {
                trigger: CompactionTrigger::Manual,
            },
            Event::CommandRejected {
                reason: "running".into(),
            },
            Event::Warning {
                message: "warning".into(),
            },
        ];
        for (index, event) in events.into_iter().enumerate() {
            let envelope = EventEnvelope {
                session_id: SessionId::generate(),
                seq: index as u64 + 1,
                event,
            };
            let value = serde_json::to_value(&envelope).unwrap();
            assert!(value["event"]["type"].is_string());
            assert_eq!(
                serde_json::from_value::<EventEnvelope>(value).unwrap(),
                envelope
            );
        }
        assert_eq!(PROTOCOL_VERSION, 3);
    }

    #[test]
    fn compaction_events_and_the_command_have_a_stable_wire_shape() {
        assert_eq!(
            serde_json::to_value(Command::Compact).unwrap(),
            json!({"type": "compact"})
        );
        let finished = Event::CompactionFinished {
            trigger: CompactionTrigger::Recovery,
            messages_before: 124,
            messages_after: 9,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_input_tokens: 3,
                cache_creation_input_tokens: 4,
            },
        };
        assert_eq!(
            serde_json::to_value(&finished).unwrap(),
            json!({
                "type": "compaction_finished",
                "trigger": {"type": "recovery"},
                "messages_before": 124,
                "messages_after": 9,
                "usage": {
                    "input_tokens": 1,
                    "output_tokens": 2,
                    "cache_read_input_tokens": 3,
                    "cache_creation_input_tokens": 4,
                },
            })
        );
        assert_eq!(
            serde_json::to_value(Event::CompactionStarted {
                trigger: CompactionTrigger::Automatic,
                messages: 3,
            })
            .unwrap(),
            json!({"type": "compaction_started", "trigger": {"type": "automatic"}, "messages": 3})
        );
        assert_eq!(
            serde_json::to_value(ErrorKind::ContextOverflow).unwrap(),
            json!({"type": "context_overflow"})
        );
    }

    #[test]
    fn a_retrying_event_has_a_stable_wire_shape() {
        let event = Event::Retrying {
            attempt: 2,
            max_attempts: 5,
            delay_ms: 2000,
            error: ErrorInfo {
                kind: ErrorKind::RateLimited,
                message: "slow down".into(),
                retry_after_ms: Some(2000),
            },
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({
                "type": "retrying",
                "attempt": 2,
                "max_attempts": 5,
                "delay_ms": 2000,
                "error": {
                    "kind": {"type": "rate_limited"},
                    "message": "slow down",
                    "retry_after_ms": 2000,
                },
            })
        );
    }
}

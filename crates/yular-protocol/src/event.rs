//! Ordered events emitted by a session actor.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ApprovalDecision, SessionId, StopReason, ToolStatus, Usage};

/// The version of the command/event wire protocol.
///
/// Version 2 added [`Event::Retrying`]. Events have no catch-all variant, so
/// a client built for version 1 cannot read that event; the version tells it
/// so before the first one arrives.
pub const PROTOCOL_VERSION: u32 = 2;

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
        assert_eq!(PROTOCOL_VERSION, 2);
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

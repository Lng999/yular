//! Commands sent by any front end to a session actor.

use serde::{Deserialize, Serialize};

/// A request to a session. Input is never queued behind a running turn or a
/// running compaction: it is refused with `CommandRejected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Start a turn with visible text.
    SendInput {
        /// The user's input.
        text: String,
    },
    /// Replace the older part of the history with a summary the model
    /// writes, to make room in the context window (`/compact`).
    ///
    /// Only accepted while idle: during a turn it is refused with
    /// `CommandRejected`. It is not a turn: it is reported with
    /// `CompactionStarted` and one of `CompactionFinished`,
    /// `CompactionFailed` or `CompactionInterrupted`. `Interrupt` cancels it
    /// and leaves the history as it was.
    Compact,
    /// Settle the currently pending approval request.
    ResolveApproval {
        /// The id from `ApprovalRequested`, not the model's tool-use id.
        request_id: String,
        /// The user's choice.
        decision: ApprovalDecision,
    },
    /// Cancel the running turn or compaction; harmless while idle.
    Interrupt,
    /// Cancel a running turn or compaction, save its ending, and close the
    /// actor.
    Shutdown,
}

/// The answer to an approval request. Remember ids must be among its options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Run this call once.
    Allow,
    /// Remember one of the engine's offered choices, then run this call.
    AllowAndRemember {
        /// The offered option's stable id.
        option_id: String,
    },
    /// Refuse this call.
    Deny {
        /// An optional explanation to give the model.
        reason: Option<String>,
    },
}

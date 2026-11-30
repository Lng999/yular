//! Event, command and message types shared between the yular core and its front ends.
//!
//! Everything here is plain data. The crate has no behaviour beyond small
//! helpers, so that the core, the providers, the tools and every front end can
//! depend on it without depending on each other.

use serde::{Deserialize, Serialize};
use serde_json::Value;
mod session;
pub use session::{ParseSessionIdError, SessionId};

/// Who authored a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The person using yular, and also the carrier of tool results.
    User,
    /// The model.
    Assistant,
}

/// One entry of the conversation history, in yular's provider-neutral form.
///
/// Providers translate this to and from their own wire format. A valid history
/// alternates roles, and every [`ToolUse`] in an assistant message is answered
/// by a [`ToolResult`] with the same id in the user message that follows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Who authored the message.
    pub role: Role,
    /// The parts of the message, in order.
    pub content: Vec<ContentBlock>,
}

impl Message {
    /// A user message holding a single piece of text.
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    /// The tool calls this message asks for, in order.
    pub fn tool_uses(&self) -> impl Iterator<Item = &ToolUse> {
        self.content.iter().filter_map(|block| match block {
            ContentBlock::ToolUse(tool_use) => Some(tool_use),
            _ => None,
        })
    }

    /// All text blocks of this message joined together.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// One part of a [`Message`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// The model's reasoning. Only ever appears in assistant messages.
    Reasoning(Reasoning),
    /// A request from the model to run a tool. Only in assistant messages.
    ToolUse(ToolUse),
    /// The outcome of a tool call. Only in user messages.
    ToolResult(ToolResult),
}

/// A block of model reasoning.
///
/// Providers require their reasoning to be sent back unchanged on later
/// requests, in a format only they understand. `opaque` carries that payload
/// verbatim. A provider replays a reasoning block only when `provider` is its
/// own id, and drops the block otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reasoning {
    /// The id of the provider that produced this block (see `Provider::id`).
    pub provider: String,
    /// Human-readable reasoning text, if the provider exposes any. May be empty.
    pub text: String,
    /// The provider's own representation of the block, replayed as is.
    pub opaque: Value,
}

/// A request from the model to run a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolUse {
    /// The provider-assigned id that the matching [`ToolResult`] refers to.
    pub id: String,
    /// The name of the tool to run.
    pub name: String,
    /// The tool's arguments: always a JSON object.
    pub input: Value,
}

/// The outcome of a tool call, as shown to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    /// The id of the [`ToolUse`] this answers.
    pub tool_use_id: String,
    /// What the tool returned, or an error message.
    pub content: String,
    /// Whether the call failed.
    pub is_error: bool,
}

/// How a tool is described to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// The tool's name: ASCII letters, digits, `_` and `-` only.
    pub name: String,
    /// What the tool does and when to use it, written for the model.
    pub description: String,
    /// A JSON Schema object describing the tool's arguments.
    pub input_schema: Value,
}

/// Why the model stopped generating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its answer.
    EndTurn,
    /// The model is waiting for the results of the tool calls it made.
    ToolUse,
    /// The output token limit was reached mid-answer.
    MaxTokens,
    /// The model declined to answer.
    Refusal,
    /// Any reason yular has no specific handling for, as the provider named it.
    Other(String),
}

/// Token counts for one or more model calls.
///
/// The four counts never overlap: the total input a provider processed is
/// `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`.
/// Providers that report cached tokens as part of their input count subtract
/// them before filling this in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens that were neither read from nor written to the cache.
    pub input_tokens: u64,
    /// Tokens the model generated, including reasoning.
    pub output_tokens: u64,
    /// Input tokens served from the provider's prompt cache.
    pub cache_read_input_tokens: u64,
    /// Input tokens written to the provider's prompt cache.
    pub cache_creation_input_tokens: u64,
}

impl Usage {
    /// Adds another set of counts to this one.
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
    }
}

/// Something the core tells a front end while a turn is running.
///
/// A turn is everything that happens between one piece of user input and the
/// model's final answer to it. It consists of one or more steps; each step is
/// a single model call followed by the tool calls that the model asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// A piece of the model's answer.
    TextDelta {
        /// The new text.
        text: String,
    },
    /// A piece of the model's reasoning.
    ReasoningDelta {
        /// The new text.
        text: String,
    },
    /// A tool call is about to run. Sent after approval, if approval was needed.
    ToolCallStarted {
        /// The id of the tool call.
        id: String,
        /// The name of the tool.
        name: String,
        /// A one-line description of the call, for display.
        summary: String,
    },
    /// A tool call ended, was denied, or could not be run.
    ToolCallFinished {
        /// The id of the tool call.
        id: String,
        /// What is being reported to the model.
        content: String,
        /// Whether the call failed or was denied.
        is_error: bool,
    },
    /// One model call finished.
    StepFinished {
        /// Token counts for that call alone.
        usage: Usage,
    },
    /// The turn is over. Always the last event of a turn that did not fail.
    TurnFinished {
        /// Why the final model call stopped.
        stop_reason: StopReason,
        /// Token counts summed over every step of the turn.
        usage: Usage,
    },
}

/// A question to the user: may this tool call run?
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// The id of the tool call.
    pub tool_use_id: String,
    /// The name of the tool.
    pub tool_name: String,
    /// A one-line description of the call, for display.
    pub summary: String,
    /// The tool's full arguments.
    pub input: Value,
}

/// The answer to an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Run the tool call.
    Allow,
    /// Do not run it.
    Deny {
        /// Why, in the user's words, if they gave a reason. Shown to the model.
        reason: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn content_blocks_serialize_with_a_type_tag() {
        let block = ContentBlock::ToolUse(ToolUse {
            id: "call_1".into(),
            name: "read".into(),
            input: json!({ "path": "a.txt" }),
        });
        assert_eq!(
            serde_json::to_value(&block).unwrap(),
            json!({ "type": "tool_use", "id": "call_1", "name": "read", "input": { "path": "a.txt" } })
        );
    }

    #[test]
    fn messages_round_trip_through_json() {
        let message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Reasoning(Reasoning {
                    provider: "anthropic".into(),
                    text: "thinking".into(),
                    opaque: json!({ "signature": "abc" }),
                }),
                ContentBlock::Text { text: "hi".into() },
                ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "call_1".into(),
                    content: "ok".into(),
                    is_error: false,
                }),
            ],
        };
        let json = serde_json::to_string(&message).unwrap();
        assert_eq!(serde_json::from_str::<Message>(&json).unwrap(), message);
    }

    #[test]
    fn message_helpers_pick_out_text_and_tool_uses() {
        let message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text { text: "a".into() },
                ContentBlock::ToolUse(ToolUse {
                    id: "1".into(),
                    name: "read".into(),
                    input: json!({}),
                }),
                ContentBlock::Text { text: "b".into() },
            ],
        };
        assert_eq!(message.text(), "ab");
        assert_eq!(message.tool_uses().count(), 1);
    }

    #[test]
    fn usage_adds_field_by_field() {
        let mut total = Usage {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 4,
        };
        total.add(&Usage {
            input_tokens: 10,
            output_tokens: 20,
            cache_read_input_tokens: 30,
            cache_creation_input_tokens: 40,
        });
        assert_eq!(
            total,
            Usage {
                input_tokens: 11,
                output_tokens: 22,
                cache_read_input_tokens: 33,
                cache_creation_input_tokens: 44,
            }
        );
    }
}

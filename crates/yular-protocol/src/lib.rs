//! Event, command and message types shared between the yular core and its front ends.
//!
//! Everything here is plain data. The crate has no behaviour beyond small
//! helpers, so that the core, the providers, the tools and every front end can
//! depend on it without depending on each other.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
            content: vec![ContentBlock::text(text)],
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
                ContentBlock::Text { text, .. } => Some(text.as_str()),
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
        /// What the provider that produced this text needs to get back with
        /// it on later requests, if anything (see [`ProviderMeta`]). Always
        /// `None` for text the user wrote.
        ///
        /// Left out of the JSON when `None`, and `None` when missing, so
        /// messages saved before this field existed still load.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<ProviderMeta>,
    },
    /// The model's reasoning. Only ever appears in assistant messages.
    Reasoning(Reasoning),
    /// A request from the model to run a tool. Only in assistant messages.
    ToolUse(ToolUse),
    /// The outcome of a tool call. Only in user messages.
    ToolResult(ToolResult),
}

impl ContentBlock {
    /// A text block without provider metadata: the usual case, and the only
    /// one for text the user wrote.
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text {
            text: text.into(),
            meta: None,
        }
    }
}

/// Provider data attached to a text block.
///
/// Some providers want their earlier output sent back with details that have
/// no place in yular's neutral model, such as the id they gave a message.
/// `opaque` carries those details in the provider's own format. The rule is
/// the same as for [`Reasoning`]: a provider uses `opaque` only when
/// `provider` is its own id, and ignores it otherwise (the text itself is
/// still sent).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderMeta {
    /// The id of the provider that attached the data (see `Provider::id`).
    pub provider: String,
    /// The provider's data, meaningful only to that provider.
    pub opaque: Value,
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
    /// What the tool returned, or a message saying why there is no result.
    pub content: String,
    /// What happened to the call.
    pub status: ToolStatus,
}

impl ToolResult {
    /// Whether the call did not succeed, for whatever reason. This is what
    /// providers with a single error flag send.
    pub fn is_error(&self) -> bool {
        self.status != ToolStatus::Ok
    }
}

/// What happened to a tool call.
///
/// Every status except `Ok` means the model did not get what it asked for;
/// the variants say why, so that front ends, saved sessions and providers can
/// tell the cases apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// The tool ran and succeeded.
    Ok,
    /// The tool ran and failed, or could not be run at all (an unknown tool,
    /// malformed arguments).
    Error,
    /// The user or a permission rule refused the call.
    Denied,
    /// The model's response was cut off before the call could be made.
    NotRun,
    /// The user interrupted the turn before or while the call ran.
    Cancelled,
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

    fn tool_use(id: &str) -> ContentBlock {
        ContentBlock::ToolUse(ToolUse {
            id: id.into(),
            name: "read".into(),
            input: json!({}),
        })
    }

    fn tool_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult(ToolResult {
            tool_use_id: id.into(),
            content: "ok".into(),
            status: ToolStatus::Ok,
        })
    }

    fn reasoning() -> ContentBlock {
        ContentBlock::Reasoning(Reasoning {
            provider: "anthropic".into(),
            text: "thinking".into(),
            opaque: json!({ "signature": "abc" }),
        })
    }

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
        }
    }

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
    fn text_without_meta_leaves_the_field_out() {
        assert_eq!(
            serde_json::to_value(ContentBlock::text("hi")).unwrap(),
            json!({ "type": "text", "text": "hi" })
        );
    }

    #[test]
    fn text_with_meta_serializes_it() {
        let block = ContentBlock::Text {
            text: "hi".into(),
            meta: Some(ProviderMeta {
                provider: "openai".into(),
                opaque: json!({ "id": "msg_1" }),
            }),
        };
        let value = serde_json::to_value(&block).unwrap();
        assert_eq!(
            value,
            json!({ "type": "text", "text": "hi",
                    "meta": { "provider": "openai", "opaque": { "id": "msg_1" } } })
        );
        assert_eq!(
            serde_json::from_value::<ContentBlock>(value).unwrap(),
            block
        );
    }

    #[test]
    fn text_saved_before_meta_existed_still_parses() {
        let old = r#"{"type":"text","text":"hello"}"#;
        assert_eq!(
            serde_json::from_str::<ContentBlock>(old).unwrap(),
            ContentBlock::text("hello")
        );
    }

    #[test]
    fn tool_status_serializes_in_snake_case() {
        let statuses = [
            (ToolStatus::Ok, "ok"),
            (ToolStatus::Error, "error"),
            (ToolStatus::Denied, "denied"),
            (ToolStatus::NotRun, "not_run"),
            (ToolStatus::Cancelled, "cancelled"),
        ];
        for (status, name) in statuses {
            assert_eq!(serde_json::to_value(status).unwrap(), json!(name));
        }
        let result = ToolResult {
            tool_use_id: "call_1".into(),
            content: "no".into(),
            status: ToolStatus::NotRun,
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({ "tool_use_id": "call_1", "content": "no", "status": "not_run" })
        );
    }

    #[test]
    fn only_ok_is_not_an_error() {
        for status in [
            ToolStatus::Error,
            ToolStatus::Denied,
            ToolStatus::NotRun,
            ToolStatus::Cancelled,
        ] {
            let result = ToolResult {
                tool_use_id: "1".into(),
                content: String::new(),
                status,
            };
            assert!(result.is_error(), "{status:?}");
        }
        let ok = ToolResult {
            tool_use_id: "1".into(),
            content: String::new(),
            status: ToolStatus::Ok,
        };
        assert!(!ok.is_error());
    }

    #[test]
    fn messages_round_trip_through_json() {
        let message = Message {
            role: Role::Assistant,
            content: vec![reasoning(), ContentBlock::text("hi"), tool_result("call_1")],
        };
        let json = serde_json::to_string(&message).unwrap();
        assert_eq!(serde_json::from_str::<Message>(&json).unwrap(), message);
    }

    #[test]
    fn message_helpers_pick_out_text_and_tool_uses() {
        let message = assistant(vec![
            ContentBlock::text("a"),
            tool_use("1"),
            ContentBlock::text("b"),
        ]);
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

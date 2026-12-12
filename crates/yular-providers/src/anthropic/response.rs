//! Reading a streamed Messages API response.
//!
//! A successful response is a series of server-sent events:
//!
//! ```text
//! message_start                       the message, with empty content and the input usage
//!   content_block_start   index 0     one block opens
//!   content_block_delta   index 0     ...grows, any number of times
//!   content_block_stop    index 0     ...and closes
//!   (more blocks, each with its own index)
//! message_delta                       stop reason and final usage
//! message_stop                        the end
//! ```
//!
//! with `ping` keep-alives anywhere and possibly an `error` event instead of
//! the rest. [`MessageAssembler`] consumes these one at a time and builds the
//! finished assistant message, while [`into_event_stream`] wires it to the
//! HTTP response and produces the [`EventStream`] the core reads.

use eventsource_stream::{EventStreamError, Eventsource};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Map, Value};
use yular_protocol::{ContentBlock, Message, Reasoning, Role, StopReason, ToolUse, Usage};

use super::PROVIDER_ID;
use super::errors::{self, ApiErrorDetail};
use crate::{Completion, EventStream, ProviderError, StreamEvent, Timeouts};

/// Turns a successful HTTP response into the stream of [`StreamEvent`]s.
///
/// `timeouts` are those of the client that sent the request; they are only
/// used to describe a timeout that ends the stream.
pub(super) fn into_event_stream(response: reqwest::Response, timeouts: Timeouts) -> EventStream {
    let sse_events = response.bytes_stream().eventsource();
    let state = StreamState {
        sse_events: Box::pin(sse_events),
        assembler: MessageAssembler::default(),
        finished: false,
        timeouts,
    };

    // `unfold` calls the closure once per item the consumer asks for, handing
    // over the state each time. Returning `None` ends the stream.
    let stream = futures::stream::unfold(state, |mut state| async move {
        let item = state.next_item().await?;
        Some((item, state))
    });
    Box::pin(stream)
}

type SseStream = std::pin::Pin<
    Box<
        dyn futures::Stream<
                Item = Result<eventsource_stream::Event, EventStreamError<reqwest::Error>>,
            > + Send,
    >,
>;

struct StreamState {
    sse_events: SseStream,
    assembler: MessageAssembler,
    /// Set once the final item (a `Completed` or an `Err`) has been produced,
    /// so that nothing ever follows it.
    finished: bool,
    timeouts: Timeouts,
}

impl StreamState {
    /// Reads server-sent events until one of them produces an item for the
    /// consumer. Returns `None` once the stream is over.
    async fn next_item(&mut self) -> Option<Result<StreamEvent, ProviderError>> {
        if self.finished {
            return None;
        }
        loop {
            let sse_event = match self.sse_events.next().await {
                Some(Ok(event)) => event,
                Some(Err(error)) => {
                    self.finished = true;
                    return Some(Err(map_sse_error(error, self.timeouts)));
                }
                None => {
                    self.finished = true;
                    return Some(Err(ProviderError::Protocol(
                        "the stream ended before the message was complete".to_owned(),
                    )));
                }
            };

            match self.assembler.handle(&sse_event.data) {
                Ok(Step::Nothing) => continue,
                Ok(Step::Emit(event)) => return Some(Ok(event)),
                Ok(Step::Done(completion)) => {
                    self.finished = true;
                    return Some(Ok(StreamEvent::Completed(completion)));
                }
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

fn map_sse_error(error: EventStreamError<reqwest::Error>, timeouts: Timeouts) -> ProviderError {
    match error {
        EventStreamError::Transport(error) => errors::from_transport_error(error, timeouts),
        EventStreamError::Utf8(error) => {
            ProviderError::Protocol(format!("the stream is not valid UTF-8: {error}"))
        }
        EventStreamError::Parser(error) => ProviderError::Protocol(format!(
            "the stream is not valid server-sent events: {error}"
        )),
    }
}

/// What the consumer should see after one server-sent event.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Nothing visible happened (a ping, a block opening, ...).
    Nothing,
    /// A delta to pass on.
    Emit(StreamEvent),
    /// The message is complete; this is the last item.
    Done(Completion),
}

// ----- The wire format -------------------------------------------------------
//
// Only the fields this module uses are declared; serde ignores the rest. Each
// enum has an `Unknown` variant so that event and delta types added to the API
// later are skipped instead of failing the stream.

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApiEvent {
    MessageStart {
        message: ApiMessageStart,
    },
    ContentBlockStart {
        index: u64,
        /// Kept as raw JSON: thinking blocks must be replayed exactly as
        /// received, including fields this module does not know about.
        content_block: Value,
    },
    ContentBlockDelta {
        index: u64,
        delta: ApiDelta,
    },
    ContentBlockStop {
        index: u64,
    },
    MessageDelta {
        delta: ApiMessageDelta,
        #[serde(default)]
        usage: Option<ApiUsage>,
    },
    MessageStop {},
    Ping {},
    Error {
        error: ApiErrorDetail,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
struct ApiMessageStart {
    #[serde(default)]
    usage: Option<ApiUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApiDelta {
    TextDelta {
        text: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    SignatureDelta {
        signature: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
struct ApiMessageDelta {
    #[serde(default)]
    stop_reason: Option<String>,
}

/// Token counts as Anthropic reports them. Every field may be missing or
/// `null`, which is why they are all optional.
#[derive(Debug, Default, Deserialize)]
struct ApiUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
}

impl ApiUsage {
    /// Takes every count that `newer` reports.
    ///
    /// The counts in `message_delta` are cumulative totals for the whole
    /// message, not increments, so a newer value replaces the older one. A
    /// count the newer event leaves out keeps its value from `message_start`.
    fn update(&mut self, newer: &ApiUsage) {
        fn take(old: &mut Option<u64>, new: Option<u64>) {
            if new.is_some() {
                *old = new;
            }
        }
        take(&mut self.input_tokens, newer.input_tokens);
        take(&mut self.output_tokens, newer.output_tokens);
        take(
            &mut self.cache_read_input_tokens,
            newer.cache_read_input_tokens,
        );
        take(
            &mut self.cache_creation_input_tokens,
            newer.cache_creation_input_tokens,
        );
    }

    fn to_usage(&self) -> Usage {
        // Anthropic's `input_tokens` already excludes tokens read from or
        // written to the cache (its total input is the sum of the three), so
        // the counts already follow yular's non-overlap rule unchanged.
        Usage {
            input_tokens: self.input_tokens.unwrap_or(0),
            output_tokens: self.output_tokens.unwrap_or(0),
            cache_read_input_tokens: self.cache_read_input_tokens.unwrap_or(0),
            cache_creation_input_tokens: self.cache_creation_input_tokens.unwrap_or(0),
        }
    }
}

// ----- Assembling the message ------------------------------------------------

/// A content block that has started but not yet stopped.
#[derive(Debug)]
enum OpenBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        /// The `input` from `content_block_start`, used only if no input
        /// fragments arrive.
        initial_input: Value,
        /// The JSON fragments received so far, concatenated.
        input_json: String,
    },
    Thinking {
        /// The block as `content_block_start` delivered it, completed with
        /// the accumulated text and signature when the block stops.
        raw: Map<String, Value>,
        thinking: String,
        signature: String,
    },
    /// Arrives complete in `content_block_start`; it has no readable text.
    RedactedThinking {
        raw: Value,
    },
}

/// Builds the assistant message from the stream's events, one at a time.
#[derive(Debug, Default)]
pub(super) struct MessageAssembler {
    started: bool,
    /// Blocks that are still receiving deltas, with their index.
    open_blocks: Vec<(u64, OpenBlock)>,
    /// Finished blocks with their index. The index is the block's position in
    /// the API's message, so sorting by it restores the original order.
    finished_blocks: Vec<(u64, ContentBlock)>,
    stop_reason: Option<String>,
    usage: ApiUsage,
}

impl MessageAssembler {
    /// Processes the `data` of one server-sent event.
    pub(super) fn handle(&mut self, data: &str) -> Result<Step, ProviderError> {
        // Events without data carry nothing for us.
        if data.trim().is_empty() {
            return Ok(Step::Nothing);
        }
        let event: ApiEvent = serde_json::from_str(data).map_err(|error| {
            ProviderError::Protocol(format!("could not parse a stream event: {error}"))
        })?;

        match event {
            ApiEvent::MessageStart { message } => {
                self.started = true;
                if let Some(usage) = message.usage {
                    self.usage.update(&usage);
                }
                Ok(Step::Nothing)
            }
            ApiEvent::ContentBlockStart {
                index,
                content_block,
            } => Ok(self.start_block(index, content_block)),
            ApiEvent::ContentBlockDelta { index, delta } => Ok(self.apply_delta(index, delta)),
            ApiEvent::ContentBlockStop { index } => {
                self.stop_block(index)?;
                Ok(Step::Nothing)
            }
            ApiEvent::MessageDelta { delta, usage } => {
                if delta.stop_reason.is_some() {
                    self.stop_reason = delta.stop_reason;
                }
                if let Some(usage) = usage {
                    self.usage.update(&usage);
                }
                Ok(Step::Nothing)
            }
            ApiEvent::MessageStop {} => self.finish().map(Step::Done),
            ApiEvent::Error { error } => Err(errors::from_stream_error(error)),
            ApiEvent::Ping {} | ApiEvent::Unknown => Ok(Step::Nothing),
        }
    }

    fn start_block(&mut self, index: u64, content_block: Value) -> Step {
        let block_type = content_block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text_field = |name: &str| {
            content_block
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };

        let (block, step) = match block_type {
            "text" => {
                let text = text_field("text");
                // Normally empty, but any text here is part of the answer and
                // must be shown like a delta to keep the deltas complete.
                let step = emit_if_not_empty(&text, StreamEvent::TextDelta);
                (OpenBlock::Text { text }, step)
            }
            "tool_use" => {
                let block = OpenBlock::ToolUse {
                    id: text_field("id"),
                    name: text_field("name"),
                    initial_input: content_block.get("input").cloned().unwrap_or(Value::Null),
                    input_json: String::new(),
                };
                (block, Step::Nothing)
            }
            "thinking" => {
                let thinking = text_field("thinking");
                let signature = text_field("signature");
                let step = emit_if_not_empty(&thinking, StreamEvent::ReasoningDelta);
                let raw = match content_block {
                    Value::Object(map) => map,
                    _ => Map::new(),
                };
                let block = OpenBlock::Thinking {
                    raw,
                    thinking,
                    signature,
                };
                (block, step)
            }
            "redacted_thinking" => (
                OpenBlock::RedactedThinking { raw: content_block },
                Step::Nothing,
            ),
            // A block type this code does not know, such as a server tool
            // result. Not tracking it means its deltas and stop are skipped.
            _ => return Step::Nothing,
        };

        self.open_blocks.push((index, block));
        step
    }

    fn apply_delta(&mut self, index: u64, delta: ApiDelta) -> Step {
        let Some(block) = self.open_block_mut(index) else {
            // A delta for a block of an unknown type, which is being skipped.
            return Step::Nothing;
        };

        match (block, delta) {
            (OpenBlock::Text { text }, ApiDelta::TextDelta { text: piece }) => {
                text.push_str(&piece);
                emit_if_not_empty(&piece, StreamEvent::TextDelta)
            }
            (OpenBlock::ToolUse { input_json, .. }, ApiDelta::InputJsonDelta { partial_json }) => {
                input_json.push_str(&partial_json);
                Step::Nothing
            }
            (OpenBlock::Thinking { thinking, .. }, ApiDelta::ThinkingDelta { thinking: piece }) => {
                thinking.push_str(&piece);
                emit_if_not_empty(&piece, StreamEvent::ReasoningDelta)
            }
            (
                OpenBlock::Thinking { signature, .. },
                ApiDelta::SignatureDelta { signature: piece },
            ) => {
                signature.push_str(&piece);
                Step::Nothing
            }
            // Any other pairing (for example citations on a text block) is a
            // detail this code does not use.
            _ => Step::Nothing,
        }
    }

    fn stop_block(&mut self, index: u64) -> Result<(), ProviderError> {
        let Some(position) = self.open_blocks.iter().position(|(i, _)| *i == index) else {
            // The stop of a block that is being skipped.
            return Ok(());
        };
        let (_, block) = self.open_blocks.remove(position);

        let finished = match block {
            OpenBlock::Text { text } => ContentBlock::text(text),
            OpenBlock::ToolUse {
                id,
                name,
                initial_input,
                input_json,
            } => {
                let input = parse_tool_input(&name, initial_input, &input_json)?;
                ContentBlock::ToolUse(ToolUse { id, name, input })
            }
            OpenBlock::Thinking {
                mut raw,
                thinking,
                signature,
            } => {
                raw.insert("thinking".to_owned(), Value::String(thinking.clone()));
                raw.insert("signature".to_owned(), Value::String(signature));
                ContentBlock::Reasoning(Reasoning {
                    provider: PROVIDER_ID.to_owned(),
                    text: thinking,
                    opaque: Value::Object(raw),
                })
            }
            OpenBlock::RedactedThinking { raw } => ContentBlock::Reasoning(Reasoning {
                provider: PROVIDER_ID.to_owned(),
                text: String::new(),
                opaque: raw,
            }),
        };
        self.finished_blocks.push((index, finished));
        Ok(())
    }

    fn finish(&mut self) -> Result<Completion, ProviderError> {
        if !self.started {
            return Err(ProviderError::Protocol(
                "the stream ended without a message_start event".to_owned(),
            ));
        }
        if let Some((index, _)) = self.open_blocks.first() {
            return Err(ProviderError::Protocol(format!(
                "the message ended while content block {index} was still open"
            )));
        }
        let Some(stop_reason) = self.stop_reason.take() else {
            return Err(ProviderError::Protocol(
                "the message ended without a stop reason".to_owned(),
            ));
        };
        // The answer ran into the end of the context window. Whatever it
        // holds is cut off at an arbitrary point, and the next call would
        // start with an even longer conversation, so this is the same
        // failure as a prompt that is too long, not a finished answer.
        if stop_reason == CONTEXT_WINDOW_EXCEEDED {
            return Err(ProviderError::ContextOverflow(format!(
                "the answer reached the end of the model's context window (stop reason \
                 `{CONTEXT_WINDOW_EXCEEDED}`)"
            )));
        }

        let mut blocks = std::mem::take(&mut self.finished_blocks);
        blocks.sort_by_key(|(index, _)| *index);

        Ok(Completion {
            message: Message {
                role: Role::Assistant,
                content: blocks.into_iter().map(|(_, block)| block).collect(),
            },
            stop_reason: map_stop_reason(&stop_reason),
            usage: self.usage.to_usage(),
        })
    }

    fn open_block_mut(&mut self, index: u64) -> Option<&mut OpenBlock> {
        self.open_blocks
            .iter_mut()
            .find(|(i, _)| *i == index)
            .map(|(_, block)| block)
    }
}

/// Wraps a non-empty piece of text in a stream event. Empty pieces are not
/// worth an event; the API sends them, for example, for hidden thinking.
fn emit_if_not_empty(piece: &str, make_event: fn(String) -> StreamEvent) -> Step {
    if piece.is_empty() {
        Step::Nothing
    } else {
        Step::Emit(make_event(piece.to_owned()))
    }
}

/// Parses the accumulated input of a tool call.
fn parse_tool_input(
    name: &str,
    initial_input: Value,
    input_json: &str,
) -> Result<Value, ProviderError> {
    let input = if input_json.trim().is_empty() {
        // No fragments arrived: the tool was called without arguments. Fall
        // back to the input announced at the start, which is normally `{}`.
        match initial_input {
            Value::Object(_) => initial_input,
            _ => Value::Object(Map::new()),
        }
    } else {
        serde_json::from_str(input_json).map_err(|error| {
            ProviderError::Protocol(format!(
                "the arguments of a call to tool `{name}` are not valid JSON: {error}"
            ))
        })?
    };

    if input.is_object() {
        Ok(input)
    } else {
        Err(ProviderError::Protocol(format!(
            "the arguments of a call to tool `{name}` are not a JSON object"
        )))
    }
}

/// The stop reason of an answer that filled the context window; see
/// [`MessageAssembler::finish`].
const CONTEXT_WINDOW_EXCEEDED: &str = "model_context_window_exceeded";

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::Refusal,
        // `stop_sequence`, `pause_turn` and anything added later.
        // (`model_context_window_exceeded` never gets here: it is an error.)
        other => StopReason::Other(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(assembler: &mut MessageAssembler, event: Value) -> Result<Step, ProviderError> {
        assembler.handle(&event.to_string())
    }

    #[test]
    fn unknown_events_and_pings_are_ignored() {
        let mut assembler = MessageAssembler::default();
        assert_eq!(
            feed(&mut assembler, json!({ "type": "ping" })),
            Ok(Step::Nothing)
        );
        assert_eq!(
            feed(
                &mut assembler,
                json!({ "type": "brand_new_event", "payload": [1, 2] })
            ),
            Ok(Step::Nothing)
        );
        assert_eq!(assembler.handle(""), Ok(Step::Nothing));
    }

    #[test]
    fn tool_input_falls_back_to_empty_object() {
        assert_eq!(parse_tool_input("t", json!({}), ""), Ok(json!({})));
        assert_eq!(parse_tool_input("t", Value::Null, "  "), Ok(json!({})));
        assert!(matches!(
            parse_tool_input("t", json!({}), "[1]"),
            Err(ProviderError::Protocol(_))
        ));
    }

    #[test]
    fn usage_from_message_delta_replaces_cumulative_counts() {
        let mut usage = ApiUsage {
            input_tokens: Some(10),
            output_tokens: Some(1),
            cache_read_input_tokens: Some(5),
            cache_creation_input_tokens: None,
        };
        usage.update(&ApiUsage {
            output_tokens: Some(40),
            ..ApiUsage::default()
        });
        assert_eq!(
            usage.to_usage(),
            Usage {
                input_tokens: 10,
                output_tokens: 40,
                cache_read_input_tokens: 5,
                cache_creation_input_tokens: 0,
            }
        );
    }
}

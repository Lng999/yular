//! Turning the Responses API's server-sent events into yular's stream.
//!
//! The work is split in two. [`Assembler`] is plain, synchronous code that
//! takes one event at a time and says what to emit; it knows nothing about
//! networking, which keeps it easy to follow and to test. [`event_stream`]
//! wraps it around the HTTP body.

use std::collections::VecDeque;

use eventsource_stream::{EventStreamError, Eventsource};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use yular_protocol::{
    ContentBlock, Message, ProviderMeta, Reasoning, Role, StopReason, ToolUse, Usage,
};

use crate::{Completion, EventStream, ProviderError, StreamEvent, Timeouts};

/// One server-sent event, reduced to the event types this client acts on.
///
/// The API sends many more event types than these (content part boundaries,
/// argument deltas, hosted tool progress, and whatever is added later). They
/// all land in `Unknown` and are skipped, so a new event type never breaks
/// the client.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum WireEvent {
    /// A piece of answer text.
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta { delta: String },
    /// A piece of a refusal. yular treats refusal text as answer text so the
    /// user gets to see why the model declined.
    #[serde(rename = "response.refusal.delta")]
    RefusalDelta { delta: String },
    /// A new part of a reasoning summary begins.
    #[serde(rename = "response.reasoning_summary_part.added")]
    ReasoningSummaryPartAdded,
    /// A piece of reasoning summary text.
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta { delta: String },
    /// A piece of raw reasoning text, sent by models that expose it.
    #[serde(rename = "response.reasoning_text.delta")]
    ReasoningTextDelta { delta: String },
    /// One output item is finished.
    #[serde(rename = "response.output_item.done")]
    OutputItemDone {
        #[serde(default)]
        output_index: Option<u64>,
        item: Value,
    },
    /// The response finished normally.
    #[serde(rename = "response.completed")]
    Completed { response: WireResponse },
    /// The response finished early, for example at the token limit.
    #[serde(rename = "response.incomplete")]
    Incomplete { response: WireResponse },
    /// The model failed to produce a response.
    #[serde(rename = "response.failed")]
    Failed { response: WireResponse },
    /// An error occurred while streaming.
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
    },
    /// Any event type this client has no use for.
    #[serde(other)]
    Unknown,
}

/// The parts of the response object this client reads. Every field is
/// optional because several are `null` in some events (for example `usage`
/// in `response.incomplete`).
#[derive(Debug, Default, Deserialize)]
struct WireResponse {
    #[serde(default)]
    output: Option<Vec<Value>>,
    #[serde(default)]
    incomplete_details: Option<WireIncompleteDetails>,
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    error: Option<WireError>,
}

#[derive(Debug, Default, Deserialize)]
struct WireIncompleteDetails {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WireError {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WireUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    input_tokens_details: Option<WireInputTokensDetails>,
}

#[derive(Debug, Default, Deserialize)]
struct WireInputTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
    #[serde(default)]
    cache_write_tokens: Option<u64>,
}

/// What the stream should do after one event.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Emit these items and keep reading.
    Continue(Vec<StreamEvent>),
    /// Emit these items; the last one is `Completed` and the stream is over.
    Finish(Vec<StreamEvent>),
}

/// Builds the final message from the events of one response.
#[derive(Debug, Default)]
pub(crate) struct Assembler {
    /// All answer text sent as `TextDelta` so far, to check it against the
    /// final message (see [`Assembler::finish`]).
    streamed_text: String,
    /// Whether any reasoning text has been emitted, so that summary parts can
    /// be separated by a blank line.
    streamed_reasoning: bool,
    /// Finished output items by position. Used only if the final event does
    /// not list the output itself.
    done_items: Vec<(u64, Value)>,
}

impl Assembler {
    /// Handles the `data` of one server-sent event.
    pub(crate) fn handle(&mut self, data: &str) -> Result<Step, ProviderError> {
        let data = data.trim();
        // Some compatible servers end the stream with a `[DONE]` marker and
        // keep the connection alive with empty events; neither carries data.
        if data.is_empty() || data == "[DONE]" {
            return Ok(Step::Continue(Vec::new()));
        }
        let event: WireEvent = serde_json::from_str(data)
            .map_err(|err| ProviderError::Protocol(format!("unreadable stream event: {err}")))?;

        match event {
            WireEvent::OutputTextDelta { delta } | WireEvent::RefusalDelta { delta } => {
                self.streamed_text.push_str(&delta);
                Ok(Step::Continue(vec![StreamEvent::TextDelta(delta)]))
            }
            WireEvent::ReasoningSummaryPartAdded => {
                if self.streamed_reasoning {
                    Ok(Step::Continue(vec![StreamEvent::ReasoningDelta(
                        "\n\n".to_owned(),
                    )]))
                } else {
                    Ok(Step::Continue(Vec::new()))
                }
            }
            WireEvent::ReasoningSummaryTextDelta { delta }
            | WireEvent::ReasoningTextDelta { delta } => {
                self.streamed_reasoning = true;
                Ok(Step::Continue(vec![StreamEvent::ReasoningDelta(delta)]))
            }
            WireEvent::OutputItemDone { output_index, item } => {
                let index = output_index.unwrap_or(self.done_items.len() as u64);
                self.done_items.push((index, item));
                Ok(Step::Continue(Vec::new()))
            }
            WireEvent::Completed { response } => self.finish(response, None),
            WireEvent::Incomplete { response } => {
                let reason = response
                    .incomplete_details
                    .as_ref()
                    .and_then(|details| details.reason.clone())
                    .unwrap_or_else(|| "incomplete".to_owned());
                self.finish(response, Some(reason))
            }
            WireEvent::Failed { response } => {
                let error = response.error.unwrap_or_default();
                Err(stream_error(error.code.as_deref(), error.message))
            }
            WireEvent::Error { code, message } => Err(stream_error(code.as_deref(), message)),
            WireEvent::Unknown => Ok(Step::Continue(Vec::new())),
        }
    }

    /// Builds the `Completed` event from the final response object.
    /// `incomplete_reason` is set when the response ended early.
    fn finish(
        &mut self,
        response: WireResponse,
        incomplete_reason: Option<String>,
    ) -> Result<Step, ProviderError> {
        // The final event normally lists every output item. If it does not,
        // fall back to the items collected from `response.output_item.done`.
        let items = match response.output {
            Some(output) if !output.is_empty() => output,
            _ => {
                let mut collected = std::mem::take(&mut self.done_items);
                collected.sort_by_key(|(index, _)| *index);
                collected.into_iter().map(|(_, item)| item).collect()
            }
        };

        let mut content = Vec::new();
        let mut refused = false;
        for item in &items {
            refused |= translate_item(item, &mut content)?;
        }
        let message = Message {
            role: Role::Assistant,
            content,
        };

        let mut events = Vec::new();
        // The contract promises that the deltas add up to the final text. If
        // the server sent less text as deltas than the final message holds
        // (for example, no deltas at all), send the missing tail now.
        let final_text = message.text();
        match final_text.strip_prefix(self.streamed_text.as_str()) {
            Some("") => {}
            Some(missing) => events.push(StreamEvent::TextDelta(missing.to_owned())),
            None => {
                return Err(ProviderError::Protocol(
                    "the streamed text does not match the completed response".to_owned(),
                ));
            }
        }

        let has_tool_use = message.tool_uses().next().is_some();
        let stop_reason = if has_tool_use {
            StopReason::ToolUse
        } else if let Some(reason) = incomplete_reason {
            if reason == "max_output_tokens" {
                StopReason::MaxTokens
            } else {
                StopReason::Other(reason)
            }
        } else if refused {
            StopReason::Refusal
        } else {
            StopReason::EndTurn
        };

        events.push(StreamEvent::Completed(Completion {
            message,
            stop_reason,
            usage: usage(response.usage.unwrap_or_default()),
        }));
        Ok(Step::Finish(events))
    }
}

/// Appends the content blocks for one output item. Returns whether the item
/// contained a refusal. Item types this client does not know are skipped.
fn translate_item(item: &Value, content: &mut Vec<ContentBlock>) -> Result<bool, ProviderError> {
    let mut refused = false;
    match item["type"].as_str() {
        Some("message") => {
            for part in item["content"].as_array().into_iter().flatten() {
                let (part_type, text) = match part["type"].as_str() {
                    Some("output_text") => ("output_text", part["text"].as_str()),
                    Some("refusal") => {
                        refused = true;
                        ("refusal", part["refusal"].as_str())
                    }
                    _ => continue,
                };
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    content.push(ContentBlock::Text {
                        text: text.to_owned(),
                        meta: message_meta(item, part_type),
                    });
                }
            }
        }
        Some("function_call") => {
            // A call cut off by the token limit has half-written arguments
            // and cannot be run, so it is left out.
            if item["status"].as_str() != Some("incomplete") {
                content.push(ContentBlock::ToolUse(tool_use(item)?));
            }
        }
        Some("reasoning") => content.push(ContentBlock::Reasoning(Reasoning {
            provider: "openai".to_owned(),
            text: reasoning_text(item),
            // The API needs the complete item back on the next call,
            // including its encrypted content, so keep all of it.
            opaque: item.clone(),
        })),
        _ => {}
    }
    Ok(refused)
}

/// What the API needs back, besides the text, to receive an assistant
/// message item again as it produced it: the item's `id`, its `status`, its
/// `phase` (whether it is a progress update or the final answer, which newer
/// models rely on), and whether the part was output text or a refusal.
///
/// The text itself is not repeated here, and nothing else is kept: the
/// annotations and log probabilities of a part are not needed to replay it.
/// Returns `None` when the item has no `id` (as from some compatible
/// servers), so that the text is replayed in the plain form instead.
fn message_meta(item: &Value, part_type: &str) -> Option<ProviderMeta> {
    let id = item["id"].as_str()?;
    let mut opaque = serde_json::Map::new();
    opaque.insert("id".to_owned(), json!(id));
    if let Some(status) = item["status"].as_str() {
        opaque.insert("status".to_owned(), json!(status));
    }
    if let Some(phase) = item["phase"].as_str() {
        opaque.insert("phase".to_owned(), json!(phase));
    }
    opaque.insert("part_type".to_owned(), json!(part_type));
    Some(ProviderMeta {
        provider: "openai".to_owned(),
        opaque: Value::Object(opaque),
    })
}

/// Reads a `function_call` output item.
fn tool_use(item: &Value) -> Result<ToolUse, ProviderError> {
    let field = |name: &str| {
        item[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ProviderError::Protocol(format!("function call without `{name}`")))
    };
    let id = field("call_id")?;
    let name = field("name")?;
    let arguments = item["arguments"].as_str().unwrap_or("");

    // A tool without parameters may be called with no arguments at all.
    let input = if arguments.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(arguments).map_err(|err| {
            ProviderError::Protocol(format!(
                "arguments of call `{id}` are not valid JSON: {err}"
            ))
        })?
    };
    if !input.is_object() {
        return Err(ProviderError::Protocol(format!(
            "arguments of call `{id}` are not a JSON object"
        )));
    }
    Ok(ToolUse { id, name, input })
}

/// The readable text of a reasoning item: its summary if there is one,
/// otherwise its raw reasoning text, otherwise nothing.
fn reasoning_text(item: &Value) -> String {
    let texts = |field: &str| -> Vec<String> {
        item[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str().map(str::to_owned))
            .collect()
    };
    let summary = texts("summary");
    if summary.is_empty() {
        texts("content").join("\n\n")
    } else {
        summary.join("\n\n")
    }
}

/// Converts the API's token counts to yular's.
///
/// The API's `input_tokens` is the total input, and both `cached_tokens`
/// (cache reads) and `cache_write_tokens` (cache writes) are parts of it. The
/// `Usage` counts must not overlap, so both parts are taken out of the input
/// count.
fn usage(wire: WireUsage) -> Usage {
    let details = wire.input_tokens_details.unwrap_or_default();
    let cache_read = details.cached_tokens.unwrap_or(0);
    let cache_write = details.cache_write_tokens.unwrap_or(0);
    Usage {
        input_tokens: wire
            .input_tokens
            .unwrap_or(0)
            .saturating_sub(cache_read)
            .saturating_sub(cache_write),
        output_tokens: wire.output_tokens.unwrap_or(0),
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_write,
    }
}

/// The error code of a request that does not fit in the model's context
/// window, in HTTP error bodies and in streams alike.
pub(crate) const CONTEXT_LENGTH_EXCEEDED: &str = "context_length_exceeded";

/// Maps an error reported inside the stream to a [`ProviderError`].
///
/// These errors arrive after the HTTP response started with status 200, so
/// there is no HTTP status to go by, only the error code.
pub(crate) fn stream_error(code: Option<&str>, message: Option<String>) -> ProviderError {
    let code = code.unwrap_or("unknown_error");
    let message = match message {
        Some(message) if !message.is_empty() => format!("{code}: {message}"),
        _ => code.to_owned(),
    };
    match code {
        "rate_limit_exceeded" | "slow_down" => ProviderError::RateLimited {
            retry_after: None,
            message,
        },
        "server_is_overloaded" | "service_unavailable" => ProviderError::Overloaded(message),
        // The error codes of ChatGPT plan usage, from "Structured Responses
        // errors" in the sign-in docs
        // (https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery).
        // A usage limit can arrive mid-stream as `response.failed`.
        "subscription_sharing_usage_limit_exceeded" => ProviderError::RateLimited {
            retry_after: None,
            message,
        },
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            ProviderError::Overloaded(message)
        }
        "subscription_sharing_user_not_eligible"
        | "subscription_sharing_invalid_user"
        | "subscription_sharing_route_not_supported"
        | "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context" => ProviderError::Auth(message),
        "subscription_sharing_unsupported_capability" => ProviderError::InvalidRequest(message),
        // Too long: only a shorter conversation can work.
        CONTEXT_LENGTH_EXCEEDED => ProviderError::ContextOverflow(message),
        // Problems with the input itself (bad prompt, bad image, blocked by a
        // usage policy): sending it again unchanged cannot work.
        _ if code.starts_with("invalid_") || code.contains("image") || code.contains("policy") => {
            ProviderError::InvalidRequest(message)
        }
        // Everything else, `server_error` included, is a failure on the
        // server's side. The API returns those as HTTP 500 when it can
        // report them before streaming, so the same status is used here.
        _ => ProviderError::Api {
            status: 500,
            message,
        },
    }
}

/// Wraps a successful HTTP response into yular's event stream.
///
/// `timeouts` are those of the client that sent the request; they are only
/// used to describe a timeout that ends the stream.
pub(crate) fn event_stream(response: reqwest::Response, timeouts: Timeouts) -> EventStream {
    struct State<S> {
        events: S,
        assembler: Assembler,
        /// Items decided on but not yet handed out.
        pending: VecDeque<Result<StreamEvent, ProviderError>>,
        /// Set once nothing may follow the pending items.
        ended: bool,
    }

    let state = State {
        // Boxing pins the stream in place, which `next()` requires.
        events: Box::pin(response.bytes_stream().eventsource()),
        assembler: Assembler::default(),
        pending: VecDeque::new(),
        ended: false,
    };

    // `unfold` turns this loop into a stream: each call hands out one item
    // and passes the state on to the next call.
    let stream = futures::stream::unfold(state, move |mut state| async move {
        loop {
            if let Some(item) = state.pending.pop_front() {
                return Some((item, state));
            }
            if state.ended {
                return None;
            }
            // Whatever happens next, either more items are queued or the
            // stream ends; on error or completion nothing may follow.
            match state.events.next().await {
                None => {
                    state.ended = true;
                    state.pending.push_back(Err(ProviderError::Protocol(
                        "the stream ended before the response was complete".to_owned(),
                    )));
                }
                Some(Err(err)) => {
                    state.ended = true;
                    state.pending.push_back(Err(transport_error(err, timeouts)));
                }
                Some(Ok(event)) => match state.assembler.handle(&event.data) {
                    Ok(Step::Continue(items)) => state.pending.extend(items.into_iter().map(Ok)),
                    Ok(Step::Finish(items)) => {
                        state.ended = true;
                        state.pending.extend(items.into_iter().map(Ok));
                    }
                    Err(err) => {
                        state.ended = true;
                        state.pending.push_back(Err(err));
                    }
                },
            }
        }
    });
    Box::pin(stream)
}

/// Maps a failure to read or decode the event stream.
fn transport_error(err: EventStreamError<reqwest::Error>, timeouts: Timeouts) -> ProviderError {
    match err {
        EventStreamError::Transport(err) => {
            ProviderError::Network(timeouts.describe(&err).unwrap_or_else(|| err.to_string()))
        }
        EventStreamError::Utf8(err) => {
            ProviderError::Protocol(format!("stream is not valid UTF-8: {err}"))
        }
        EventStreamError::Parser(err) => {
            ProviderError::Protocol(format!("stream is not valid server-sent events: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(output: Value) -> String {
        json!({ "type": "response.completed", "response": { "status": "completed", "output": output } })
            .to_string()
    }

    #[test]
    fn unknown_events_are_skipped() {
        let mut assembler = Assembler::default();
        let step = assembler
            .handle(r#"{"type":"response.something_new","whatever":[1,2]}"#)
            .unwrap();
        assert_eq!(step, Step::Continue(Vec::new()));
    }

    #[test]
    fn missing_deltas_are_made_up_before_completion() {
        let mut assembler = Assembler::default();
        let output = json!([{ "type": "message", "role": "assistant",
            "content": [{ "type": "output_text", "text": "Hello" }] }]);
        let Step::Finish(events) = assembler.handle(&completed(output)).unwrap() else {
            panic!("expected the stream to finish");
        };
        assert_eq!(events[0], StreamEvent::TextDelta("Hello".to_owned()));
        assert!(matches!(events[1], StreamEvent::Completed(_)));
    }

    #[test]
    fn mismatched_deltas_are_a_protocol_error() {
        let mut assembler = Assembler::default();
        assembler
            .handle(r#"{"type":"response.output_text.delta","delta":"Bye"}"#)
            .unwrap();
        let output = json!([{ "type": "message", "role": "assistant",
            "content": [{ "type": "output_text", "text": "Hello" }] }]);
        assert!(matches!(
            assembler.handle(&completed(output)),
            Err(ProviderError::Protocol(_))
        ));
    }

    #[test]
    fn output_falls_back_to_finished_items() {
        let mut assembler = Assembler::default();
        let call =
            json!({ "type": "function_call", "call_id": "c1", "name": "ls", "arguments": "{}" });
        let done = json!({ "type": "response.output_item.done", "output_index": 0, "item": call });
        assembler.handle(&done.to_string()).unwrap();
        let Step::Finish(events) = assembler.handle(&completed(json!([]))).unwrap() else {
            panic!("expected the stream to finish");
        };
        let StreamEvent::Completed(completion) = &events[0] else {
            panic!("expected a completion");
        };
        assert_eq!(completion.stop_reason, StopReason::ToolUse);
    }

    #[test]
    fn stream_errors_map_by_code() {
        assert!(matches!(
            stream_error(Some("rate_limit_exceeded"), None),
            ProviderError::RateLimited { .. }
        ));
        assert!(matches!(
            stream_error(Some("server_is_overloaded"), None),
            ProviderError::Overloaded(_)
        ));
        assert!(matches!(
            stream_error(Some("invalid_prompt"), None),
            ProviderError::InvalidRequest(_)
        ));
        assert!(matches!(
            stream_error(Some("subscription_sharing_usage_limit_exceeded"), None),
            ProviderError::RateLimited { .. }
        ));
        assert!(matches!(
            stream_error(Some("subscription_sharing_usage_unavailable"), None),
            ProviderError::Overloaded(_)
        ));
        assert!(matches!(
            stream_error(Some("subscription_sharing_user_not_eligible"), None),
            ProviderError::Auth(_)
        ));
        assert!(matches!(
            stream_error(Some("subscription_sharing_unsupported_capability"), None),
            ProviderError::InvalidRequest(_)
        ));
        assert_eq!(
            stream_error(Some("server_error"), Some("boom".to_owned())),
            ProviderError::Api {
                status: 500,
                message: "server_error: boom".to_owned()
            }
        );
    }

    #[test]
    fn truncated_function_calls_are_dropped() {
        let mut content = Vec::new();
        let item = json!({ "type": "function_call", "status": "incomplete",
            "call_id": "c1", "name": "ls", "arguments": "{\"di" });
        translate_item(&item, &mut content).unwrap();
        assert!(content.is_empty());
    }
}

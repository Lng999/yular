//! Translation of a yular [`Request`] into a Messages API request body.
//!
//! # Prompt caching
//!
//! Every call of an agent turn resends the whole conversation, so without
//! caching each step pays full price for everything before it. The body
//! therefore carries two `cache_control` breakpoints:
//!
//! 1. one at the end of the fixed prefix (the tool definitions and the system
//!    prompt, which the API renders in that order), and
//! 2. one on the last block of the conversation, which moves forward with
//!    every call.
//!
//! The API caches the prompt up to each breakpoint, keyed by its exact bytes,
//! and a later request reads any earlier entry that is a prefix of its own
//! prompt. So call N+1 reads everything call N wrote, and only pays for what
//! was appended since. The breakpoint that call N put on its last block is
//! gone from call N+1's body; that is fine, because the markers themselves are
//! not part of the cached prefix.
//!
//! Prompts shorter than the model's minimum cacheable length are simply not
//! cached; the markers cost nothing there.

use serde_json::{Value, json};
use yular_protocol::{ContentBlock, Message, Role, ToolSpec};

use super::PROVIDER_ID;
use crate::Request;

/// Builds the JSON body of a streaming `POST /v1/messages` request.
pub(super) fn build_body(request: &Request) -> Value {
    // An empty system prompt is left out: it would be noise in the prompt,
    // and the API rejects `cache_control` on an empty text block.
    let system = request
        .system
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|text| vec![json!({ "type": "text", "text": text })])
        .unwrap_or_default();
    build_body_with_system(request, system)
}

/// Builds the body like [`build_body`], with `system` as the complete list of
/// system blocks (each `{"type": "text", "text": ...}`, none empty).
///
/// This is where the cache breakpoints are placed, so that every route that
/// sends its own system blocks gets them in the same places.
pub(super) fn build_body_with_system(request: &Request, mut system: Vec<Value>) -> Value {
    let mut messages = translate_messages(&request.messages);
    mark_last_cacheable_block(&mut messages);

    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_output_tokens,
        "messages": messages,
        "stream": true,
    });

    // Optional fields are left out entirely rather than sent empty: the API
    // treats a missing field as "none", while an empty system prompt or tool
    // list is at best noise in the prompt.
    let mut tools: Vec<Value> = request.tools.iter().map(translate_tool).collect();
    // Tools come before the system prompt in the rendered prompt, so one
    // breakpoint after the last system block covers both. Without a system
    // prompt, the last tool ends the fixed prefix instead.
    if let Some(last) = system.last_mut() {
        mark_cache_breakpoint(last);
    } else if let Some(last) = tools.last_mut() {
        mark_cache_breakpoint(last);
    }
    if !system.is_empty() {
        body["system"] = Value::Array(system);
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }

    body
}

/// The block types the API accepts a `cache_control` marker on, among those
/// this module sends. Thinking blocks are not among them: they are cached as
/// part of the prefix, but cannot carry a marker themselves.
const CACHEABLE_BLOCK_TYPES: [&str; 3] = ["text", "tool_use", "tool_result"];

/// Puts the moving conversation breakpoint on the last block that can carry
/// one, searching backwards from the end of the conversation, the same way
/// the API itself places an automatic breakpoint. If no block qualifies, the
/// conversation simply gets no breakpoint.
fn mark_last_cacheable_block(messages: &mut [Value]) {
    let last = messages
        .iter_mut()
        .rev()
        .filter_map(|message| message["content"].as_array_mut())
        .flat_map(|content| content.iter_mut().rev())
        .find(|block| {
            block["type"]
                .as_str()
                .is_some_and(|kind| CACHEABLE_BLOCK_TYPES.contains(&kind))
        });
    if let Some(block) = last {
        mark_cache_breakpoint(block);
    }
}

/// Marks the prompt up to and including `block` for caching, with the
/// default five-minute lifetime. Each call of an agent loop starts well
/// within five minutes of the previous one and refreshes the entry, so the
/// one-hour lifetime, which costs more to write, would buy nothing.
fn mark_cache_breakpoint(block: &mut Value) {
    block["cache_control"] = json!({ "type": "ephemeral" });
}

fn translate_tool(tool: &ToolSpec) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.input_schema,
    })
}

/// Translates the conversation history.
///
/// Some blocks have no Anthropic equivalent and are dropped (see
/// [`translate_block`]). A message left with no blocks at all is dropped too,
/// because the API rejects empty messages. Dropping a message would put two
/// messages with the same role next to each other, which the API also
/// rejects, so such neighbours are merged into one message.
///
/// For example, an assistant message that held only another provider's
/// reasoning disappears, and the user messages before and after it become a
/// single user message. The result is a pure function of the history, so the
/// same history always produces the same bytes, which matters for prompt
/// caching and for Anthropic's checks on replayed thinking blocks.
fn translate_messages(messages: &[Message]) -> Vec<Value> {
    let mut merged: Vec<(Role, Vec<Value>)> = Vec::new();

    for message in messages {
        let blocks: Vec<Value> = message.content.iter().filter_map(translate_block).collect();
        if blocks.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some((role, previous_blocks)) if *role == message.role => {
                previous_blocks.extend(blocks);
            }
            _ => merged.push((message.role, blocks)),
        }
    }

    merged
        .into_iter()
        .map(|(role, content)| json!({ "role": role_name(role), "content": content }))
        .collect()
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

/// Translates one content block, or returns `None` when it must be dropped.
fn translate_block(block: &ContentBlock) -> Option<Value> {
    match block {
        // The API rejects empty text blocks, and an empty block carries no
        // information, so it is simply left out.
        ContentBlock::Text { text, .. } if text.is_empty() => None,
        // Anthropic needs nothing back beyond the text itself, so `meta` is
        // ignored, whichever provider set it.
        ContentBlock::Text { text, .. } => Some(json!({ "type": "text", "text": text })),

        ContentBlock::ToolUse(tool_use) => Some(json!({
            "type": "tool_use",
            "id": tool_use.id,
            "name": tool_use.name,
            "input": tool_use.input,
        })),

        ContentBlock::ToolResult(result) => Some(json!({
            "type": "tool_result",
            "tool_use_id": result.tool_use_id,
            "content": result.content,
            // Anthropic has a single error flag; the reason (failed, denied,
            // not run, cancelled) is in the content written for the model.
            "is_error": result.is_error(),
        })),

        // Anthropic verifies thinking blocks by their signature, so its own
        // blocks must go back byte for byte as they arrived. Reasoning from
        // other providers means nothing to it and is dropped.
        ContentBlock::Reasoning(reasoning) if reasoning.provider == PROVIDER_ID => {
            Some(reasoning.opaque.clone())
        }
        ContentBlock::Reasoning(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yular_protocol::{Reasoning, ToolResult, ToolStatus, ToolUse};

    fn request_with(messages: Vec<Message>) -> Request {
        Request {
            model: "claude-opus-5-5".into(),
            system: None,
            messages,
            tools: Vec::new(),
            max_output_tokens: 1024,
        }
    }

    #[test]
    fn minimal_request_has_no_system_or_tools_field() {
        let body = build_body(&request_with(vec![Message::user_text("hi")]));
        assert_eq!(
            body,
            json!({
                "model": "claude-opus-5-5",
                "max_tokens": 1024,
                "stream": true,
                "messages": [
                    { "role": "user", "content": [
                        { "type": "text", "text": "hi", "cache_control": { "type": "ephemeral" } }
                    ] }
                ],
            })
        );
    }

    #[test]
    fn empty_system_prompt_is_omitted() {
        let mut request = request_with(vec![Message::user_text("hi")]);
        request.system = Some(String::new());
        assert!(build_body(&request).get("system").is_none());
    }

    #[test]
    fn message_left_empty_is_dropped_and_neighbours_merge() {
        let foreign_reasoning = ContentBlock::Reasoning(Reasoning {
            provider: "openai".into(),
            text: "hmm".into(),
            opaque: json!({ "encrypted_content": "xyz" }),
        });
        let body = build_body(&request_with(vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "toolu_1".into(),
                    content: "ok".into(),
                    status: ToolStatus::Ok,
                })],
            },
            Message {
                role: Role::Assistant,
                content: vec![foreign_reasoning, ContentBlock::text("")],
            },
            Message::user_text("next"),
        ]));
        assert_eq!(
            body["messages"],
            json!([{
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok", "is_error": false },
                    { "type": "text", "text": "next", "cache_control": { "type": "ephemeral" } },
                ],
            }])
        );
    }

    // ----- Prompt cache breakpoints -----------------------------------------

    const BREAKPOINT: &str = r#"{"type":"ephemeral"}"#;

    fn tool(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("The {name} tool"),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn thinking(signature: &str) -> ContentBlock {
        ContentBlock::Reasoning(Reasoning {
            provider: PROVIDER_ID.into(),
            text: String::new(),
            opaque: json!({ "type": "thinking", "thinking": "", "signature": signature }),
        })
    }

    fn tool_use(id: &str) -> ContentBlock {
        ContentBlock::ToolUse(ToolUse {
            id: id.into(),
            name: "read".into(),
            input: json!({ "path": "a.txt" }),
        })
    }

    fn tool_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult(ToolResult {
            tool_use_id: id.into(),
            content: "contents".into(),
            status: ToolStatus::Ok,
        })
    }

    /// Every place in `value` that carries a `cache_control` marker, as a
    /// JSON pointer, after checking that each marker has the expected form.
    fn breakpoints(value: &Value) -> Vec<String> {
        fn walk(value: &Value, at: String, found: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    if let Some(marker) = map.get("cache_control") {
                        assert_eq!(marker.to_string(), BREAKPOINT, "at {at}");
                        found.push(at.clone());
                    }
                    for (key, child) in map {
                        walk(child, format!("{at}/{key}"), found);
                    }
                }
                Value::Array(items) => {
                    for (index, child) in items.iter().enumerate() {
                        walk(child, format!("{at}/{index}"), found);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        walk(value, String::new(), &mut found);
        found
    }

    /// The prompt as the API renders it for caching: tools, then system
    /// blocks, then every conversation block with its role, in order, each
    /// serialized to bytes.
    ///
    /// `cache_control` markers are removed first. The API's prefix match
    /// does not include the markers themselves: a block that carried the
    /// moving breakpoint in one call and none in the next is still a cache
    /// hit (the claude-api skill's prompt caching guide says to strip the
    /// markers before diffing consecutive request bodies for exactly this
    /// reason). Without that, no growing conversation could ever be cached.
    fn rendered_prompt(body: &Value) -> Vec<String> {
        let strip = |block: &Value| {
            let mut block = block.clone();
            if let Some(map) = block.as_object_mut() {
                map.remove("cache_control");
            }
            block.to_string()
        };
        let mut items = Vec::new();
        for tool in body["tools"].as_array().into_iter().flatten() {
            items.push(format!("tool {}", strip(tool)));
        }
        for block in body["system"].as_array().into_iter().flatten() {
            items.push(format!("system {}", strip(block)));
        }
        for message in body["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                items.push(format!("{} {}", message["role"], strip(block)));
            }
        }
        items
    }

    #[test]
    fn system_prompt_becomes_one_block_that_ends_the_cached_prefix() {
        let mut request = request_with(vec![Message::user_text("hi")]);
        request.system = Some("Be terse.".into());
        request.tools = vec![tool("read"), tool("write")];
        let body = build_body(&request);
        assert_eq!(
            body["system"],
            json!([{ "type": "text", "text": "Be terse.", "cache_control": { "type": "ephemeral" } }])
        );
        // The marker on the system block covers the tools, which come first
        // in the rendered prompt, so the tools themselves need none.
        assert_eq!(breakpoints(&body), ["/messages/0/content/0", "/system/0"]);
    }

    #[test]
    fn without_a_system_prompt_the_last_tool_ends_the_cached_prefix() {
        let mut request = request_with(vec![Message::user_text("hi")]);
        request.tools = vec![tool("read"), tool("write")];
        let body = build_body(&request);
        assert!(body.get("system").is_none());
        assert_eq!(breakpoints(&body), ["/messages/0/content/0", "/tools/1"]);
    }

    #[test]
    fn the_conversation_breakpoint_sits_on_the_last_block_of_any_cacheable_type() {
        let ends_with_result = build_body(&request_with(vec![
            Message::user_text("read it"),
            Message {
                role: Role::Assistant,
                content: vec![thinking("sig-1"), tool_use("toolu_1")],
            },
            Message {
                role: Role::User,
                content: vec![tool_result("toolu_1")],
            },
        ]));
        assert_eq!(breakpoints(&ends_with_result), ["/messages/2/content/0"]);

        // The last user message is empty and dropped, so the conversation
        // ends in an assistant tool call.
        let ends_with_call = build_body(&request_with(vec![
            Message::user_text("read it"),
            Message {
                role: Role::Assistant,
                content: vec![thinking("sig-1"), tool_use("toolu_1")],
            },
            Message::user_text(""),
        ]));
        assert_eq!(breakpoints(&ends_with_call), ["/messages/1/content/1"]);
    }

    #[test]
    fn thinking_blocks_never_carry_a_breakpoint() {
        // The API rejects `cache_control` on a thinking block, so the marker
        // goes on the nearest earlier block that can carry one.
        let body = build_body(&request_with(vec![
            Message::user_text("hi"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text("Thinking it over."), thinking("sig-1")],
            },
            Message::user_text(""),
        ]));
        assert_eq!(breakpoints(&body), ["/messages/1/content/0"]);
        assert!(
            body["messages"][1]["content"][1]
                .get("cache_control")
                .is_none()
        );
    }

    #[test]
    fn a_conversation_without_any_cacheable_block_gets_no_breakpoint() {
        let body = build_body(&request_with(vec![
            Message::user_text(""),
            Message {
                role: Role::Assistant,
                content: vec![thinking("sig-1")],
            },
        ]));
        assert!(breakpoints(&body).is_empty());
        assert_eq!(body["messages"][0]["content"][0]["type"], "thinking");
    }

    #[test]
    fn the_same_request_always_produces_the_same_bytes() {
        let mut request = request_with(vec![
            Message::user_text("read it"),
            Message {
                role: Role::Assistant,
                content: vec![thinking("sig-1"), tool_use("toolu_1")],
            },
            Message {
                role: Role::User,
                content: vec![tool_result("toolu_1")],
            },
        ]);
        request.system = Some("Be terse.".into());
        request.tools = vec![tool("read")];
        let first = serde_json::to_vec(&build_body(&request)).unwrap();
        let second = serde_json::to_vec(&build_body(&request.clone())).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn each_call_of_a_growing_conversation_starts_with_everything_the_previous_call_cached() {
        let steps = [
            Message::user_text("read a.txt, then summarise it"),
            Message {
                role: Role::Assistant,
                content: vec![
                    thinking("sig-1"),
                    ContentBlock::text("Reading it."),
                    tool_use("toolu_1"),
                ],
            },
            Message {
                role: Role::User,
                content: vec![tool_result("toolu_1")],
            },
            Message {
                role: Role::Assistant,
                content: vec![thinking("sig-2"), ContentBlock::text("It says hello.")],
            },
            Message::user_text("thanks; now write b.txt"),
            Message {
                role: Role::Assistant,
                content: vec![tool_use("toolu_2")],
            },
            Message {
                role: Role::User,
                content: vec![tool_result("toolu_2")],
            },
        ];
        let body_after = |count: usize| {
            let mut request = request_with(steps[..count].to_vec());
            request.system = Some("Be terse.".into());
            request.tools = vec![tool("read"), tool("write")];
            build_body(&request)
        };

        // Every call the core makes ends with a user message.
        for count in [1, 3, 5, 7] {
            let body = body_after(count);
            let marks = breakpoints(&body);
            assert_eq!(marks.len(), 2, "after {count} messages: {marks:?}");
            assert!(marks.len() <= 4, "the API allows at most four breakpoints");
        }
        for (earlier, later) in [(1, 3), (3, 5), (5, 7), (1, 7)] {
            let cached = rendered_prompt(&body_after(earlier));
            let next = rendered_prompt(&body_after(later));
            assert!(
                next.starts_with(&cached),
                "the call after {later} messages does not start with the prompt \
                 cached after {earlier}:\n{cached:#?}\n{next:#?}"
            );
        }
    }

    #[test]
    fn tool_use_input_is_sent_as_is() {
        let block = ContentBlock::ToolUse(ToolUse {
            id: "toolu_1".into(),
            name: "read".into(),
            input: json!({ "path": "a.txt" }),
        });
        assert_eq!(
            translate_block(&block),
            Some(
                json!({ "type": "tool_use", "id": "toolu_1", "name": "read", "input": { "path": "a.txt" } })
            )
        );
    }
}

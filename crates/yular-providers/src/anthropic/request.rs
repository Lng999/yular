//! Translation of a yular [`Request`] into a Messages API request body.

use serde_json::{Value, json};
use yular_protocol::{ContentBlock, Message, Role, ToolSpec};

use super::PROVIDER_ID;
use crate::Request;

/// Builds the JSON body of a streaming `POST /v1/messages` request.
pub(super) fn build_body(request: &Request) -> Value {
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_output_tokens,
        "messages": translate_messages(&request.messages),
        "stream": true,
    });

    // Optional fields are left out entirely rather than sent empty: the API
    // treats a missing field as "none", while an empty system prompt or tool
    // list is at best noise in the prompt.
    if let Some(system) = request.system.as_deref().filter(|s| !s.is_empty()) {
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(translate_tool).collect();
    }

    body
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
                    { "role": "user", "content": [{ "type": "text", "text": "hi" }] }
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
                    { "type": "text", "text": "next" },
                ],
            }])
        );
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

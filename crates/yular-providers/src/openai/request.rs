//! Translating a yular [`Request`] into a Responses API request body.
//!
//! The body is built as a `serde_json::Value` rather than through typed
//! structs: the API accepts many optional fields and item shapes, and reasoning
//! items must be replayed exactly as the API sent them, which a `Value` does
//! without any risk of dropping fields we do not know about.

use serde_json::{Map, Value, json};
use yular_protocol::{ContentBlock, Message, Role, ToolResult, ToolSpec, ToolStatus};

use crate::Request;

/// The provider id that marks reasoning blocks this provider can replay.
const OPENAI_PROVIDER_ID: &str = "openai";

/// Builds the JSON body for `POST /v1/responses`.
pub(crate) fn build_body(request: &Request) -> Value {
    let mut body = Map::new();
    body.insert("model".to_owned(), json!(request.model));
    body.insert(
        "input".to_owned(),
        Value::Array(input_items(&request.messages)),
    );
    body.insert("stream".to_owned(), json!(true));
    // yular keeps the whole history itself and resends it on every call, so
    // the server has no reason to keep a copy of the response.
    body.insert("store".to_owned(), json!(false));
    // With `store: false` the API already returns encrypted reasoning content
    // by default; the docs still accept this explicit request "for
    // compatibility", and sending it keeps older or compatible servers
    // returning the content we need to replay reasoning on the next call.
    body.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
    body.insert(
        "max_output_tokens".to_owned(),
        json!(request.max_output_tokens),
    );
    if let Some(system) = &request.system {
        body.insert("instructions".to_owned(), json!(system));
    }
    if !request.tools.is_empty() {
        let tools = request.tools.iter().map(function_tool).collect();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    Value::Object(body)
}

/// Describes one tool as a Responses API function tool.
fn function_tool(tool: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
        // Strict mode only accepts a subset of JSON Schema, and our tools'
        // schemas are arbitrary. Leaving `strict` out is not enough: the API
        // then tries to make the schema strict on its own, so opt out
        // explicitly.
        "strict": false,
    })
}

/// Flattens the conversation into the API's list of input items.
///
/// The API has no notion of a "message" that groups text, tool calls and
/// reasoning together: each of those is its own item in one flat list. The
/// order of the blocks is kept, because the API expects reasoning items to sit
/// exactly where they were produced, before the calls they led to.
fn input_items(messages: &[Message]) -> Vec<Value> {
    let mut items = Vec::new();
    for message in messages {
        let mut message_items: Vec<Value> = Vec::new();
        for block in &message.content {
            // Text from one assistant message item of the API may have been
            // split into several blocks; they go back into one item.
            if let Some(part) = output_message_part(message.role, block) {
                add_output_message_part(&mut message_items, part);
                continue;
            }
            if let Some(item) = input_item(message.role, block) {
                message_items.push(item);
            }
        }
        // A reasoning item must be followed by the output it led to (a
        // message or a function call). One that ends the assistant's turn,
        // because the response was cut off during reasoning, would make
        // the API reject this request and every later one, so it is
        // dropped. Leaving reasoning out is always allowed: the model just
        // does not see its earlier thoughts.
        while message_items
            .last()
            .is_some_and(|item| item["type"] == "reasoning")
        {
            message_items.pop();
        }
        items.extend(message_items);
    }
    items
}

/// Translates one content block, or returns `None` for a block the API must
/// not see.
fn input_item(role: Role, block: &ContentBlock) -> Option<Value> {
    match block {
        // An empty text block carries nothing, and an empty message is not
        // something the API is guaranteed to accept. The core no longer
        // stores such blocks, but older saved histories may hold them.
        ContentBlock::Text { text, .. } if text.is_empty() => None,
        ContentBlock::Text { text, .. } => Some(match role {
            Role::User => json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }],
            }),
            // Assistant text without this provider's metadata (written by
            // another provider, or saved before yular kept the metadata)
            // has no `id` to send back. The API also accepts an assistant
            // message with plain string content, which needs none.
            Role::Assistant => json!({
                "type": "message",
                "role": "assistant",
                "content": text,
            }),
        }),
        ContentBlock::ToolUse(tool_use) => Some(json!({
            "type": "function_call",
            "call_id": tool_use.id,
            "name": tool_use.name,
            // The API wants the arguments as a JSON-encoded string, not as an
            // object.
            "arguments": tool_use.input.to_string(),
        })),
        ContentBlock::ToolResult(result) => Some(json!({
            "type": "function_call_output",
            "call_id": result.tool_use_id,
            "output": tool_output(result),
        })),
        // Reasoning items are opaque to us and must be sent back unchanged.
        // Reasoning from another provider means nothing to this API.
        ContentBlock::Reasoning(reasoning) => {
            (reasoning.provider == OPENAI_PROVIDER_ID).then(|| reasoning.opaque.clone())
        }
    }
}

/// The output of a tool call as the model will read it.
///
/// The API has no error flag on tool output, so a call that did not succeed
/// would look just like one that did. A marker line in front of the content
/// says what happened instead. The markers never change, so that the same
/// history always produces the same request bytes (which prompt caching
/// depends on).
fn tool_output(result: &ToolResult) -> String {
    let marker = match result.status {
        ToolStatus::Ok => return result.content.clone(),
        ToolStatus::Error => "[tool call failed]",
        ToolStatus::Denied => "[tool call denied]",
        ToolStatus::NotRun => "[tool call not run]",
        ToolStatus::Cancelled => "[tool call cancelled]",
    };
    format!("{marker}\n{}", result.content)
}

/// One content part of an assistant message item, and the item it belongs to,
/// rebuilt from a text block's metadata (`message_meta` in the `stream`
/// module says what is stored).
struct OutputMessagePart {
    /// The item's `id`, which ties together the parts of one item.
    id: String,
    /// The item without its content: `type`, `role`, `id`, `status` and
    /// `phase` (when the API set one).
    item: Map<String, Value>,
    /// The content part itself.
    part: Value,
}

/// The part to replay for an assistant text block that carries this
/// provider's metadata, or `None` for any other block, which is then
/// translated by [`input_item`].
///
/// The Responses API asks for assistant messages to be sent back as it
/// produced them, with their `id` and `phase`: for newer models a missing
/// `phase` can make the model take its own progress updates for final
/// answers. Plain string content, the fallback, carries neither.
fn output_message_part(role: Role, block: &ContentBlock) -> Option<OutputMessagePart> {
    let ContentBlock::Text {
        text,
        meta: Some(meta),
    } = block
    else {
        return None;
    };
    if role != Role::Assistant || meta.provider != OPENAI_PROVIDER_ID || text.is_empty() {
        return None;
    }
    let id = meta.opaque["id"].as_str()?.to_owned();

    let mut item = Map::new();
    item.insert("type".to_owned(), json!("message"));
    item.insert("role".to_owned(), json!("assistant"));
    item.insert("id".to_owned(), json!(id));
    item.insert(
        "status".to_owned(),
        json!(meta.opaque["status"].as_str().unwrap_or("completed")),
    );
    if let Some(phase) = meta.opaque["phase"].as_str() {
        item.insert("phase".to_owned(), json!(phase));
    }

    let part = if meta.opaque["part_type"] == "refusal" {
        json!({ "type": "refusal", "refusal": text })
    } else {
        // `annotations` is required on this part. yular keeps none: they
        // come from hosted tools such as web search, which it does not use.
        json!({ "type": "output_text", "text": text, "annotations": [] })
    };
    Some(OutputMessagePart { id, item, part })
}

/// Appends a part to the assistant message item it belongs to: the last item
/// so far if it has the same `id`, otherwise a new one.
fn add_output_message_part(items: &mut Vec<Value>, part: OutputMessagePart) {
    if let Some(last) = items.last_mut() {
        if last["type"] == "message" && last["id"] == part.id.as_str() {
            if let Some(Value::Array(content)) = last.get_mut("content") {
                content.push(part.part);
                return;
            }
        }
    }
    let mut item = part.item;
    item.insert("content".to_owned(), json!([part.part]));
    items.push(Value::Object(item));
}

#[cfg(test)]
mod tests {
    use super::*;
    use yular_protocol::{Reasoning, ToolResult, ToolUse};

    fn request(messages: Vec<Message>) -> Request {
        Request {
            model: "test-model".to_owned(),
            system: None,
            messages,
            tools: Vec::new(),
            max_output_tokens: 1000,
        }
    }

    #[test]
    fn a_minimal_request_is_stateless_and_streamed() {
        let body = build_body(&request(vec![Message::user_text("hi")]));
        assert_eq!(
            body,
            json!({
                "model": "test-model",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "hi" }],
                }],
                "stream": true,
                "store": false,
                "include": ["reasoning.encrypted_content"],
                "max_output_tokens": 1000,
            })
        );
    }

    #[test]
    fn system_prompt_becomes_instructions_and_tools_become_functions() {
        let mut req = request(vec![Message::user_text("hi")]);
        req.system = Some("be brief".to_owned());
        req.tools = vec![ToolSpec {
            name: "read".to_owned(),
            description: "Reads a file.".to_owned(),
            input_schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        }];
        let body = build_body(&req);
        assert_eq!(body["instructions"], json!("be brief"));
        assert_eq!(
            body["tools"],
            json!([{
                "type": "function",
                "name": "read",
                "description": "Reads a file.",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } },
                "strict": false,
            }])
        );
    }

    #[test]
    fn assistant_messages_left_without_content_produce_no_items() {
        let openai_reasoning = json!({ "type": "reasoning", "id": "rs_1", "summary": [],
            "encrypted_content": "gAAAA" });
        let messages = vec![
            Message::user_text("first"),
            // Only an empty text block, as a provider may stream one.
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(String::new())],
            },
            Message::user_text("second"),
            // Only another provider's reasoning.
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Reasoning(Reasoning {
                    provider: "anthropic".to_owned(),
                    text: "hmm".to_owned(),
                    opaque: json!({ "type": "thinking", "signature": "sig" }),
                })],
            },
            Message::user_text("third"),
            // This provider's reasoning with nothing after it, as when the
            // response was cut off while the model was still reasoning.
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Reasoning(Reasoning {
                    provider: "openai".to_owned(),
                    text: String::new(),
                    opaque: openai_reasoning,
                })],
            },
            Message::user_text("fourth"),
        ];
        let body = build_body(&request(messages));
        let user = |text: &str| {
            json!({ "type": "message", "role": "user",
                    "content": [{ "type": "input_text", "text": text }] })
        };
        assert_eq!(
            body["input"],
            json!([user("first"), user("second"), user("third"), user("fourth")])
        );
    }

    #[test]
    fn tool_results_followed_by_text_in_one_user_message_keep_their_order() {
        // After a failed turn the core adds the next input to the user
        // message that already holds the tool results.
        let messages = vec![
            Message::user_text("read a.txt"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse(ToolUse {
                    id: "call_1".to_owned(),
                    name: "read".to_owned(),
                    input: json!({ "path": "a.txt" }),
                })],
            },
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::ToolResult(ToolResult {
                        tool_use_id: "call_1".to_owned(),
                        content: "1\thello".to_owned(),
                        status: ToolStatus::Ok,
                    }),
                    ContentBlock::text("try again".to_owned()),
                ],
            },
        ];
        let body = build_body(&request(messages));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(
            input[2],
            json!({ "type": "function_call_output", "call_id": "call_1", "output": "1\thello" })
        );
        assert_eq!(
            input[3],
            json!({ "type": "message", "role": "user",
                    "content": [{ "type": "input_text", "text": "try again" }] })
        );
    }

    #[test]
    fn history_with_tool_calls_is_flattened_in_order() {
        let openai_reasoning = json!({
            "type": "reasoning",
            "id": "rs_1",
            "summary": [],
            "encrypted_content": "gAAAA",
        });
        let messages = vec![
            Message::user_text("list files"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Reasoning(Reasoning {
                        provider: "anthropic".to_owned(),
                        text: "thinking".to_owned(),
                        opaque: json!({ "signature": "sig" }),
                    }),
                    ContentBlock::Reasoning(Reasoning {
                        provider: "openai".to_owned(),
                        text: String::new(),
                        opaque: openai_reasoning.clone(),
                    }),
                    ContentBlock::text("Let me look.".to_owned()),
                    ContentBlock::ToolUse(ToolUse {
                        id: "call_1".to_owned(),
                        name: "ls".to_owned(),
                        input: json!({ "dir": "." }),
                    }),
                ],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "call_1".to_owned(),
                    content: "no such dir".to_owned(),
                    status: ToolStatus::Error,
                })],
            },
        ];
        let body = build_body(&request(messages));
        assert_eq!(
            body["input"],
            json!([
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "list files" }],
                },
                openai_reasoning,
                { "type": "message", "role": "assistant", "content": "Let me look." },
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "ls",
                    "arguments": "{\"dir\":\".\"}",
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    // The API has no error flag, so the marker says it.
                    "output": "[tool call failed]\nno such dir",
                },
            ])
        );
    }
}

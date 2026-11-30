//! Translating a yular [`Request`] into a Responses API request body.
//!
//! The body is built as a `serde_json::Value` rather than through typed
//! structs: the API accepts many optional fields and item shapes, and reasoning
//! items must be replayed exactly as the API sent them, which a `Value` does
//! without any risk of dropping fields we do not know about.

use serde_json::{Map, Value, json};
use yular_protocol::{ContentBlock, Message, Role, ToolSpec};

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
        let mut message_items: Vec<Value> = message
            .content
            .iter()
            .filter_map(|block| input_item(message.role, block))
            .collect();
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
        // something the API is guaranteed to accept. Such blocks appear, for
        // example, when another provider streamed an empty text block.
        ContentBlock::Text { text } if text.is_empty() => None,
        ContentBlock::Text { text } => Some(match role {
            Role::User => json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }],
            }),
            // An assistant output message sent back as input must carry the
            // `id` the API gave it, which yular does not keep. The API also
            // accepts an assistant message with plain string content, which
            // needs no id, so earlier answers are replayed in that form.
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
        // The API has no error flag on tool output; an error message is
        // passed along like any other output and the model reads it as such.
        ContentBlock::ToolResult(result) => Some(json!({
            "type": "function_call_output",
            "call_id": result.tool_use_id,
            "output": result.content,
        })),
        // Reasoning items are opaque to us and must be sent back unchanged.
        // Reasoning from another provider means nothing to this API.
        ContentBlock::Reasoning(reasoning) => {
            (reasoning.provider == OPENAI_PROVIDER_ID).then(|| reasoning.opaque.clone())
        }
    }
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
                content: vec![ContentBlock::Text {
                    text: String::new(),
                }],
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
                        is_error: false,
                    }),
                    ContentBlock::Text {
                        text: "try again".to_owned(),
                    },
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
                    ContentBlock::Text {
                        text: "Let me look.".to_owned(),
                    },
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
                    is_error: true,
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
                    "output": "no such dir",
                },
            ])
        );
    }
}

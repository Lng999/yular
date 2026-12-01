//! Every way a model request made with a ChatGPT sign-in differs from one
//! made with an API key, in one place.
//!
//! The rules come from two pages of OpenAI's docs:
//! - "Models and inference"
//!   (<https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference>):
//!   `POST https://api.openai.com/v1/responses` with the access token as
//!   `Authorization: Bearer`, `store: false` and `stream: true` on every
//!   request.
//! - "Preview limitations"
//!   (<https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations>):
//!   `input` is an array with all the context, the system prompt goes in
//!   `instructions`, a list of fields must be left out, `previous_response_id`
//!   must not be used over HTTP, and function tools must be grouped in a
//!   namespace.
//!
//! The body starts as the API-key body (`super::super::request`) and is then
//! adjusted here, so the API-key path stays exactly as it was.

use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use crate::Request;

/// Request body fields the docs say to omit on this route. yular's own body
/// only ever contains `max_output_tokens` of these; the rest are removed too
/// so that a field added to the API-key body later cannot slip through.
pub(crate) const UNSUPPORTED_FIELDS: [&str; 16] = [
    "background",
    "conversation",
    "max_output_tokens",
    "max_tool_calls",
    "metadata",
    "moderation",
    "multi_agent",
    "prompt",
    "prompt_cache_retention",
    "safety_identifier",
    "temperature",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
    // Not in the list of unsupported fields, but the docs say not to use
    // it over HTTP and to send the history in `input` instead.
    "previous_response_id",
];

/// The namespace yular's tools are grouped under. The docs require function
/// tools on this route to be grouped in namespaces.
pub(crate) const TOOL_NAMESPACE: &str = "yular";

/// The namespace's description, which the model reads to understand what
/// the tools inside are for.
const TOOL_NAMESPACE_DESCRIPTION: &str =
    "Tools for reading and changing files and running commands in the user's project.";

/// Builds the body for a request made with a ChatGPT sign-in.
pub(crate) fn build_body(request: &Request) -> Value {
    let mut body = super::super::request::build_body(request);
    let map = body
        .as_object_mut()
        .expect("the request body is a JSON object");
    adapt(map);
    body
}

/// Applies the rules of this route to an API-key body.
fn adapt(body: &mut Map<String, Value>) {
    for field in UNSUPPORTED_FIELDS {
        body.remove(field);
    }
    // Both are already set for API keys; setting them again here makes this
    // function alone enough to see that the route's requirements are met.
    body.insert("store".to_owned(), json!(false));
    body.insert("stream".to_owned(), json!(true));

    if let Some(tools) = body.remove("tools") {
        body.insert(
            "tools".to_owned(),
            json!([{
                "type": "namespace",
                "name": TOOL_NAMESPACE,
                "description": TOOL_NAMESPACE_DESCRIPTION,
                "tools": tools,
            }]),
        );
    }

    // A function call sent back as history names its namespace, as the
    // model's call did, so the API can match it to the tool definition.
    if let Some(Value::Array(items)) = body.get_mut("input") {
        for item in items {
            if item["type"] == "function_call" {
                item["namespace"] = json!(TOOL_NAMESPACE);
            }
        }
    }
}

/// The message of an error response on this route.
///
/// The docs ask to keep the error code and the request ID, and warn that
/// some errors come as `{"detail": "..."}` instead of the usual `error`
/// object. The code (such as `subscription_sharing_usage_limit_exceeded`)
/// is put in front of the message, and the request ID after it, so the user
/// can quote both.
pub(crate) fn error_message(status: StatusCode, headers: &HeaderMap, body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    let code = json["error"]["code"]
        .as_str()
        .filter(|code| !code.is_empty());
    let mut message = json["detail"]
        .as_str()
        .filter(|detail| !detail.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| super::super::error_message(status, body));
    if let Some(code) = code {
        message = format!("{code}: {message}");
    }
    let request_id = ["x-request-id", "openai-request-id"]
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok());
    if let Some(id) = request_id {
        message = format!("{message} (request ID {id})");
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;
    use yular_protocol::{ContentBlock, Message, Role, ToolResult, ToolSpec, ToolStatus, ToolUse};

    fn request() -> Request {
        Request {
            model: "gpt-test".to_owned(),
            system: Some("be brief".to_owned()),
            messages: vec![
                Message::user_text("read a.txt"),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::ToolUse(ToolUse {
                        id: "call_1".to_owned(),
                        name: "read".to_owned(),
                        input: json!({ "path": "a.txt" }),
                    })],
                },
            ],
            tools: vec![ToolSpec {
                name: "read".to_owned(),
                description: "Reads a file.".to_owned(),
                input_schema: json!({ "type": "object" }),
            }],
            max_output_tokens: 1000,
        }
    }

    #[test]
    fn the_body_follows_the_route_rules() {
        let body = build_body(&request());
        assert_eq!(
            body,
            json!({
                "model": "gpt-test",
                "instructions": "be brief",
                "input": [
                    { "type": "message", "role": "user",
                      "content": [{ "type": "input_text", "text": "read a.txt" }] },
                    { "type": "function_call", "call_id": "call_1", "name": "read",
                      "namespace": "yular", "arguments": "{\"path\":\"a.txt\"}" },
                ],
                "stream": true,
                "store": false,
                "include": ["reasoning.encrypted_content"],
                "tools": [{
                    "type": "namespace",
                    "name": "yular",
                    "description": TOOL_NAMESPACE_DESCRIPTION,
                    "tools": [{
                        "type": "function",
                        "name": "read",
                        "description": "Reads a file.",
                        "parameters": { "type": "object" },
                        "strict": false,
                    }],
                }],
            })
        );
    }

    #[test]
    fn every_tool_status_is_marked_in_the_output() {
        let statuses = [
            (ToolStatus::Ok, "out"),
            (ToolStatus::Error, "[tool call failed]\nout"),
            (ToolStatus::Denied, "[tool call denied]\nout"),
            (ToolStatus::NotRun, "[tool call not run]\nout"),
            (ToolStatus::Cancelled, "[tool call cancelled]\nout"),
        ];
        for (status, expected) in statuses {
            let mut req = request();
            req.messages.push(Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "call_1".to_owned(),
                    content: "out".to_owned(),
                    status,
                })],
            });
            let body = build_body(&req);
            assert_eq!(
                body["input"][2],
                json!({ "type": "function_call_output", "call_id": "call_1", "output": expected }),
                "{status:?}"
            );
        }
    }

    #[test]
    fn every_unsupported_field_is_removed() {
        let mut body = Map::new();
        for field in UNSUPPORTED_FIELDS {
            body.insert(field.to_owned(), json!(1));
        }
        body.insert("stream".to_owned(), json!(false));
        adapt(&mut body);
        assert_eq!(
            Value::Object(body),
            json!({ "store": false, "stream": true })
        );
    }

    #[test]
    fn a_request_without_tools_sends_no_tools() {
        let mut req = request();
        req.tools.clear();
        assert!(build_body(&req).get("tools").is_none());
    }

    #[test]
    fn error_messages_keep_the_code_and_the_request_id() {
        let mut headers = HeaderMap::new();
        headers.insert("x-request-id", HeaderValue::from_static("req_123"));
        let body = r#"{"error":{"message":"Usage limit reached.","code":"subscription_sharing_usage_limit_exceeded"}}"#;
        assert_eq!(
            error_message(StatusCode::TOO_MANY_REQUESTS, &headers, body),
            "subscription_sharing_usage_limit_exceeded: Usage limit reached. (request ID req_123)"
        );
        assert_eq!(
            error_message(
                StatusCode::UNAUTHORIZED,
                &HeaderMap::new(),
                r#"{"detail":"Not allowed"}"#
            ),
            "Not allowed"
        );
    }
}

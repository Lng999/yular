//! Tests for the OpenAI provider against a local fake of the Responses API.
//!
//! The canned event streams follow the event shapes in OpenAI's streaming
//! events reference. No real API is contacted.

use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use yular_protocol::{
    ContentBlock, Message, ProviderMeta, Reasoning, Role, StopReason, ToolResult, ToolSpec,
    ToolStatus, ToolUse, Usage,
};
use yular_providers::{Completion, OpenAiProvider, Provider, ProviderError, Request, StreamEvent};

const API_KEY: &str = "sk-test-key-123";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Encodes events as a server-sent event body, the way the API sends them.
fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {}\n\n",
                event["type"].as_str().unwrap(),
                event
            )
        })
        .collect()
}

fn text_delta(delta: &str) -> Value {
    json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
            "content_index": 0, "delta": delta, "sequence_number": 1, "logprobs": [] })
}

fn message_item(text: &str) -> Value {
    json!({ "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
            "content": [{ "type": "output_text", "text": text, "annotations": [], "logprobs": [] }] })
}

/// The text block made from the single part of [`message_item`], with what
/// the provider keeps to send the item back.
fn answer_text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.to_owned(),
        meta: Some(ProviderMeta {
            provider: "openai".to_owned(),
            opaque: json!({ "id": "msg_1", "status": "completed", "part_type": "output_text" }),
        }),
    }
}

fn function_call_item(call_id: &str, name: &str, arguments: &str) -> Value {
    json!({ "id": format!("fc_{call_id}"), "type": "function_call", "status": "completed",
            "call_id": call_id, "name": name, "arguments": arguments })
}

fn reasoning_item() -> Value {
    json!({ "id": "rs_1", "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": "Thinking about files." }],
            "encrypted_content": "gAAAAABencrypted-blob==" })
}

fn usage_json(input: u64, cached: u64, output: u64) -> Value {
    json!({ "input_tokens": input, "output_tokens": output, "total_tokens": input + output,
            "input_tokens_details": { "cached_tokens": cached },
            "output_tokens_details": { "reasoning_tokens": 0 } })
}

/// The final `response.completed` event, listing `output`.
fn completed(output: Vec<Value>) -> Value {
    json!({ "type": "response.completed", "sequence_number": 99, "response": {
        "id": "resp_1", "object": "response", "status": "completed", "error": null,
        "incomplete_details": null, "output": output, "store": false,
        "usage": usage_json(10, 0, 5) } })
}

fn incomplete(reason: &str, output: Vec<Value>) -> Value {
    json!({ "type": "response.incomplete", "sequence_number": 99, "response": {
        "id": "resp_1", "object": "response", "status": "incomplete", "error": null,
        "incomplete_details": { "reason": reason }, "output": output, "usage": null } })
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "gpt-test".to_owned(),
        system: None,
        messages,
        tools: Vec::new(),
        max_output_tokens: 4096,
    }
}

/// Starts a fake server that answers every request with `body` as SSE.
async fn server_streaming(body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

fn provider(server: &MockServer) -> OpenAiProvider {
    OpenAiProvider::new(API_KEY).with_base_url(server.uri())
}

/// Runs one call and collects every item of the returned stream.
async fn run(server: &MockServer, req: Request) -> Vec<Result<StreamEvent, ProviderError>> {
    let stream = provider(server)
        .stream(req)
        .await
        .expect("stream should start");
    stream.collect().await
}

/// Runs one call that must succeed and returns its items, checking the
/// `EventStream` contract on the way: exactly one `Completed`, last, and the
/// text deltas add up to the final text.
async fn run_ok(server: &MockServer, req: Request) -> (Vec<StreamEvent>, Completion) {
    let items: Vec<StreamEvent> = run(server, req)
        .await
        .into_iter()
        .map(|item| item.expect("no errors expected"))
        .collect();
    let completions = items
        .iter()
        .filter(|event| matches!(event, StreamEvent::Completed(_)))
        .count();
    assert_eq!(completions, 1, "exactly one Completed: {items:?}");
    let Some(StreamEvent::Completed(completion)) = items.last().cloned() else {
        panic!("Completed must be last: {items:?}");
    };
    let streamed: String = items
        .iter()
        .filter_map(|event| match event {
            StreamEvent::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(streamed, completion.message.text());
    assert_eq!(completion.message.role, Role::Assistant);
    (items, completion)
}

async fn last_request_body(server: &MockServer) -> Value {
    let requests = server.received_requests().await.expect("recording is on");
    requests
        .last()
        .expect("one request")
        .body_json()
        .expect("JSON body")
}

// ---------------------------------------------------------------------------
// Successful responses
// ---------------------------------------------------------------------------

#[tokio::test]
async fn text_only_response() {
    let server = server_streaming(sse(&[
        json!({ "type": "response.created", "sequence_number": 0,
                "response": { "id": "resp_1", "status": "in_progress", "output": [] } }),
        json!({ "type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
                "item": { "id": "msg_1", "type": "message", "role": "assistant", "status": "in_progress", "content": [] } }),
        text_delta("Hel"),
        text_delta("lo!"),
        json!({ "type": "response.output_text.done", "item_id": "msg_1", "output_index": 0,
                "content_index": 0, "text": "Hello!", "sequence_number": 4 }),
        json!({ "type": "response.output_item.done", "output_index": 0, "sequence_number": 5,
                "item": message_item("Hello!") }),
        completed(vec![message_item("Hello!")]),
    ]))
    .await;

    let (items, completion) = run_ok(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(items[0], StreamEvent::TextDelta("Hel".to_owned()));
    assert_eq!(items[1], StreamEvent::TextDelta("lo!".to_owned()));
    assert_eq!(items.len(), 3);
    assert_eq!(completion.message.content, vec![answer_text("Hello!")]);
    assert_eq!(completion.stop_reason, StopReason::EndTurn);
}

#[tokio::test]
async fn single_function_call() {
    let call = function_call_item("call_1", "read", r#"{"path":"a.txt"}"#);
    let server = server_streaming(sse(&[
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_call_1",
                "output_index": 0, "delta": "{\"path\":", "sequence_number": 1 }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_call_1",
                "output_index": 0, "arguments": "{\"path\":\"a.txt\"}", "sequence_number": 2 }),
        json!({ "type": "response.output_item.done", "output_index": 0, "sequence_number": 3, "item": call }),
        completed(vec![call.clone()]),
    ]))
    .await;

    let (_, completion) = run_ok(&server, request(vec![Message::user_text("read a.txt")])).await;
    assert_eq!(
        completion.message.content,
        vec![ContentBlock::ToolUse(ToolUse {
            id: "call_1".to_owned(),
            name: "read".to_owned(),
            input: json!({ "path": "a.txt" }),
        })]
    );
    assert_eq!(completion.stop_reason, StopReason::ToolUse);
}

#[tokio::test]
async fn two_function_calls_after_text() {
    let output = vec![
        message_item("Checking both."),
        function_call_item("call_1", "read", r#"{"path":"a"}"#),
        function_call_item("call_2", "read", r#"{"path":"b"}"#),
    ];
    let server = server_streaming(sse(&[text_delta("Checking both."), completed(output)])).await;

    let (_, completion) = run_ok(&server, request(vec![Message::user_text("go")])).await;
    let calls: Vec<_> = completion.message.tool_uses().collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, "call_1");
    assert_eq!(calls[0].input, json!({ "path": "a" }));
    assert_eq!(calls[1].id, "call_2");
    assert_eq!(calls[1].input, json!({ "path": "b" }));
    assert!(matches!(
        completion.message.content[0],
        ContentBlock::Text { .. }
    ));
    assert_eq!(completion.stop_reason, StopReason::ToolUse);
}

#[tokio::test]
async fn function_call_with_empty_arguments() {
    let output = vec![function_call_item("call_1", "now", "")];
    let server = server_streaming(sse(&[completed(output)])).await;

    let (_, completion) = run_ok(&server, request(vec![Message::user_text("time?")])).await;
    let call = completion.message.tool_uses().next().expect("one call");
    assert_eq!(call.input, json!({}));
}

#[tokio::test]
async fn function_call_with_broken_arguments_is_a_protocol_error() {
    let output = vec![function_call_item("call_1", "read", "{not json")];
    let server = server_streaming(sse(&[completed(output)])).await;

    let items = run(&server, request(vec![Message::user_text("go")])).await;
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(ProviderError::Protocol(_))));
}

#[tokio::test]
async fn reasoning_round_trips_into_the_next_request() {
    let reasoning = reasoning_item();
    let call = function_call_item("call_1", "ls", "{}");
    let server = server_streaming(sse(&[
        json!({ "type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
                "item": { "id": "rs_1", "type": "reasoning", "summary": [] } }),
        json!({ "type": "response.reasoning_summary_part.added", "item_id": "rs_1", "output_index": 0,
                "summary_index": 0, "part": { "type": "summary_text", "text": "" }, "sequence_number": 2 }),
        json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0,
                "summary_index": 0, "delta": "Thinking about files.", "sequence_number": 3 }),
        json!({ "type": "response.output_item.done", "output_index": 0, "sequence_number": 4, "item": reasoning }),
        json!({ "type": "response.output_item.done", "output_index": 1, "sequence_number": 5, "item": call }),
        completed(vec![reasoning.clone(), call.clone()]),
    ]))
    .await;

    let first = request(vec![Message::user_text("list files")]);
    let (items, completion) = run_ok(&server, first.clone()).await;
    assert_eq!(
        items[0],
        StreamEvent::ReasoningDelta("Thinking about files.".to_owned())
    );
    // The reasoning block comes first, where the API produced it.
    assert_eq!(
        completion.message.content[0],
        ContentBlock::Reasoning(Reasoning {
            provider: "openai".to_owned(),
            text: "Thinking about files.".to_owned(),
            opaque: reasoning.clone(),
        })
    );

    // The next call replays the item exactly as received, before the call.
    let mut second = first;
    second.messages.push(completion.message);
    second.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult(ToolResult {
            tool_use_id: "call_1".to_owned(),
            content: "a.txt".to_owned(),
            status: ToolStatus::Ok,
        })],
    });
    run_ok(&server, second).await;
    let body = last_request_body(&server).await;
    assert_eq!(body["input"][1], reasoning);
    assert_eq!(body["input"][2]["type"], "function_call");
    assert_eq!(body["input"][3]["type"], "function_call_output");
}

#[tokio::test]
async fn unknown_event_and_item_types_are_ignored() {
    let output = vec![
        json!({ "id": "ws_1", "type": "some_future_item", "status": "completed" }),
        message_item("ok"),
    ];
    let server = server_streaming(sse(&[
        json!({ "type": "response.some_future_event", "sequence_number": 1, "payload": { "x": 1 } }),
        text_delta("ok"),
        completed(output),
    ]))
    .await;

    let (items, completion) = run_ok(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(items.len(), 2);
    assert_eq!(completion.message.content, vec![answer_text("ok")]);
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn request_headers_and_minimal_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header(
            "authorization",
            format!("Bearer {API_KEY}").as_str(),
        ))
        .and(header("accept", "text/event-stream"))
        .and(header("content-type", "application/json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse(&[completed(vec![message_item("hi")])])),
        )
        .expect(1)
        .mount(&server)
        .await;

    run_ok(&server, request(vec![Message::user_text("hi")])).await;
    let body = last_request_body(&server).await;
    // Stateless: nothing stored, nothing referring to stored state.
    assert_eq!(body["store"], json!(false));
    assert_eq!(body["stream"], json!(true));
    assert!(body.get("previous_response_id").is_none());
    assert!(body.get("conversation").is_none());
    // Empty system prompt and tool list are left out entirely.
    assert!(body.get("instructions").is_none());
    assert!(body.get("tools").is_none());
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["max_output_tokens"], 4096);
}

#[tokio::test]
async fn history_with_tools_is_translated() {
    let server = server_streaming(sse(&[completed(vec![message_item("done")])])).await;
    let mut req = request(vec![
        Message::user_text("fix it"),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Reasoning(Reasoning {
                    provider: "anthropic".to_owned(),
                    text: "hmm".to_owned(),
                    opaque: json!({ "type": "thinking", "signature": "x" }),
                }),
                ContentBlock::text("Looking."),
                ContentBlock::ToolUse(ToolUse {
                    id: "call_9".to_owned(),
                    name: "grep".to_owned(),
                    input: json!({ "pattern": "bug" }),
                }),
            ],
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult(ToolResult {
                tool_use_id: "call_9".to_owned(),
                content: "permission denied".to_owned(),
                status: ToolStatus::Error,
            })],
        },
    ]);
    req.system = Some("You are helpful.".to_owned());
    req.tools = vec![ToolSpec {
        name: "grep".to_owned(),
        description: "Searches files.".to_owned(),
        input_schema: json!({ "type": "object", "properties": { "pattern": { "type": "string" } } }),
    }];

    run_ok(&server, req).await;
    let body = last_request_body(&server).await;
    assert_eq!(body["instructions"], "You are helpful.");
    assert_eq!(
        body["tools"],
        json!([{ "type": "function", "name": "grep", "description": "Searches files.",
                 "parameters": { "type": "object", "properties": { "pattern": { "type": "string" } } },
                 "strict": false }])
    );
    // The Anthropic reasoning block is gone; everything else keeps its order.
    assert_eq!(
        body["input"],
        json!([
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "fix it" }] },
            { "type": "message", "role": "assistant", "content": "Looking." },
            { "type": "function_call", "call_id": "call_9", "name": "grep", "arguments": "{\"pattern\":\"bug\"}" },
            { "type": "function_call_output", "call_id": "call_9", "output": "[tool call failed]\npermission denied" },
        ])
    );
}

// ---------------------------------------------------------------------------
// Usage and stop reasons
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cached_tokens_are_taken_out_of_the_input_count() {
    let mut event = completed(vec![message_item("hi")]);
    event["response"]["usage"] = usage_json(1000, 300, 50);
    let server = server_streaming(sse(&[event])).await;
    let (_, completion) = run_ok(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(
        completion.usage,
        Usage {
            input_tokens: 700,
            output_tokens: 50,
            cache_read_input_tokens: 300,
            cache_creation_input_tokens: 0,
        }
    );
}

#[tokio::test]
async fn cache_writes_are_reported_separately() {
    let mut event = completed(vec![message_item("hi")]);
    event["response"]["usage"] = json!({ "input_tokens": 12000, "output_tokens": 10,
        "input_tokens_details": { "cached_tokens": 4000, "cache_write_tokens": 7000 },
        "output_tokens_details": { "reasoning_tokens": 3 } });
    let server = server_streaming(sse(&[event])).await;
    let (_, completion) = run_ok(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(
        completion.usage,
        Usage {
            input_tokens: 1000,
            output_tokens: 10,
            cache_read_input_tokens: 4000,
            cache_creation_input_tokens: 7000,
        }
    );
}

async fn stop_reason_for(events: &[Value]) -> StopReason {
    let server = server_streaming(sse(events)).await;
    run_ok(&server, request(vec![Message::user_text("hi")]))
        .await
        .1
        .stop_reason
}

#[tokio::test]
async fn every_stop_reason() {
    assert_eq!(
        stop_reason_for(&[completed(vec![message_item("ok")])]).await,
        StopReason::EndTurn
    );
    assert_eq!(
        stop_reason_for(&[completed(vec![function_call_item("c", "ls", "{}")])]).await,
        StopReason::ToolUse
    );
    assert_eq!(
        stop_reason_for(&[
            text_delta("Partial"),
            incomplete("max_output_tokens", vec![message_item("Partial")])
        ])
        .await,
        StopReason::MaxTokens
    );
    // `usage` is null in this event; that must not break anything.
    assert_eq!(
        stop_reason_for(&[incomplete("content_filter", vec![])]).await,
        StopReason::Other("content_filter".to_owned())
    );

    let refusal = json!({ "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
        "content": [{ "type": "refusal", "refusal": "I can't help with that." }] });
    let server = server_streaming(sse(&[
        json!({ "type": "response.refusal.delta", "item_id": "msg_1", "output_index": 0,
                "content_index": 0, "delta": "I can't help with that.", "sequence_number": 1 }),
        completed(vec![refusal]),
    ]))
    .await;
    let (_, completion) = run_ok(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(completion.stop_reason, StopReason::Refusal);
    assert_eq!(completion.message.text(), "I can't help with that.");
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

async fn http_failure(status: u16, headers: &[(&str, &str)], body: &str) -> ProviderError {
    let server = MockServer::start().await;
    let mut response = ResponseTemplate::new(status).set_body_string(body);
    for (name, value) in headers {
        response = response.insert_header(*name, *value);
    }
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    match provider(&server)
        .stream(request(vec![Message::user_text("hi")]))
        .await
    {
        Ok(_) => panic!("HTTP {status} must fail before the stream starts"),
        Err(err) => err,
    }
}

fn api_error_body(message: &str) -> String {
    json!({ "error": { "message": message, "type": "invalid_request_error", "param": null, "code": null } })
        .to_string()
}

#[tokio::test]
async fn http_errors_map_to_provider_errors() {
    assert_eq!(
        http_failure(401, &[], &api_error_body("Invalid key")).await,
        ProviderError::Auth("Invalid key".to_owned())
    );
    assert_eq!(
        http_failure(403, &[], &api_error_body("Country not supported")).await,
        ProviderError::Auth("Country not supported".to_owned())
    );
    assert_eq!(
        http_failure(429, &[("retry-after", "7")], &api_error_body("Slow down")).await,
        ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(7)),
            message: "Slow down".to_owned(),
        }
    );
    assert_eq!(
        http_failure(429, &[], &api_error_body("Quota")).await,
        ProviderError::RateLimited {
            retry_after: None,
            message: "Quota".to_owned(),
        }
    );
    assert_eq!(
        http_failure(503, &[], &api_error_body("Overloaded")).await,
        ProviderError::Overloaded("Overloaded".to_owned())
    );
    assert_eq!(
        http_failure(400, &[], &api_error_body("Bad input")).await,
        ProviderError::InvalidRequest("Bad input".to_owned())
    );
    assert_eq!(
        http_failure(404, &[], &api_error_body("Unknown model")).await,
        ProviderError::InvalidRequest("Unknown model".to_owned())
    );
    assert_eq!(
        http_failure(413, &[], "").await,
        ProviderError::InvalidRequest("Payload Too Large".to_owned())
    );
    assert_eq!(
        http_failure(500, &[], "internal oops").await,
        ProviderError::Api {
            status: 500,
            message: "internal oops".to_owned()
        }
    );
}

#[tokio::test]
async fn the_api_key_never_appears_in_errors() {
    let echoed = api_error_body(&format!("Incorrect API key provided: {API_KEY}"));
    let err = http_failure(401, &[], &echoed).await;
    assert!(!err.to_string().contains(API_KEY), "{err}");
}

#[tokio::test]
async fn connection_failure_is_a_network_error() {
    // Reserve a free local port, then release it so nothing listens there.
    // (A wiremock server cannot be used: dropping one only returns it to a
    // pool, and it keeps listening.)
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let address = listener.local_addr().expect("local address");
    drop(listener);
    let result = OpenAiProvider::new(API_KEY)
        .with_base_url(format!("http://{address}"))
        .stream(request(vec![Message::user_text("hi")]))
        .await;
    assert!(matches!(result, Err(ProviderError::Network(_))));
}

#[tokio::test]
async fn failure_in_the_middle_of_the_stream() {
    let server = server_streaming(sse(&[
        text_delta("Hel"),
        json!({ "type": "response.failed", "sequence_number": 2, "response": {
            "id": "resp_1", "status": "failed", "output": [], "usage": null,
            "error": { "code": "server_error", "message": "The model failed to generate a response." } } }),
        // Nothing after a failure may reach the caller.
        text_delta("lo"),
    ]))
    .await;

    let items = run(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], Ok(StreamEvent::TextDelta("Hel".to_owned())));
    assert!(matches!(items[1], Err(ProviderError::Api { .. })));
}

#[tokio::test]
async fn error_event_in_the_middle_of_the_stream() {
    let server = server_streaming(sse(&[
        text_delta("Hel"),
        json!({ "type": "error", "code": "rate_limit_exceeded", "message": "Too fast", "param": null, "sequence_number": 2 }),
    ]))
    .await;

    let items = run(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(items.len(), 2);
    assert!(matches!(items[1], Err(ProviderError::RateLimited { .. })));
}

#[tokio::test]
async fn truncated_stream_is_a_protocol_error() {
    let server = server_streaming(sse(&[text_delta("Hel"), text_delta("lo")])).await;

    let items = run(&server, request(vec![Message::user_text("hi")])).await;
    assert_eq!(items.len(), 3);
    assert!(matches!(items[2], Err(ProviderError::Protocol(_))));
}

// ---------------------------------------------------------------------------
// Tool statuses and assistant message metadata
// ---------------------------------------------------------------------------

/// A history whose last message answers one call with each tool status.
fn history_with_every_status() -> Vec<Message> {
    let statuses = [
        ToolStatus::Ok,
        ToolStatus::Error,
        ToolStatus::Denied,
        ToolStatus::NotRun,
        ToolStatus::Cancelled,
    ];
    let id = |index: usize| format!("call_{index}");
    vec![
        Message::user_text("do five things"),
        Message {
            role: Role::Assistant,
            content: (0..statuses.len())
                .map(|index| {
                    ContentBlock::ToolUse(ToolUse {
                        id: id(index),
                        name: "read".to_owned(),
                        input: json!({}),
                    })
                })
                .collect(),
        },
        Message {
            role: Role::User,
            content: statuses
                .iter()
                .enumerate()
                .map(|(index, status)| {
                    ContentBlock::ToolResult(ToolResult {
                        tool_use_id: id(index),
                        content: "output".to_owned(),
                        status: *status,
                    })
                })
                .collect(),
        },
    ]
}

#[tokio::test]
async fn tool_statuses_are_marked_in_the_output() {
    let server = server_streaming(sse(&[completed(vec![message_item("ok")])])).await;

    run_ok(&server, request(history_with_every_status())).await;
    let body = last_request_body(&server).await;
    let outputs: Vec<&str> = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].as_str().unwrap())
        .collect();
    assert_eq!(
        outputs,
        [
            "output",
            "[tool call failed]\noutput",
            "[tool call denied]\noutput",
            "[tool call not run]\noutput",
            "[tool call cancelled]\noutput",
        ]
    );

    // The same history gives the same bytes every time.
    run_ok(&server, request(history_with_every_status())).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].body, requests[1].body);
}

#[tokio::test]
async fn assistant_messages_are_replayed_with_their_id_and_phase() {
    // A progress update and a function call, as newer models send them.
    let commentary = json!({ "id": "msg_c", "type": "message", "role": "assistant",
        "status": "completed", "phase": "commentary",
        "content": [
            { "type": "output_text", "text": "Let me look. ", "annotations": [], "logprobs": [] },
            { "type": "output_text", "text": "Reading a.txt.", "annotations": [], "logprobs": [] },
        ] });
    let call = function_call_item("call_1", "read", r#"{"path":"a.txt"}"#);
    let server = server_streaming(sse(&[completed(vec![commentary.clone(), call])])).await;

    let first = request(vec![Message::user_text("what is in a.txt?")]);
    let (_, completion) = run_ok(&server, first.clone()).await;

    // Each text part keeps what is needed to send its item back.
    let meta = |text: &str| ContentBlock::Text {
        text: text.to_owned(),
        meta: Some(ProviderMeta {
            provider: "openai".to_owned(),
            opaque: json!({ "id": "msg_c", "status": "completed", "phase": "commentary",
                            "part_type": "output_text" }),
        }),
    };
    assert_eq!(completion.message.content[0], meta("Let me look. "));
    assert_eq!(completion.message.content[1], meta("Reading a.txt."));

    // The next request sends the item back as one message with its id and
    // phase, both parts in order, then the call and its output.
    let mut second = first;
    second.messages.push(completion.message);
    second.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult(ToolResult {
            tool_use_id: "call_1".to_owned(),
            content: "hello".to_owned(),
            status: ToolStatus::Ok,
        })],
    });
    run_ok(&server, second).await;
    let body = last_request_body(&server).await;
    assert_eq!(
        body["input"][1],
        json!({ "type": "message", "role": "assistant", "id": "msg_c",
                "status": "completed", "phase": "commentary",
                "content": [
                    { "type": "output_text", "text": "Let me look. ", "annotations": [] },
                    { "type": "output_text", "text": "Reading a.txt.", "annotations": [] },
                ] })
    );
    assert_eq!(body["input"][2]["type"], "function_call");
    assert_eq!(body["input"][3]["type"], "function_call_output");
    assert_eq!(body["input"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn assistant_text_without_this_providers_metadata_is_sent_as_plain_text() {
    let server = server_streaming(sse(&[completed(vec![message_item("ok")])])).await;
    let foreign = ContentBlock::Text {
        text: "From Anthropic.".to_owned(),
        meta: Some(ProviderMeta {
            provider: "anthropic".to_owned(),
            opaque: json!({ "id": "msg_should_not_appear" }),
        }),
    };
    let req = request(vec![
        Message::user_text("one"),
        Message {
            role: Role::Assistant,
            content: vec![foreign],
        },
        Message::user_text("two"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text("Saved before metadata existed.")],
        },
        Message::user_text("three"),
    ]);

    run_ok(&server, req).await;
    let body = last_request_body(&server).await;
    assert_eq!(
        body["input"][1],
        json!({ "type": "message", "role": "assistant", "content": "From Anthropic." })
    );
    assert_eq!(
        body["input"][3],
        json!({ "type": "message", "role": "assistant",
                "content": "Saved before metadata existed." })
    );
}

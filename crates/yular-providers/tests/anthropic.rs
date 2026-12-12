//! Tests of the Anthropic provider against a local fake server.
//!
//! Each test serves a canned server-sent-event body, shaped like the ones in
//! Anthropic's streaming documentation, and checks what the provider makes of
//! it. No real API is contacted.

use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use yular_protocol::{
    ContentBlock, Message, ProviderMeta, Reasoning, Role, StopReason, ToolResult, ToolSpec,
    ToolStatus, ToolUse, Usage,
};
use yular_providers::{
    AnthropicProvider, Completion, Provider, ProviderError, Request, StreamEvent,
};

const API_KEY: &str = "test-key-do-not-leak";

// ----- Helpers ---------------------------------------------------------------

/// Renders events as a server-sent-event body, naming each event after the
/// `type` in its data, as the API does.
fn sse_body(events: &[Value]) -> String {
    let mut body = String::new();
    for event in events {
        let name = event["type"].as_str().unwrap_or("unknown");
        body.push_str(&format!("event: {name}\ndata: {event}\n\n"));
    }
    body
}

fn sse_response(events: &[Value]) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(sse_body(events))
}

fn message_start(usage: Value) -> Value {
    json!({
        "type": "message_start",
        "message": {
            "id": "msg_test", "type": "message", "role": "assistant", "content": [],
            "model": "claude-opus-5-5", "stop_reason": null, "stop_sequence": null,
            "usage": usage,
        }
    })
}

fn default_start() -> Value {
    message_start(json!({ "input_tokens": 25, "output_tokens": 1 }))
}

fn block_start(index: u64, block: Value) -> Value {
    json!({ "type": "content_block_start", "index": index, "content_block": block })
}

fn text_start(index: u64) -> Value {
    block_start(index, json!({ "type": "text", "text": "" }))
}

fn tool_start(index: u64, id: &str, name: &str) -> Value {
    block_start(
        index,
        json!({ "type": "tool_use", "id": id, "name": name, "input": {} }),
    )
}

fn delta(index: u64, delta: Value) -> Value {
    json!({ "type": "content_block_delta", "index": index, "delta": delta })
}

fn text_delta(index: u64, text: &str) -> Value {
    delta(index, json!({ "type": "text_delta", "text": text }))
}

fn json_delta(index: u64, partial: &str) -> Value {
    delta(
        index,
        json!({ "type": "input_json_delta", "partial_json": partial }),
    )
}

fn block_stop(index: u64) -> Value {
    json!({ "type": "content_block_stop", "index": index })
}

fn message_delta(stop_reason: &str, usage: Value) -> Value {
    json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason, "stop_sequence": null },
        "usage": usage,
    })
}

fn message_stop() -> Value {
    json!({ "type": "message_stop" })
}

fn ping() -> Value {
    json!({ "type": "ping" })
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        system: None,
        messages,
        tools: Vec::new(),
        max_output_tokens: 4096,
    }
}

fn simple_request() -> Request {
    request(vec![Message::user_text("Hello")])
}

/// Starts a fake server that answers every Messages request with `response`.
async fn server_answering(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

fn provider_for(server: &MockServer) -> AnthropicProvider {
    AnthropicProvider::new(API_KEY).with_base_url(server.uri())
}

/// Runs one call and collects every item of the stream.
async fn collect(server: &MockServer, request: Request) -> Vec<Result<StreamEvent, ProviderError>> {
    let stream = provider_for(server)
        .stream(request)
        .await
        .expect("the request should be accepted");
    stream.collect().await
}

/// Runs one call that must succeed; returns the deltas and the completion.
async fn complete(server: &MockServer, request: Request) -> (Vec<StreamEvent>, Completion) {
    let mut items = collect(server, request).await;
    let last = items.pop().expect("the stream should not be empty");
    let Ok(StreamEvent::Completed(completion)) = last else {
        panic!("the last item should be Completed, got {last:?}");
    };
    let deltas: Vec<StreamEvent> = items
        .into_iter()
        .map(|item| item.expect("no error expected"))
        .collect();
    assert!(
        !deltas
            .iter()
            .any(|event| matches!(event, StreamEvent::Completed(_))),
        "Completed must appear exactly once"
    );
    (deltas, completion)
}

/// Runs a call whose response starts fine and returns the stream's items.
async fn stream_of(events: &[Value]) -> Vec<Result<StreamEvent, ProviderError>> {
    let server = server_answering(sse_response(events)).await;
    collect(&server, simple_request()).await
}

/// The JSON body of the `n`th request the server received.
async fn received_body(server: &MockServer, n: usize) -> Value {
    let requests = server
        .received_requests()
        .await
        .expect("request recording is on");
    serde_json::from_slice(&requests[n].body).expect("the body is JSON")
}

/// Runs a call that must fail before the stream starts.
async fn start_error(response: ResponseTemplate) -> ProviderError {
    let server = server_answering(response).await;
    match provider_for(&server).stream(simple_request()).await {
        Ok(_) => panic!("the call should have failed"),
        Err(error) => error,
    }
}

fn text_of(deltas: &[StreamEvent]) -> String {
    deltas
        .iter()
        .filter_map(|event| match event {
            StreamEvent::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

// ----- Successful responses --------------------------------------------------

#[tokio::test]
async fn text_response_streams_deltas_and_completes_once() {
    let server = server_answering(sse_response(&[
        default_start(),
        text_start(0),
        ping(),
        text_delta(0, "Hello"),
        text_delta(0, ", "),
        text_delta(0, "world!"),
        block_stop(0),
        message_delta("end_turn", json!({ "output_tokens": 15 })),
        message_stop(),
    ]))
    .await;

    let (deltas, completion) = complete(&server, simple_request()).await;

    assert_eq!(
        deltas,
        vec![
            StreamEvent::TextDelta("Hello".into()),
            StreamEvent::TextDelta(", ".into()),
            StreamEvent::TextDelta("world!".into()),
        ]
    );
    assert_eq!(text_of(&deltas), completion.message.text());
    assert_eq!(completion.message.role, Role::Assistant);
    assert_eq!(
        completion.message.content,
        vec![ContentBlock::text("Hello, world!")]
    );
    assert_eq!(completion.stop_reason, StopReason::EndTurn);
    assert_eq!(
        completion.usage,
        Usage {
            input_tokens: 25,
            output_tokens: 15,
            ..Usage::default()
        }
    );
}

#[tokio::test]
async fn tool_call_json_split_across_deltas_is_parsed() {
    let server = server_answering(sse_response(&[
        default_start(),
        text_start(0),
        text_delta(0, "Let me check."),
        block_stop(0),
        tool_start(1, "toolu_01", "get_weather"),
        json_delta(1, ""),
        json_delta(1, "{\"locat"),
        json_delta(1, "ion\": \"San Fra"),
        json_delta(1, "ncisco, CA\", \"unit\": \"f"),
        json_delta(1, "ahrenheit\"}"),
        block_stop(1),
        message_delta("tool_use", json!({ "output_tokens": 89 })),
        message_stop(),
    ]))
    .await;

    let (_, completion) = complete(&server, simple_request()).await;

    assert_eq!(completion.stop_reason, StopReason::ToolUse);
    assert_eq!(
        completion.message.content,
        vec![
            ContentBlock::text("Let me check."),
            ContentBlock::ToolUse(ToolUse {
                id: "toolu_01".into(),
                name: "get_weather".into(),
                input: json!({ "location": "San Francisco, CA", "unit": "fahrenheit" }),
            }),
        ]
    );
}

#[tokio::test]
async fn two_tool_calls_keep_their_order_and_inputs() {
    let server = server_answering(sse_response(&[
        default_start(),
        tool_start(0, "toolu_a", "read"),
        json_delta(0, "{\"path\":"),
        json_delta(0, "\"a.txt\"}"),
        block_stop(0),
        tool_start(1, "toolu_b", "read"),
        json_delta(1, "{\"path\":\"b.txt\"}"),
        block_stop(1),
        message_delta("tool_use", json!({ "output_tokens": 30 })),
        message_stop(),
    ]))
    .await;

    let (_, completion) = complete(&server, simple_request()).await;

    let calls: Vec<&ToolUse> = completion.message.tool_uses().collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        (calls[0].id.as_str(), &calls[0].input),
        ("toolu_a", &json!({ "path": "a.txt" }))
    );
    assert_eq!(
        (calls[1].id.as_str(), &calls[1].input),
        ("toolu_b", &json!({ "path": "b.txt" }))
    );
}

#[tokio::test]
async fn tool_call_without_arguments_gets_an_empty_object() {
    let server = server_answering(sse_response(&[
        default_start(),
        tool_start(0, "toolu_1", "list_files"),
        block_stop(0),
        message_delta("tool_use", json!({ "output_tokens": 10 })),
        message_stop(),
    ]))
    .await;

    let (_, completion) = complete(&server, simple_request()).await;

    assert_eq!(
        completion.message.content,
        vec![ContentBlock::ToolUse(ToolUse {
            id: "toolu_1".into(),
            name: "list_files".into(),
            input: json!({}),
        })]
    );
}

#[tokio::test]
async fn invalid_tool_json_is_a_protocol_error() {
    let items = stream_of(&[
        default_start(),
        tool_start(0, "toolu_1", "read"),
        json_delta(0, "{\"path\": "),
        block_stop(0),
        message_delta("tool_use", json!({ "output_tokens": 10 })),
        message_stop(),
    ])
    .await;

    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(ProviderError::Protocol(_))));
}

#[tokio::test]
async fn thinking_blocks_round_trip_unchanged() {
    let signature = "EqQBCgIYAhIM1gbcDa9GJwZA2b3hGgxBdjrkzLoky3dl1pkiMOYds";
    let redacted_data = "EmwKAhgBEgy3va3pzix/LafPsn4aDFIT2Xlxh0L5L8rLVyIwxtE3rAFBa8cr";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(&[
            default_start(),
            block_start(
                0,
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
            ),
            delta(
                0,
                json!({ "type": "thinking_delta", "thinking": "I need the GCD. " }),
            ),
            delta(
                0,
                json!({ "type": "thinking_delta", "thinking": "1071 = 2 × 462 + 147" }),
            ),
            delta(
                0,
                json!({ "type": "signature_delta", "signature": signature }),
            ),
            block_stop(0),
            block_start(
                1,
                json!({ "type": "redacted_thinking", "data": redacted_data }),
            ),
            block_stop(1),
            text_start(2),
            text_delta(2, "The GCD is 21."),
            block_stop(2),
            message_delta("end_turn", json!({ "output_tokens": 120 })),
            message_stop(),
        ]))
        .mount(&server)
        .await;

    let (deltas, completion) = complete(&server, simple_request()).await;

    assert_eq!(
        deltas,
        vec![
            StreamEvent::ReasoningDelta("I need the GCD. ".into()),
            StreamEvent::ReasoningDelta("1071 = 2 × 462 + 147".into()),
            StreamEvent::TextDelta("The GCD is 21.".into()),
        ]
    );
    let expected_thinking = json!({
        "type": "thinking",
        "thinking": "I need the GCD. 1071 = 2 × 462 + 147",
        "signature": signature,
    });
    let expected_redacted = json!({ "type": "redacted_thinking", "data": redacted_data });
    assert_eq!(
        completion.message.content,
        vec![
            ContentBlock::Reasoning(Reasoning {
                provider: "anthropic".into(),
                text: "I need the GCD. 1071 = 2 × 462 + 147".into(),
                opaque: expected_thinking.clone(),
            }),
            ContentBlock::Reasoning(Reasoning {
                provider: "anthropic".into(),
                text: String::new(),
                opaque: expected_redacted.clone(),
            }),
            ContentBlock::text("The GCD is 21."),
        ]
    );

    // Send the answer back as history and check what goes over the wire.
    let follow_up = request(vec![
        Message::user_text("Hello"),
        completion.message,
        Message::user_text("Thanks"),
    ]);
    complete(&server, follow_up).await;

    let body = received_body(&server, 1).await;
    assert_eq!(
        body["messages"][1],
        json!({
            "role": "assistant",
            "content": [
                expected_thinking,
                expected_redacted,
                { "type": "text", "text": "The GCD is 21." },
            ],
        })
    );
}

#[tokio::test]
async fn hidden_thinking_produces_no_reasoning_deltas() {
    // With the default `display: "omitted"` the API streams an empty
    // thinking delta; that must not reach the user as an empty event.
    let server = server_answering(sse_response(&[
        default_start(),
        block_start(
            0,
            json!({ "type": "thinking", "thinking": "", "signature": "" }),
        ),
        delta(0, json!({ "type": "thinking_delta", "thinking": "" })),
        delta(0, json!({ "type": "signature_delta", "signature": "sig" })),
        block_stop(0),
        text_start(1),
        text_delta(1, "Hi"),
        block_stop(1),
        message_delta("end_turn", json!({ "output_tokens": 5 })),
        message_stop(),
    ]))
    .await;

    let (deltas, completion) = complete(&server, simple_request()).await;

    assert_eq!(deltas, vec![StreamEvent::TextDelta("Hi".into())]);
    let ContentBlock::Reasoning(reasoning) = &completion.message.content[0] else {
        panic!("the first block should be reasoning");
    };
    assert_eq!(
        reasoning.opaque,
        json!({ "type": "thinking", "thinking": "", "signature": "sig" })
    );
}

// ----- Request translation ---------------------------------------------------

#[tokio::test]
async fn request_has_the_right_headers_and_omits_empty_fields() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", API_KEY))
        .and(header("anthropic-version", "2026-10-21"))
        .and(header("content-type", "application/json"))
        .respond_with(sse_response(&[
            default_start(),
            message_delta("end_turn", json!({ "output_tokens": 1 })),
            message_stop(),
        ]))
        .expect(1)
        .mount(&server)
        .await;

    complete(&server, simple_request()).await;

    let body = received_body(&server, 0).await;
    assert_eq!(
        body,
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 4096,
            "stream": true,
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "Hello", "cache_control": { "type": "ephemeral" } }
            ] }],
        })
    );
}

#[tokio::test]
async fn history_with_tools_and_foreign_reasoning_is_translated() {
    let server = server_answering(sse_response(&[
        default_start(),
        message_delta("end_turn", json!({ "output_tokens": 1 })),
        message_stop(),
    ]))
    .await;

    let schema = json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
        "required": ["path"],
    });
    let mut history = request(vec![
        Message::user_text("Read two files"),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Reasoning(Reasoning {
                    provider: "openai".into(),
                    text: "planning".into(),
                    opaque: json!({ "type": "reasoning", "encrypted_content": "abc" }),
                }),
                ContentBlock::text("Reading."),
                ContentBlock::ToolUse(ToolUse {
                    id: "toolu_a".into(),
                    name: "read".into(),
                    input: json!({ "path": "a.txt" }),
                }),
                ContentBlock::ToolUse(ToolUse {
                    id: "toolu_b".into(),
                    name: "read".into(),
                    input: json!({ "path": "b.txt" }),
                }),
            ],
        },
        Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "toolu_a".into(),
                    content: "contents of a".into(),
                    status: ToolStatus::Ok,
                }),
                ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "toolu_b".into(),
                    content: "no such file".into(),
                    status: ToolStatus::Error,
                }),
            ],
        },
    ]);
    history.system = Some("You are terse.".into());
    history.tools = vec![ToolSpec {
        name: "read".into(),
        description: "Read a file".into(),
        input_schema: schema.clone(),
    }];

    complete(&server, history).await;

    let body = received_body(&server, 0).await;
    // The system prompt is sent as a block so that it can end the cached
    // prefix (tools, then system).
    assert_eq!(
        body["system"],
        json!([{ "type": "text", "text": "You are terse.", "cache_control": { "type": "ephemeral" } }])
    );
    assert_eq!(
        body["tools"],
        json!([{ "name": "read", "description": "Read a file", "input_schema": schema }])
    );
    assert_eq!(
        body["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "Read two files" }] },
            { "role": "assistant", "content": [
                { "type": "text", "text": "Reading." },
                { "type": "tool_use", "id": "toolu_a", "name": "read", "input": { "path": "a.txt" } },
                { "type": "tool_use", "id": "toolu_b", "name": "read", "input": { "path": "b.txt" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_a", "content": "contents of a", "is_error": false },
                { "type": "tool_result", "tool_use_id": "toolu_b", "content": "no such file", "is_error": true,
                  "cache_control": { "type": "ephemeral" } },
            ] },
        ])
    );
}

// ----- Usage and stop reasons ------------------------------------------------

#[tokio::test]
async fn usage_combines_start_and_end_including_cache_counts() {
    let server = server_answering(sse_response(&[
        message_start(json!({
            "input_tokens": 50,
            "cache_creation_input_tokens": 2000,
            "cache_read_input_tokens": 3000,
            "output_tokens": 1,
        })),
        text_start(0),
        text_delta(0, "ok"),
        block_stop(0),
        // `message_delta` counts are cumulative; null fields keep the value
        // from `message_start`.
        message_delta(
            "end_turn",
            json!({ "output_tokens": 42, "input_tokens": null, "cache_read_input_tokens": 3000 }),
        ),
        message_stop(),
    ]))
    .await;

    let (_, completion) = complete(&server, simple_request()).await;

    assert_eq!(
        completion.usage,
        Usage {
            input_tokens: 50,
            output_tokens: 42,
            cache_read_input_tokens: 3000,
            cache_creation_input_tokens: 2000,
        }
    );
}

#[tokio::test]
async fn every_stop_reason_is_mapped() {
    let cases = [
        ("end_turn", StopReason::EndTurn),
        ("tool_use", StopReason::ToolUse),
        ("max_tokens", StopReason::MaxTokens),
        ("refusal", StopReason::Refusal),
        ("stop_sequence", StopReason::Other("stop_sequence".into())),
        ("pause_turn", StopReason::Other("pause_turn".into())),
        (
            "model_context_window_exceeded",
            StopReason::Other("model_context_window_exceeded".into()),
        ),
        (
            "brand_new_reason",
            StopReason::Other("brand_new_reason".into()),
        ),
    ];
    for (wire_name, expected) in cases {
        let server = server_answering(sse_response(&[
            default_start(),
            message_delta(wire_name, json!({ "output_tokens": 1 })),
            message_stop(),
        ]))
        .await;
        let (_, completion) = complete(&server, simple_request()).await;
        assert_eq!(completion.stop_reason, expected, "for {wire_name}");
    }
}

// ----- Forward compatibility -------------------------------------------------

#[tokio::test]
async fn unknown_events_and_block_types_are_ignored() {
    let server = server_answering(sse_response(&[
        default_start(),
        json!({ "type": "brand_new_event", "whatever": { "nested": true } }),
        block_start(
            0,
            json!({ "type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {} }),
        ),
        json_delta(0, "{\"query\": \"rust\"}"),
        block_stop(0),
        text_start(1),
        text_delta(1, "Found it."),
        delta(
            1,
            json!({ "type": "citations_delta", "citation": { "type": "char_location" } }),
        ),
        block_stop(1),
        message_delta("end_turn", json!({ "output_tokens": 9 })),
        message_stop(),
    ]))
    .await;

    let (deltas, completion) = complete(&server, simple_request()).await;

    assert_eq!(deltas, vec![StreamEvent::TextDelta("Found it.".into())]);
    assert_eq!(
        completion.message.content,
        vec![ContentBlock::text("Found it.")]
    );
}

// ----- Errors ----------------------------------------------------------------

fn error_response(status: u16, error_type: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "type": "error",
        "error": { "type": error_type, "message": message },
        "request_id": "req_test",
    }))
}

#[tokio::test]
async fn http_errors_map_to_provider_errors() {
    let cases = [
        (
            400,
            "invalid_request_error",
            ProviderError::InvalidRequest("bad".into()),
        ),
        (
            401,
            "authentication_error",
            ProviderError::Auth("bad".into()),
        ),
        (403, "permission_error", ProviderError::Auth("bad".into())),
        (
            404,
            "not_found_error",
            ProviderError::InvalidRequest("bad".into()),
        ),
        (
            413,
            "request_too_large",
            ProviderError::InvalidRequest("bad".into()),
        ),
        (
            429,
            "rate_limit_error",
            ProviderError::RateLimited {
                retry_after: None,
                message: "bad".into(),
            },
        ),
        (
            402,
            "billing_error",
            ProviderError::Api {
                status: 402,
                message: "bad".into(),
            },
        ),
        (
            500,
            "api_error",
            ProviderError::Api {
                status: 500,
                message: "bad".into(),
            },
        ),
        (
            503,
            "overloaded_error",
            ProviderError::Overloaded("bad".into()),
        ),
        (
            529,
            "overloaded_error",
            ProviderError::Overloaded("bad".into()),
        ),
    ];
    for (status, error_type, expected) in cases {
        let error = start_error(error_response(status, error_type, "bad")).await;
        assert_eq!(error, expected, "for HTTP {status}");
    }
}

#[tokio::test]
async fn rate_limit_reads_retry_after() {
    let error = start_error(
        error_response(429, "rate_limit_error", "slow down").insert_header("retry-after", "17"),
    )
    .await;
    assert_eq!(
        error,
        ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(17)),
            message: "slow down".into(),
        }
    );
}

#[tokio::test]
async fn non_json_error_body_is_used_as_message() {
    let error = start_error(ResponseTemplate::new(502).set_body_string("upstream gone")).await;
    assert_eq!(
        error,
        ProviderError::Api {
            status: 502,
            message: "upstream gone".into(),
        }
    );
}

#[tokio::test]
async fn errors_never_contain_the_api_key() {
    let error = start_error(error_response(
        401,
        "authentication_error",
        "invalid x-api-key",
    ))
    .await;
    assert!(!error.to_string().contains(API_KEY));
    // Even when a proxy echoes the key back in its error body.
    let echoed = start_error(error_response(
        401,
        "authentication_error",
        &format!("invalid x-api-key: {API_KEY}"),
    ))
    .await;
    assert!(!echoed.to_string().contains(API_KEY), "{echoed}");
    let provider = AnthropicProvider::new(API_KEY);
    assert!(!format!("{provider:?}").contains(API_KEY));
}

#[tokio::test]
async fn connection_failure_is_a_network_error() {
    // Ask the OS for a free port, then close it again so that nothing
    // listens there. (A dropped `MockServer` would not do: wiremock keeps
    // its servers running in a pool for reuse.)
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free local port");
    let uri = format!("http://{}", listener.local_addr().expect("a bound address"));
    drop(listener);

    let result = AnthropicProvider::new(API_KEY)
        .with_base_url(uri)
        .stream(simple_request())
        .await;
    match result {
        Err(ProviderError::Network(message)) => assert!(!message.contains(API_KEY)),
        Err(other) => panic!("expected a network error, got {other:?}"),
        Ok(_) => panic!("expected a network error, got a stream"),
    }
}

#[tokio::test]
async fn error_event_mid_stream_ends_the_stream() {
    let items = stream_of(&[
        default_start(),
        text_start(0),
        text_delta(0, "Hel"),
        json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }),
        // Anything after the error must not be delivered.
        text_delta(0, "lo"),
        block_stop(0),
        message_delta("end_turn", json!({ "output_tokens": 3 })),
        message_stop(),
    ])
    .await;

    assert_eq!(
        items,
        vec![
            Ok(StreamEvent::TextDelta("Hel".into())),
            Err(ProviderError::Overloaded("Overloaded".into())),
        ]
    );
}

#[tokio::test]
async fn truncated_stream_is_a_protocol_error() {
    let items = stream_of(&[default_start(), text_start(0), text_delta(0, "Hel")]).await;

    assert_eq!(items.len(), 2);
    assert_eq!(items[0], Ok(StreamEvent::TextDelta("Hel".into())));
    assert!(matches!(items[1], Err(ProviderError::Protocol(_))));
}

#[tokio::test]
async fn stream_without_message_stop_is_a_protocol_error() {
    let items = stream_of(&[
        default_start(),
        message_delta("end_turn", json!({ "output_tokens": 1 })),
    ])
    .await;

    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(ProviderError::Protocol(_))));
}

#[test]
fn identity_is_stable() {
    let provider = AnthropicProvider::new(API_KEY);
    assert_eq!(provider.id(), "anthropic");
    assert_eq!(provider.default_model(), "claude-opus-5-5");
}

// ----- Tool statuses and text metadata ---------------------------------------

/// Every tool status, in a fixed order, with the id its call gets.
const STATUSES: [(ToolStatus, &str); 5] = [
    (ToolStatus::Ok, "toolu_ok"),
    (ToolStatus::Error, "toolu_error"),
    (ToolStatus::Denied, "toolu_denied"),
    (ToolStatus::NotRun, "toolu_not_run"),
    (ToolStatus::Cancelled, "toolu_cancelled"),
];

#[tokio::test]
async fn tool_statuses_become_the_error_flag_and_text_metadata_is_ignored() {
    let server = server_answering(sse_response(&[
        default_start(),
        message_delta("end_turn", json!({ "output_tokens": 1 })),
        message_stop(),
    ]))
    .await;
    let tool_uses: Vec<ContentBlock> = STATUSES
        .iter()
        .map(|(_, id)| {
            ContentBlock::ToolUse(ToolUse {
                id: (*id).into(),
                name: "read".into(),
                input: json!({}),
            })
        })
        .collect();
    let results = STATUSES
        .iter()
        .map(|(status, id)| {
            ContentBlock::ToolResult(ToolResult {
                tool_use_id: (*id).into(),
                content: "output".into(),
                status: *status,
            })
        })
        .collect();
    // Text from the OpenAI provider, with its metadata, as it would be after
    // switching providers mid-conversation.
    let openai_text = ContentBlock::Text {
        text: "Earlier answer.".into(),
        meta: Some(ProviderMeta {
            provider: "openai".into(),
            opaque: json!({ "id": "msg_1", "phase": "final_answer" }),
        }),
    };
    let history = request(vec![
        Message::user_text("Read everything"),
        Message {
            role: Role::Assistant,
            content: std::iter::once(openai_text).chain(tool_uses).collect(),
        },
        Message {
            role: Role::User,
            content: results,
        },
    ]);

    complete(&server, history).await;

    let body = received_body(&server, 0).await;
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({ "type": "text", "text": "Earlier answer." })
    );
    let flags: Vec<Value> = body["messages"][2]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["is_error"].clone())
        .collect();
    assert_eq!(flags, [false, true, true, true, true]);
    // The content is sent unchanged: Anthropic has a flag for errors, so no
    // marker is needed.
    assert!(
        body["messages"][2]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block["content"] == "output")
    );
}

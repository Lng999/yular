//! Both providers report a conversation that does not fit in the model's
//! context window as the same error, however it arrives: as an HTTP error,
//! as an error inside the stream, or (Anthropic) as a stop reason. Other
//! rejected requests, even ones that sound alike, stay `InvalidRequest`. No
//! real API is contacted.

use std::sync::Arc;

use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};
use yular_protocol::Message;
use yular_providers::{AnthropicProvider, OpenAiProvider, Provider, ProviderError, Request};

fn request() -> Request {
    Request {
        model: "test-model".into(),
        system: None,
        messages: vec![Message::user_text("hello")],
        tools: Vec::new(),
        max_output_tokens: 16,
    }
}

/// The provider `which` ("anthropic" or "openai"), pointed at a server that
/// answers every request with `response`.
async fn serve(which: &str, response: ResponseTemplate) -> (MockServer, Arc<dyn Provider>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    let provider: Arc<dyn Provider> = match which {
        "anthropic" => Arc::new(AnthropicProvider::new("test-key").with_base_url(server.uri())),
        _ => Arc::new(OpenAiProvider::new("test-key").with_base_url(server.uri())),
    };
    (server, provider)
}

/// The error a call ends with, whether it arrives before or inside the
/// stream.
async fn failure(which: &str, response: ResponseTemplate) -> ProviderError {
    let (_server, provider) = serve(which, response).await;
    match provider.stream(request()).await {
        Err(error) => error,
        Ok(mut stream) => loop {
            match stream.next().await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
                None => panic!("{which}: the stream ended without an error"),
            }
        },
    }
}

fn sse(events: &[Value]) -> ResponseTemplate {
    let mut body = String::new();
    for event in events {
        let name = event["type"].as_str().unwrap();
        body.push_str(&format!("event: {name}\ndata: {event}\n\n"));
    }
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

fn anthropic_error(status: u16, kind: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "type": "error",
        "error": {"type": kind, "message": message},
        "request_id": "req_test",
    }))
}

fn openai_error(status: u16, code: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "param": "input",
            "code": code,
        }
    }))
}

fn assert_overflow(error: &ProviderError, case: &str) {
    assert!(
        matches!(error, ProviderError::ContextOverflow(_)),
        "{case}: {error:?}"
    );
    assert!(!error.is_retryable(), "{case}");
}

#[tokio::test]
async fn an_anthropic_prompt_that_is_too_long_is_a_context_overflow() {
    for message in [
        "prompt is too long: 215000 tokens > 200000 maximum",
        "input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000, \
         decrease input length or `max_tokens` and try again",
    ] {
        let error = failure(
            "anthropic",
            anthropic_error(400, "invalid_request_error", message),
        )
        .await;
        assert_overflow(&error, message);
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[tokio::test]
async fn an_anthropic_overflow_inside_the_stream_is_a_context_overflow() {
    let error = failure(
        "anthropic",
        sse(&[json!({"type": "error", "error": {
            "type": "invalid_request_error",
            "message": "prompt is too long: 215000 tokens > 200000 maximum",
        }})]),
    )
    .await;
    assert_overflow(&error, "stream error");
}

#[tokio::test]
async fn an_anthropic_answer_that_fills_the_window_is_a_context_overflow() {
    let error = failure(
        "anthropic",
        sse(&[
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "content": [],
                "model": "test-model", "stop_reason": null,
                "usage": {"input_tokens": 199990, "output_tokens": 1},
            }}),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "Half an ans"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta",
                   "delta": {"stop_reason": "model_context_window_exceeded"},
                   "usage": {"output_tokens": 10}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;
    assert_overflow(&error, "stop reason");
}

#[tokio::test]
async fn an_openai_context_length_error_is_a_context_overflow_however_it_arrives() {
    let message = "Your input exceeds the context window of this model. \
                   Please adjust your input and try again.";
    let http = failure(
        "openai",
        openai_error(400, "context_length_exceeded", message),
    )
    .await;
    assert_overflow(&http, "HTTP 400");
    assert!(http.to_string().contains(message), "{http}");

    let stream = failure(
        "openai",
        sse(&[json!({"type": "error", "code": "context_length_exceeded", "message": message})]),
    )
    .await;
    assert_overflow(&stream, "stream error");

    let failed = failure(
        "openai",
        sse(&[json!({"type": "response.failed", "response": {
            "id": "resp_1", "object": "response", "status": "failed",
            "error": {"code": "context_length_exceeded", "message": message},
        }})]),
    )
    .await;
    assert_overflow(&failed, "response.failed");
}

#[tokio::test]
async fn other_rejected_requests_are_not_a_context_overflow() {
    let anthropic = [
        "messages: roles must alternate between \"user\" and \"assistant\"",
        "max_tokens: 64000 > 32000, which is the maximum allowed number of output tokens",
        "messages.0.content.0.text: text is too long",
    ];
    for message in anthropic {
        let error = failure(
            "anthropic",
            anthropic_error(400, "invalid_request_error", message),
        )
        .await;
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "{message}: {error:?}"
        );
    }
    // The body size limit is about bytes, not the context window.
    let error = failure(
        "anthropic",
        anthropic_error(413, "request_too_large", "Request exceeds the maximum size"),
    )
    .await;
    assert!(
        matches!(error, ProviderError::InvalidRequest(_)),
        "{error:?}"
    );

    // OpenAI is told apart by the error code alone, even when the message
    // talks about the context.
    for (code, message) in [
        ("invalid_value", "the context window option is not valid"),
        ("string_above_max_length", "the input is too long"),
    ] {
        let error = failure("openai", openai_error(400, code, message)).await;
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "{code}: {error:?}"
        );
    }
    let error = failure(
        "openai",
        sse(&[json!({"type": "error", "code": "invalid_prompt", "message": "too long"})]),
    )
    .await;
    assert!(
        matches!(error, ProviderError::InvalidRequest(_)),
        "{error:?}"
    );
}

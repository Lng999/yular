//! Both providers agree on which failures are worth retrying, whatever
//! variant each of them sorts a status into. No real API is contacted.

use std::sync::Arc;
use std::time::Duration;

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

/// Both providers, each pointed at a server that answers every request with
/// `response`.
async fn serve_both(response: ResponseTemplate) -> (MockServer, Vec<Arc<dyn Provider>>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    let providers: Vec<Arc<dyn Provider>> = vec![
        Arc::new(AnthropicProvider::new("test-key").with_base_url(server.uri())),
        Arc::new(OpenAiProvider::new("test-key").with_base_url(server.uri())),
    ];
    (server, providers)
}

/// The error a call ends with, whether it arrives before or inside the
/// stream.
async fn failure(provider: &dyn Provider) -> ProviderError {
    match provider.stream(request()).await {
        Err(error) => error,
        Ok(mut stream) => loop {
            match stream.next().await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
                None => panic!("{}: the stream ended without an error", provider.id()),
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

#[tokio::test]
async fn temporary_server_statuses_are_retryable_for_every_provider() {
    for status in [500, 502, 503, 504, 529] {
        let (_server, providers) = serve_both(ResponseTemplate::new(status)).await;
        for provider in &providers {
            let error = failure(provider.as_ref()).await;
            assert!(
                error.is_retryable(),
                "{} {status}: {error:?}",
                provider.id()
            );
        }
    }
}

#[tokio::test]
async fn request_and_credential_errors_are_not_retryable_for_any_provider() {
    for status in [400, 401, 403, 404, 413, 418, 422] {
        let (_server, providers) = serve_both(ResponseTemplate::new(status)).await;
        for provider in &providers {
            let error = failure(provider.as_ref()).await;
            assert!(
                !error.is_retryable(),
                "{} {status}: {error:?}",
                provider.id()
            );
        }
    }
}

#[tokio::test]
async fn a_rate_limit_is_retryable_and_keeps_the_requested_delay() {
    let response = ResponseTemplate::new(429).insert_header("retry-after", "7");
    let (_server, providers) = serve_both(response).await;
    for provider in &providers {
        let error = failure(provider.as_ref()).await;
        assert!(error.is_retryable(), "{}: {error:?}", provider.id());
        assert_eq!(
            error.retry_after(),
            Some(Duration::from_secs(7)),
            "{}",
            provider.id()
        );
    }
}

#[tokio::test]
async fn server_errors_inside_a_stream_are_retryable_for_every_provider() {
    let anthropic = [
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        json!({"type": "error", "error": {"type": "api_error", "message": "Internal"}}),
    ];
    for event in anthropic {
        let (_server, providers) = serve_both(sse(&[event])).await;
        let error = failure(providers[0].as_ref()).await;
        assert!(error.is_retryable(), "{error:?}");
    }
    let openai = [
        json!({"type": "error", "code": "server_error", "message": "boom"}),
        json!({"type": "error", "code": "server_is_overloaded", "message": "busy"}),
        json!({"type": "response.failed", "response": {
            "id": "resp_1", "object": "response", "status": "failed",
            "error": {"code": "server_error", "message": "The model failed."}}}),
    ];
    for event in openai {
        let (_server, providers) = serve_both(sse(&[event])).await;
        let error = failure(providers[1].as_ref()).await;
        assert!(error.is_retryable(), "{error:?}");
    }
    // A rejected request reported inside the stream stays final.
    let (_server, providers) = serve_both(sse(&[json!(
        {"type": "error", "error": {"type": "invalid_request_error", "message": "too long"}}
    )]))
    .await;
    assert!(!failure(providers[0].as_ref()).await.is_retryable());
    let (_server, providers) = serve_both(sse(&[json!(
        {"type": "error", "code": "context_length_exceeded", "message": "too long"}
    )]))
    .await;
    assert!(!failure(providers[1].as_ref()).await.is_retryable());
}

#[test]
fn only_temporary_variants_are_retryable() {
    let retryable = [
        ProviderError::RateLimited {
            retry_after: None,
            message: String::new(),
        },
        ProviderError::Overloaded(String::new()),
        ProviderError::Network(String::new()),
    ];
    let final_errors = [
        ProviderError::Auth(String::new()),
        ProviderError::InvalidRequest(String::new()),
        ProviderError::Protocol(String::new()),
        ProviderError::Api {
            status: 501,
            message: String::new(),
        },
        // An unknown error type inside a 200 stream.
        ProviderError::Api {
            status: 200,
            message: String::new(),
        },
    ];
    assert!(retryable.iter().all(ProviderError::is_retryable));
    assert!(!final_errors.iter().any(ProviderError::is_retryable));
    assert_eq!(ProviderError::Overloaded(String::new()).retry_after(), None);
}

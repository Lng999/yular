//! Subscription request and refresh tests; no real service is contacted.

#[path = "support/claude_sign_in.rs"]
mod support;

use futures::{StreamExt, future::join_all};
use serde_json::{Value, json};
use std::time::Duration;
use support::*;
use wiremock::{MockServer, ResponseTemplate};
use yular_protocol::{ContentBlock, Message, Role, ToolResult, ToolSpec, ToolStatus, ToolUse};
use yular_providers::anthropic::subscription::{SubscriptionSession, sign_out};
use yular_providers::{AnthropicProvider, Provider, ProviderError, Request, StreamEvent};

fn request() -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        system: Some("original".into()),
        messages: vec![Message::user_text("Hello")],
        max_output_tokens: 64,
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            input_schema: json!({"type":"object"}),
        }],
    }
}
fn provider(
    server: &MockServer,
    store: &yular_providers::anthropic::subscription::CredentialStore,
) -> AnthropicProvider {
    AnthropicProvider::with_subscription(
        SubscriptionSession::load(store.clone(), endpoints(server))
            .unwrap()
            .unwrap(),
    )
}
async fn drain(provider: &AnthropicProvider) -> Vec<StreamEvent> {
    provider
        .stream(request())
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await
}

#[tokio::test]
async fn requests_have_exact_headers_and_preserve_instructions_and_tool_history() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    let response = sse(vec![
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"next-call","name":"mcp__read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ]);
    answer_messages(&server, response).await;
    let provider = provider(&server, &store).with_base_url("http://127.0.0.1:1");
    assert_eq!(provider.default_model(), "claude-opus-5-5");
    let original = " Harness instructions.\n\nAGENTS.md:\nKeep all user rules.\nCLAUDE.md:\nDo not rewrite me.\n";
    let mut request = request();
    request.system = Some(original.into());
    request.tools.push(ToolSpec {
        name: "mcp__read".into(),
        description: "Distinct tool".into(),
        input_schema: json!({"type":"object"}),
    });
    request.messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse(ToolUse {
            id: "previous-call".into(),
            name: "read".into(),
            input: json!({"path":"a"}),
        })],
    });
    request.messages.push(Message::user_text("Continue"));
    let events: Vec<_> = provider
        .stream(request)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;
    let StreamEvent::Completed(completion) = events.last().unwrap() else {
        panic!("no completion")
    };
    let tool = completion.message.tool_uses().next().unwrap();
    assert_eq!(tool.name, "read");
    assert_eq!(tool.id, "next-call");
    assert_eq!(tool.input, json!({"path":"a"}));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    for (key,value) in [
        ("authorization",format!("Bearer {ACCESS}")),
        ("anthropic-beta","interleaved-thinking-2025-05-14,fine-grained-tool-streaming-2025-05-14,claude-code-20250219,oauth-2025-04-20".into()),
        ("user-agent","claude-code/2.1.332 (external, cli)".into()),
        ("x-app","cli".into()), ("anthropic-version","2023-06-01".into()),
        ("accept","text/event-stream".into()), ("content-type","application/json".into()),
    ] { assert_eq!(sent.headers[key].to_str().unwrap(),value,"{key}"); }
    assert!(!sent.headers.contains_key("x-api-key"));
    let body: Value = sent.body_json().unwrap();
    assert_eq!(
        body["system"],
        json!([{"type":"text","text":PREFIX},
            {"type":"text","text":original,"cache_control":{"type":"ephemeral"}}])
    );
    assert_eq!(
        body["tools"][0],
        json!({"name":"mcp__read","description":"Read a file","input_schema":{"type":"object"}})
    );
    assert_eq!(body["tools"][1]["name"], "mcp__mcp__read");
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({"type":"tool_use","id":"previous-call","name":"mcp__read","input":{"path":"a"}})
    );
    assert_eq!(body["messages"][2]["content"][0]["text"], "Continue");
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], 64);
}

#[tokio::test]
async fn api_key_wire_bytes_and_headers_are_exact() {
    let server = MockServer::start().await;
    answer_messages(&server, text_response()).await;
    let provider = AnthropicProvider::new("api-key-secret").with_base_url(server.uri());
    drain(&provider).await;
    let requests = server.received_requests().await.unwrap();
    let sent = &requests[0];
    let golden = br#"{"max_tokens":64,"messages":[{"content":[{"cache_control":{"type":"ephemeral"},"text":"Hello","type":"text"}],"role":"user"}],"model":"claude-opus-5-5","stream":true,"system":[{"cache_control":{"type":"ephemeral"},"text":"original","type":"text"}],"tools":[{"description":"Read a file","input_schema":{"type":"object"},"name":"read"}]}"#;
    assert_eq!(sent.body, golden);
    assert_eq!(sent.headers["x-api-key"], "api-key-secret");
    assert_eq!(sent.headers["anthropic-version"], "2026-10-21");
    assert_eq!(sent.headers["accept"], "text/event-stream");
    assert_eq!(sent.headers["content-type"], "application/json");
    for key in ["authorization", "anthropic-beta", "x-app", "user-agent"] {
        assert!(!sent.headers.contains_key(key), "{key}");
    }
}

#[tokio::test]
async fn concurrent_sessions_refresh_once_and_save_the_rotated_pair() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(50))
            .set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    answer_messages(&server, text_response()).await;
    let first = provider(&server, &store);
    let second = provider(&server, &store);
    let providers: Vec<_> = (0..12)
        .map(|i| {
            if i % 2 == 0 {
                first.clone()
            } else {
                second.clone()
            }
        })
        .collect();
    join_all(providers.iter().map(drain)).await;
    let requests = server.received_requests().await.unwrap();
    let refreshes: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/token")
        .collect();
    assert_eq!(refreshes.len(), 1);
    assert_eq!(
        refreshes[0].body_json::<Value>().unwrap(),
        json!({"grant_type":"refresh_token","client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e","refresh_token":REFRESH})
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/messages")
            .count(),
        12
    );
    for request in requests.iter().filter(|r| r.url.path() == "/v1/messages") {
        assert_eq!(
            request.headers["authorization"],
            format!("Bearer {NEW_ACCESS}")
        );
    }
    let saved = read_credentials(&store);
    assert_eq!(saved["tokens"]["access_token"], NEW_ACCESS);
    assert_eq!(saved["tokens"]["refresh_token"], NEW_REFRESH);
    assert!(saved["tokens"]["saved_at"].as_u64().unwrap() >= now() - 5);
}

#[tokio::test]
async fn refresh_keeps_the_previous_refresh_token_if_not_rotated() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200)
            .set_body_json(json!({"access_token":NEW_ACCESS,"expires_in":3600})),
    )
    .await;
    answer_messages(&server, text_response()).await;
    drain(&provider(&server, &store)).await;
    assert_eq!(read_credentials(&store)["tokens"]["refresh_token"], REFRESH);
}

#[tokio::test]
async fn rejected_refresh_tokens_are_removed_and_not_replayed() {
    for code in ["invalid_grant", "invalid_token", "refresh_token_reused"] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = write_credentials(dir.path(), 0);
        answer_token(
            &server,
            "refresh_token",
            ResponseTemplate::new(400).set_body_json(json!({"error":code,"description":REFRESH})),
        )
        .await;
        let provider = provider(&server, &store);
        let errors =
            join_all((0..8).map(|_| async { provider.stream(request()).await.err().unwrap() }))
                .await;
        for error in errors {
            assert!(matches!(error, ProviderError::Auth(_)));
            assert!(error.to_string().contains("yular login anthropic"));
            assert!(!error.to_string().contains(REFRESH));
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert!(!store.credentials_path().exists());
    }
}

#[tokio::test]
async fn temporary_server_errors_preserve_tokens_and_retry_the_next_call() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    let before = std::fs::read(store.credentials_path()).unwrap();
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(503).set_body_string(ACCESS),
    )
    .await;
    let provider = provider(&server, &store);
    let error = provider.stream(request()).await.err().unwrap();
    assert!(matches!(error, ProviderError::Overloaded(_)));
    assert!(error.to_string().contains("retried on the next request"));
    assert!(!error.to_string().contains("yular login"));
    assert!(!error.to_string().contains(ACCESS));
    assert_eq!(std::fs::read(store.credentials_path()).unwrap(), before);
    server.reset().await;
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200).set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    answer_messages(&server, text_response()).await;
    drain(&provider).await;
    assert_eq!(
        read_credentials(&store)["tokens"]["refresh_token"],
        NEW_REFRESH
    );
}

#[tokio::test]
async fn a_network_failure_does_not_latch_the_session() {
    // A loopback listener with no HTTP handler accepts then closes the first
    // request. After it is dropped, a mock takes the same address for retry.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std({
        listener.set_nonblocking(true).unwrap();
        listener
    })
    .unwrap();
    let closer = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.unwrap();
        drop(connection);
        listener.into_std().unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    let endpoints = yular_providers::anthropic::subscription::Endpoints::custom(
        format!("http://{address}/authorize"),
        format!("http://{address}/token"),
        format!("http://{address}"),
    );
    let provider = AnthropicProvider::with_subscription(
        SubscriptionSession::load(store.clone(), endpoints)
            .unwrap()
            .unwrap(),
    );
    let error = provider.stream(request()).await.err().unwrap();
    let listener = closer.await.unwrap();
    assert!(matches!(error, ProviderError::Network(_)));
    assert!(error.to_string().contains("could not reach the service"));
    assert!(error.to_string().contains("retried on the next request"));
    assert!(!error.to_string().contains("yular login"));
    let server = MockServer::builder().listener(listener).start().await;
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200).set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    answer_messages(&server, text_response()).await;
    drain(&provider).await;
    assert_eq!(
        read_credentials(&store)["tokens"]["access_token"],
        NEW_ACCESS
    );
}

#[tokio::test]
async fn a_fresh_login_from_another_process_recovers_a_running_session() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    let provider = provider(&server, &store);
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(401).set_body_json(json!({"error":"invalid_grant"})),
    )
    .await;
    assert!(matches!(
        provider.stream(request()).await,
        Err(ProviderError::Auth(_))
    ));
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    login(&server, &store).await.0.unwrap();
    answer_messages(&server, text_response()).await;
    drain(&provider).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r
                .body_json::<Value>()
                .is_ok_and(|b| b["grant_type"] == "refresh_token"))
            .count(),
        1
    );
    assert_eq!(
        requests.last().unwrap().headers["authorization"],
        format!("Bearer {NEW_ACCESS}")
    );
}

#[tokio::test]
async fn a_removed_login_cannot_be_restored_by_an_old_session() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    let provider = provider(&server, &store);
    sign_out(&store).await.unwrap();
    assert!(
        provider
            .stream(request())
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("removed")
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!store.credentials_path().exists());
}

#[tokio::test]
async fn logout_waits_for_refresh_then_removes_the_rotated_tokens() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(150))
            .set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    answer_messages(&server, text_response()).await;
    let provider = provider(&server, &store);
    let task = tokio::spawn(async move { drain(&provider).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.url.path() == "/token")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(sign_out(&store).await.unwrap());
    task.await.unwrap();
    assert_eq!(store.summary().unwrap(), None);
}

#[tokio::test]
async fn subscription_http_and_stream_failures_never_echo_the_bearer() {
    for status in [400, 401, 402, 403, 429] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = write_credentials(dir.path(), now());
        answer_messages(&server,ResponseTemplate::new(status).set_body_json(json!({"type":"error","error":{"type":"invalid_request_error","message":format!("extra usage {ACCESS}")}}))).await;
        let error = provider(&server, &store)
            .stream(request())
            .await
            .err()
            .unwrap();
        assert!(!error.to_string().contains(ACCESS));
        if status == 403 {
            assert!(error.to_string().contains("subscription_access_denied"));
        }
    }
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    answer_messages(
        &server,
        sse(vec![
            message_start(),
            json!({"type":"error","error":{"type":"authentication_error","message":ACCESS}}),
        ]),
    )
    .await;
    let events: Vec<_> = provider(&server, &store)
        .stream(request())
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.last().unwrap().is_err());
    assert!(!format!("{events:?}").contains(ACCESS));
}

#[tokio::test]
async fn absent_or_empty_system_prompts_still_have_exactly_the_required_prefix() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    answer_messages(&server, text_response()).await;
    let provider = provider(&server, &store);
    for system in [None, Some(String::new())] {
        let mut request = request();
        request.system = system;
        let _: Vec<_> = provider.stream(request).await.unwrap().collect().await;
    }
    for sent in server.received_requests().await.unwrap() {
        let body: Value = sent.body_json().unwrap();
        // The prefix alone is then the last system block, so it carries the
        // breakpoint that ends the cached prefix.
        assert_eq!(
            body["system"],
            json!([{"type":"text","text":PREFIX,"cache_control":{"type":"ephemeral"}}])
        );
    }
}

/// Every place in `value` that carries a `cache_control` marker, as a JSON
/// pointer, after checking that each marker has the expected form.
fn breakpoints(value: &Value) -> Vec<String> {
    fn walk(value: &Value, at: String, found: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(marker) = map.get("cache_control") {
                    assert_eq!(marker, &json!({"type":"ephemeral"}), "at {at}");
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

/// The prompt in the order the API renders it for caching (tools, system,
/// then each conversation block with its role), without the `cache_control`
/// markers. The API's prefix match ignores the markers, which is what lets
/// the moving conversation breakpoint of one call be read by the next (see
/// the module docs of `anthropic::request`).
fn rendered_prompt(body: &Value) -> Vec<String> {
    let strip = |block: &Value| {
        let mut block = block.clone();
        block.as_object_mut().unwrap().remove("cache_control");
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

#[tokio::test]
async fn subscription_bodies_cache_the_fixed_prefix_and_each_call_reads_the_previous_one() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    answer_messages(&server, text_response()).await;
    let provider = provider(&server, &store);

    let first = request();
    let mut second = first.clone();
    second.messages.push(Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::text("Reading."),
            ContentBlock::ToolUse(ToolUse {
                id: "call-1".into(),
                name: "read".into(),
                input: json!({"path":"a"}),
            }),
        ],
    });
    second.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult(ToolResult {
            tool_use_id: "call-1".into(),
            content: "contents".into(),
            status: ToolStatus::Ok,
        })],
    });
    for request in [first, second] {
        let _: Vec<_> = provider.stream(request).await.unwrap().collect().await;
    }
    let bodies: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|sent| sent.body_json().unwrap())
        .collect();

    // The breakpoint after the last system block covers the tools and the
    // whole system prompt; the other one moves with the conversation.
    assert_eq!(
        breakpoints(&bodies[0]),
        ["/messages/0/content/0", "/system/1"]
    );
    assert_eq!(
        breakpoints(&bodies[1]),
        ["/messages/2/content/0", "/system/1"]
    );
    // The route's own rules still apply around the markers.
    assert_eq!(bodies[1]["system"][0], json!({"type":"text","text":PREFIX}));
    assert_eq!(bodies[1]["tools"][0]["name"], "mcp__read");
    assert_eq!(bodies[1]["messages"][1]["content"][1]["name"], "mcp__read");
    // Everything the first call cached is the start of the second call.
    let cached = rendered_prompt(&bodies[0]);
    let next = rendered_prompt(&bodies[1]);
    assert!(next.starts_with(&cached), "{cached:#?}\n{next:#?}");
}

#[tokio::test]
async fn a_missing_refresh_token_asks_for_login_without_contacting_the_service() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), 0);
    let mut saved = read_credentials(&store);
    saved["tokens"]["refresh_token"] = Value::Null;
    std::fs::write(store.credentials_path(), saved.to_string()).unwrap();
    let error = provider(&server, &store)
        .stream(request())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("yular login anthropic"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn rotated_tokens_survive_missing_or_malformed_expiry() {
    for expiry in [
        None,
        Some(Value::Null),
        Some(json!(REFRESH)),
        Some(json!(-1)),
        Some(json!(u64::MAX)),
        Some(json!(false)),
    ] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = write_credentials(dir.path(), 0);
        let mut response = json!({"access_token":NEW_ACCESS, "refresh_token":NEW_REFRESH});
        if let Some(expiry) = expiry {
            response["expires_in"] = expiry;
        }
        answer_token(
            &server,
            "refresh_token",
            ResponseTemplate::new(200).set_body_json(response),
        )
        .await;
        answer_messages(&server, text_response()).await;
        let provider = provider(&server, &store);
        drain(&provider).await;
        drain(&provider).await;
        let saved = read_credentials(&store);
        assert_eq!(saved["tokens"]["access_token"], NEW_ACCESS);
        assert_eq!(saved["tokens"]["refresh_token"], NEW_REFRESH);
        assert_eq!(saved["tokens"]["expires_in"], 3600);
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == "/token")
                .count(),
            1
        );
    }
}

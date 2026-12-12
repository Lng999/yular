//! The MCP client against a scripted server over in-memory pipes: the
//! handshake, the tool list, tool calls, and a server that misbehaves.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use yular_mcp::{Connected, McpServer, StreamOptions};
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

use common::{Fake, connected, pipe, quick_options, start_with, text_result, tool_definition};

fn context() -> ToolContext {
    ToolContext::new(std::env::temp_dir())
}

/// The tools of one server, named as yular names them.
fn tools_of(server: &McpServer) -> Vec<Arc<dyn Tool>> {
    Connected::from_servers(vec![server.clone()]).tools
}

/// Calls `tool` while the fake answers the call with `result`.
async fn call_answered(
    tool: &dyn Tool,
    fake: &mut Fake,
    input: Value,
    result: Value,
) -> ToolOutput {
    let ctx = context();
    let (output, ()) = tokio::join!(tool.call(input, &ctx), async {
        let request = fake.expect_request("tools/call").await;
        fake.reply(&request, result).await;
    });
    output
}

#[tokio::test]
async fn the_handshake_sends_initialize_then_initialized_then_lists_tools() {
    let server = start_with(
        async |fake: &mut Fake| {
            let initialize = fake.expect_request("initialize").await;
            let params = &initialize["params"];
            assert_eq!(params["protocolVersion"], "2025-11-25");
            assert_eq!(params["capabilities"], json!({}));
            assert_eq!(params["clientInfo"]["name"], "yular");
            assert!(params["clientInfo"]["version"].is_string());
            fake.reply(
                &initialize,
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": "fake", "version": "0.9", "title": "Fake Server" },
                    "instructions": "Use search first."
                }),
            )
            .await;
            let initialized = fake.recv().await;
            assert_eq!(
                initialized,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
            );
            let list = fake.expect_request("tools/list").await;
            assert_ne!(list["id"], initialize["id"]);
            fake.reply(&list, json!({ "tools": [tool_definition("search")] }))
                .await;
        },
        quick_options(),
    )
    .await
    .unwrap();

    let info = server.info();
    assert_eq!(info.name, "fake");
    assert_eq!(info.version, "0.9");
    assert_eq!(info.title.as_deref(), Some("Fake Server"));
    assert_eq!(info.protocol_version, "2025-11-25");
    assert_eq!(info.instructions.as_deref(), Some("Use search first."));
    assert_eq!(server.tools().len(), 1);
    assert_eq!(server.tools()[0].name, "search");
    assert!(server.warnings().is_empty());
}

#[tokio::test]
async fn an_older_supported_protocol_version_is_accepted() {
    let (reader, writer, mut fake) = pipe();
    let (server, ()) = tokio::join!(
        McpServer::connect_streams("docs", reader, writer, quick_options()),
        fake.handshake("2024-11-05", json!([tool_definition("search")]))
    );
    assert_eq!(server.unwrap().info().protocol_version, "2024-11-05");
}

#[tokio::test]
async fn an_unsupported_protocol_version_fails_cleanly() {
    let error = start_with(
        async |fake: &mut Fake| {
            let initialize = fake.expect_request("initialize").await;
            fake.reply(
                &initialize,
                json!({ "protocolVersion": "1999-01-01", "capabilities": { "tools": {} },
                        "serverInfo": { "name": "old", "version": "1" } }),
            )
            .await;
        },
        quick_options(),
    )
    .await
    .unwrap_err();
    assert!(error.reason.contains("`1999-01-01`"), "{}", error.reason);
    assert!(error.reason.contains("2025-11-25"), "{}", error.reason);
}

#[tokio::test]
async fn a_rejected_handshake_reports_the_servers_message_and_versions() {
    let error = start_with(
        async |fake: &mut Fake| {
            let initialize = fake.expect_request("initialize").await;
            fake.send(json!({
                "jsonrpc": "2.0",
                "id": initialize["id"],
                "error": {
                    "code": -32602,
                    "message": "Unsupported protocol version",
                    "data": { "supported": ["2026-07-28"], "requested": "2025-11-25" }
                }
            }))
            .await;
        },
        quick_options(),
    )
    .await
    .unwrap_err();
    assert!(
        error.reason.contains("Unsupported protocol version"),
        "{}",
        error.reason
    );
    assert!(error.reason.contains("-32602"), "{}", error.reason);
    assert!(error.reason.contains("2026-07-28"), "{}", error.reason);
}

#[tokio::test]
async fn a_server_that_closes_before_the_handshake_fails_to_start() {
    let error = start_with(
        async |fake: &mut Fake| {
            fake.expect_request("initialize").await;
            fake.send_raw(b"fatal: no config\n").await;
            fake.close().await;
        },
        quick_options(),
    )
    .await
    .unwrap_err();
    assert!(
        error
            .reason
            .contains("stopped before completing the MCP handshake"),
        "{}",
        error.reason
    );
}

#[tokio::test]
async fn a_server_that_never_answers_times_out_while_starting() {
    let options = StreamOptions {
        startup_timeout: Duration::from_millis(300),
        ..quick_options()
    };
    let started = Instant::now();
    let error = start_with(
        async |fake: &mut Fake| {
            fake.expect_request("initialize").await;
            // Say nothing until the client gives up and closes the pipe.
            while fake.recv_within(Duration::from_secs(5)).await.is_some() {}
        },
        options,
    )
    .await
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        error
            .reason
            .contains("did not finish starting within 0.3 s"),
        "{}",
        error.reason
    );
}

#[tokio::test]
async fn the_tool_list_is_read_across_pages() {
    let server = start_with(
        async |fake: &mut Fake| {
            let initialize = fake.expect_request("initialize").await;
            fake.reply(
                &initialize,
                json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} },
                        "serverInfo": { "name": "paged", "version": "1" } }),
            )
            .await;
            fake.recv().await;
            let first = fake.expect_request("tools/list").await;
            assert_eq!(first["params"].get("cursor"), None);
            fake.reply(
                &first,
                json!({ "tools": [tool_definition("a")], "nextCursor": "c1" }),
            )
            .await;
            let second = fake.expect_request("tools/list").await;
            assert_eq!(second["params"]["cursor"], "c1");
            fake.reply(
                &second,
                json!({ "tools": [tool_definition("b")], "nextCursor": "c2" }),
            )
            .await;
            let third = fake.expect_request("tools/list").await;
            assert_eq!(third["params"]["cursor"], "c2");
            fake.reply(&third, json!({ "tools": [tool_definition("c")] }))
                .await;
        },
        quick_options(),
    )
    .await
    .unwrap();
    let names: Vec<&str> = server
        .tools()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b", "c"]);
}

#[tokio::test]
async fn a_tool_list_that_repeats_a_cursor_stops_with_a_warning() {
    let server = start_with(
        async |fake: &mut Fake| {
            let initialize = fake.expect_request("initialize").await;
            fake.reply(
                &initialize,
                json!({ "protocolVersion": "2025-11-25", "capabilities": { "tools": {} },
                        "serverInfo": { "name": "loop", "version": "1" } }),
            )
            .await;
            fake.recv().await;
            for name in ["a", "b"] {
                let list = fake.expect_request("tools/list").await;
                fake.reply(
                    &list,
                    json!({ "tools": [tool_definition(name)], "nextCursor": "same" }),
                )
                .await;
            }
        },
        quick_options(),
    )
    .await
    .unwrap();
    assert_eq!(server.tools().len(), 2);
    assert!(
        server.warnings()[0].contains("repeated a page"),
        "{:?}",
        server.warnings()
    );
}

#[tokio::test]
async fn tools_without_a_name_and_duplicates_are_skipped_with_warnings() {
    let (reader, writer, mut fake) = pipe();
    let (server, ()) = tokio::join!(
        McpServer::connect_streams("docs", reader, writer, quick_options()),
        fake.handshake(
            "2025-11-25",
            json!([tool_definition("a"), { "description": "nameless" }, { "name": "" }, tool_definition("a")])
        )
    );
    let server = server.unwrap();
    assert_eq!(server.tools().len(), 1);
    assert_eq!(server.warnings().len(), 3, "{:?}", server.warnings());
    let connected = Connected::from_servers(vec![server]);
    assert_eq!(connected.warnings.len(), 3);
    assert!(
        connected
            .warnings
            .iter()
            .all(|w| w.starts_with("MCP server `docs`: "))
    );
}

#[tokio::test]
async fn a_server_without_the_tools_capability_is_not_asked_for_tools() {
    let (reader, writer, mut fake) = pipe();
    let script = async {
        let initialize = fake.expect_request("initialize").await;
        fake.reply(
            &initialize,
            json!({ "protocolVersion": "2025-11-25", "capabilities": { "resources": {} },
                    "serverInfo": { "name": "res", "version": "1" } }),
        )
        .await;
        fake.recv().await;
    };
    let (server, ()) = tokio::join!(
        McpServer::connect_streams("docs", reader, writer, quick_options()),
        script
    );
    let server = server.unwrap();
    assert!(server.tools().is_empty());
    assert!(server.warnings()[0].contains("offers no tools"));
    assert_eq!(fake.recv_within(Duration::from_millis(200)).await, None);
}

#[tokio::test]
async fn mcp_tools_look_like_yular_tools() {
    let definition = json!({
        "name": "search.docs",
        "description": "Searches the docs.",
        "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } },
        "annotations": { "readOnlyHint": true, "destructiveHint": false }
    });
    let (server, _fake) = connected(
        json!([definition, { "name": "broken", "inputSchema": "nope" }]),
        quick_options(),
    )
    .await;
    let tools = tools_of(&server);
    assert_eq!(tools.len(), 2);

    let spec = tools[0].spec();
    assert_eq!(spec.name, "docs__search_docs");
    assert!(spec.description.contains("`docs`"), "{}", spec.description);
    assert!(spec.description.contains("Searches the docs."));
    assert_eq!(spec.input_schema["properties"]["q"]["type"], "string");
    assert!(tools[0].is_read_only());
    assert!(!tools[1].is_read_only());
    assert_eq!(
        tools[1].spec().input_schema,
        json!({ "type": "object", "properties": {} })
    );

    let ctx = context();
    assert_eq!(tools[0].access(&json!({ "q": "x" }), &ctx), Access::Unknown);
    assert_eq!(tools[0].summarize(&json!({})), "docs: search.docs");
    assert_eq!(
        tools[0].summarize(&json!({ "q": "two\nlines\u{1b}" })),
        r#"docs: search.docs {"q":"two\nlines\u001b"}"#
    );
    let long = tools[0].summarize(&json!({ "q": "é".repeat(500) }));
    assert!(long.ends_with('…'));
    assert!(!long.contains('\n'));
    assert!(long.chars().count() < 220);
}

#[tokio::test]
async fn a_successful_call_returns_the_text() {
    let (server, mut fake) = connected(json!([tool_definition("search")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(json!({ "q": "rust" }), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        assert_eq!(
            request["params"],
            json!({ "name": "search", "arguments": { "q": "rust" } })
        );
        fake.reply(
            &request,
            json!({ "content": [
            { "type": "text", "text": "first hit" },
            { "type": "text", "text": "second hit" }
        ] }),
        )
        .await;
    });
    assert_eq!(output, ToolOutput::ok("first hit\nsecond hit"));
}

#[tokio::test]
async fn null_arguments_are_sent_as_an_empty_object() {
    let (server, mut fake) = connected(json!([tool_definition("now")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(Value::Null, &ctx), async {
        let request = fake.expect_request("tools/call").await;
        assert_eq!(request["params"]["arguments"], json!({}));
        fake.reply(&request, text_result("noon")).await;
    });
    assert_eq!(output, ToolOutput::ok("noon"));
}

#[tokio::test]
async fn a_tool_error_result_is_an_error_for_the_model() {
    let (server, mut fake) = connected(json!([tool_definition("search")]), quick_options()).await;
    let tools = tools_of(&server);
    let output = call_answered(
        tools[0].as_ref(),
        &mut fake,
        json!({}),
        json!({ "content": [{ "type": "text", "text": "date must be in the future" }], "isError": true }),
    )
    .await;
    assert_eq!(output, ToolOutput::error("date must be in the future"));
}

#[tokio::test]
async fn a_json_rpc_error_is_explained_to_the_model() {
    let (server, mut fake) = connected(json!([tool_definition("search")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        fake.send(json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": { "code": -32602, "message": "Unknown tool: search", "data": { "hint": "x" } }
        }))
        .await;
    });
    assert!(output.is_error);
    assert!(
        output.content.contains("rejected the call to `search`"),
        "{}",
        output.content
    );
    assert!(output.content.contains("Unknown tool: search"));
    assert!(output.content.contains("-32602"));
    assert!(output.content.contains("\"hint\""));
}

#[tokio::test]
async fn non_text_content_and_structured_content_become_text() {
    let (server, mut fake) = connected(json!([tool_definition("shot")]), quick_options()).await;
    let tools = tools_of(&server);
    let output = call_answered(
        tools[0].as_ref(),
        &mut fake,
        json!({}),
        json!({
            "content": [{ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" }],
            "structuredContent": { "width": 640 }
        }),
    )
    .await;
    assert!(!output.is_error);
    assert!(
        output.content.starts_with("[image (image/png) omitted"),
        "{}",
        output.content
    );
    assert!(output.content.contains("\"width\": 640"));
    assert!(!output.content.contains("iVBOR"));
}

#[tokio::test]
async fn two_calls_at_once_get_their_own_answers() {
    let (server, mut fake) = connected(json!([tool_definition("echo")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (first, second, ()) = tokio::join!(
        tools[0].call(json!({ "q": "A" }), &ctx),
        tools[0].call(json!({ "q": "B" }), &ctx),
        async {
            let one = fake.expect_request("tools/call").await;
            let two = fake.expect_request("tools/call").await;
            assert_ne!(one["id"], two["id"]);
            // Answer in the opposite order, echoing each request's argument.
            for request in [&two, &one] {
                let q = request["params"]["arguments"]["q"]
                    .as_str()
                    .unwrap()
                    .to_string();
                fake.reply(request, text_result(&q)).await;
            }
        }
    );
    assert_eq!(first, ToolOutput::ok("A"));
    assert_eq!(second, ToolOutput::ok("B"));
}

#[tokio::test]
async fn a_call_that_times_out_is_cancelled_and_the_server_stays_usable() {
    let options = StreamOptions {
        tool_timeout: Duration::from_millis(300),
        ..quick_options()
    };
    let (server, mut fake) = connected(json!([tool_definition("slow")]), options).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, request) = tokio::join!(
        tools[0].call(json!({}), &ctx),
        fake.expect_request("tools/call")
    );
    assert!(output.is_error);
    assert!(
        output.content.contains("did not answer within 0.3 s"),
        "{}",
        output.content
    );

    let cancelled = fake.recv().await;
    assert_eq!(cancelled["method"], "notifications/cancelled");
    assert_eq!(cancelled["params"]["requestId"], request["id"]);
    assert!(cancelled.get("id").is_none());
    // The late answer is ignored; the next call gets its own.
    fake.reply(&request, text_result("too late")).await;
    let output = call_answered(
        tools[0].as_ref(),
        &mut fake,
        json!({}),
        text_result("on time"),
    )
    .await;
    assert_eq!(output, ToolOutput::ok("on time"));
}

#[tokio::test]
async fn cancelling_a_call_tells_the_server_and_returns_promptly() {
    let (server, mut fake) = connected(json!([tool_definition("slow")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let cancel = ctx.cancel.clone();
    let started = Instant::now();
    let (output, request) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        cancel.cancel();
        request
    });
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(output, ToolOutput::cancelled());

    let cancelled = fake.recv().await;
    assert_eq!(cancelled["method"], "notifications/cancelled");
    assert_eq!(cancelled["params"]["requestId"], request["id"]);
    fake.reply(&request, text_result("ignored")).await;
    let output = call_answered(tools[0].as_ref(), &mut fake, json!({}), text_result("next")).await;
    assert_eq!(output, ToolOutput::ok("next"));
}

#[tokio::test]
async fn an_already_cancelled_or_malformed_call_sends_nothing() {
    let (server, mut fake) = connected(json!([tool_definition("x")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    ctx.cancel.cancel();
    assert_eq!(
        tools[0].call(json!({}), &ctx).await,
        ToolOutput::cancelled()
    );
    let output = tools[0]
        .call(json!(["not", "an", "object"]), &context())
        .await;
    assert!(output.is_error);
    assert!(output.content.contains("JSON object"));
    assert_eq!(fake.recv_within(Duration::from_millis(200)).await, None);
}

#[tokio::test]
async fn requests_and_notifications_from_the_server_are_handled() {
    let (server, mut fake) = connected(json!([tool_definition("t")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        fake.send(json!({ "jsonrpc": "2.0", "id": "p-1", "method": "ping" }))
            .await;
        assert_eq!(
            fake.recv().await,
            json!({ "jsonrpc": "2.0", "id": "p-1", "result": {} })
        );
        fake.send(json!({ "jsonrpc": "2.0", "id": 7, "method": "roots/list" }))
            .await;
        let refused = fake.recv().await;
        assert_eq!(refused["id"], 7);
        assert_eq!(refused["error"]["code"], -32601);
        fake.send(json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }))
            .await;
        fake.send(json!({ "jsonrpc": "2.0", "method": "notifications/message",
                          "params": { "level": "info", "data": "hello" } }))
            .await;
        // A batch, as revision 2025-03-26 allows: requests in it are answered
        // in one batch.
        fake.send(json!([
            { "jsonrpc": "2.0", "id": 8, "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/progress", "params": {} }
        ]))
        .await;
        assert_eq!(
            fake.recv().await,
            json!([{ "jsonrpc": "2.0", "id": 8, "result": {} }])
        );
        fake.reply(&request, text_result("done")).await;
    });
    assert_eq!(output, ToolOutput::ok("done"));
}

#[tokio::test]
async fn garbage_on_stdout_is_skipped_and_noted() {
    let (server, mut fake) = connected(json!([tool_definition("t")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        fake.send_raw(b"Server listening on stdio\n").await;
        fake.send_raw(b"\n\r\n   \n42\n[1, 2]\n{\"half\": \n").await;
        fake.send(json!({ "jsonrpc": "2.0", "id": 99_999, "result": {} }))
            .await;
        fake.send(json!({ "jsonrpc": "2.0", "result": {} })).await;
        fake.send(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } }))
            .await;
        // The real answer, with a Windows line ending.
        let answer =
            json!({ "jsonrpc": "2.0", "id": request["id"], "result": text_result("fine") });
        let mut line = serde_json::to_vec(&answer).unwrap();
        line.extend_from_slice(b"\r\n");
        fake.send_raw(&line).await;
    });
    assert_eq!(output, ToolOutput::ok("fine"));
    let diagnostics = server.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|line| line == "stdout: Server listening on stdio"),
        "{diagnostics:?}"
    );
}

#[tokio::test]
async fn an_answer_over_the_size_limit_fails_that_call_only() {
    let options = StreamOptions {
        max_message_bytes: 1024,
        ..quick_options()
    };
    let (server, mut fake) = connected(json!([tool_definition("big")]), options).await;
    let tools = tools_of(&server);
    let ctx = context();
    let started = Instant::now();
    let (output, ()) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        let request = fake.expect_request("tools/call").await;
        // The id last, as the TypeScript SDK writes it.
        let line = format!(
            "{{\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}},\"jsonrpc\":\"2.0\",\"id\":{}}}\n",
            "x".repeat(5_000),
            request["id"]
        );
        fake.send_raw(line.as_bytes()).await;
    });
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(output.is_error);
    assert!(
        output.content.contains("more than yular accepts"),
        "{}",
        output.content
    );
    let output = call_answered(
        tools[0].as_ref(),
        &mut fake,
        json!({}),
        text_result("small"),
    )
    .await;
    assert_eq!(output, ToolOutput::ok("small"));
}

#[tokio::test]
async fn a_server_that_goes_away_mid_call_gives_a_clear_error() {
    let (server, mut fake) = connected(json!([tool_definition("t")]), quick_options()).await;
    let tools = tools_of(&server);
    let ctx = context();
    let (output, ()) = tokio::join!(tools[0].call(json!({}), &ctx), async {
        fake.expect_request("tools/call").await;
        fake.send_raw(b"panic: out of cheese\n").await;
        drop(fake);
    });
    assert!(output.is_error);
    assert!(
        output.content.contains("not running any more"),
        "{}",
        output.content
    );
    assert!(
        output.content.contains("out of cheese"),
        "{}",
        output.content
    );
    assert!(server.closed_reason().is_some());

    let started = Instant::now();
    let again = tools[0].call(json!({}), &context()).await;
    assert!(again.is_error);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn shutdown_closes_the_servers_input_and_later_calls_fail() {
    let (server, mut fake) = connected(json!([tool_definition("t")]), quick_options()).await;
    let connected = Connected::from_servers(vec![server]);
    let copy = connected.clone();
    copy.shutdown().await;
    assert!(fake.sees_end_of_input().await);
    let output = connected.tools[0].call(json!({}), &context()).await;
    assert!(output.is_error);
    assert!(output.content.contains("shut down"), "{}", output.content);
    // Shutting down twice is harmless.
    connected.shutdown().await;
}

#[tokio::test]
async fn dropping_every_handle_closes_the_connection() {
    let (server, mut fake) = connected(json!([tool_definition("t")]), quick_options()).await;
    let connected = Connected::from_servers(vec![server]);
    let tool = Arc::clone(&connected.tools[0]);
    drop(connected);
    // A tool still holds the server: the connection stays open.
    assert_eq!(fake.recv_within(Duration::from_millis(200)).await, None);
    drop(tool);
    assert!(fake.sees_end_of_input().await);
}

#[tokio::test]
async fn tools_from_several_servers_get_distinct_names_and_reports() {
    let (first, _fake_one) = connected(
        json!([tool_definition("search"), tool_definition("a.b")]),
        quick_options(),
    )
    .await;
    let (reader, writer, mut fake_two) = pipe();
    let (second, ()) = tokio::join!(
        McpServer::connect_streams("git", reader, writer, quick_options()),
        fake_two.handshake("2025-11-25", json!([tool_definition("log")]))
    );
    let connected = Connected::from_servers(vec![first, second.unwrap()]);
    let names: Vec<String> = connected
        .tools
        .iter()
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(names, ["docs__search", "docs__a_b", "git__log"]);
    assert_eq!(connected.servers.len(), 2);
    assert_eq!(connected.servers[0].tools[1].name, "docs__a_b");
    assert_eq!(connected.servers[0].tools[1].server_tool, "a.b");
    assert_eq!(
        connected.servers[1].info.as_ref().unwrap().name,
        "fake-server"
    );
    assert!(format!("{connected:?}").contains("git__log"));
}

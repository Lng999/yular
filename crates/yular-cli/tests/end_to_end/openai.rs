//! The real binary against a fake OpenAI Responses API.
//!
//! The streamed responses are written in the same wire shapes as the
//! provider's own tests (`yular-providers/tests/openai.rs`), which follow
//! OpenAI's streaming events reference.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::support::*;

// ----- Building streamed responses -------------------------------------------

fn text_delta(delta: &str) -> Value {
    json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
            "content_index": 0, "delta": delta, "sequence_number": 1, "logprobs": [] })
}

fn message_item(text: &str) -> Value {
    json!({ "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
            "content": [{ "type": "output_text", "text": text, "annotations": [], "logprobs": [] }] })
}

fn function_call_item(call_id: &str, name: &str, arguments: &Value) -> Value {
    json!({ "id": format!("fc_{call_id}"), "type": "function_call", "status": "completed",
            "call_id": call_id, "name": name, "arguments": arguments.to_string() })
}

fn reasoning_item() -> Value {
    json!({ "id": "rs_1", "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": "The subtraction looks wrong." }],
            "encrypted_content": "gAAAAABencrypted-blob==" })
}

/// The API's usage: `input` is the total input, of which `cached` came from
/// the cache.
fn completed(output: Vec<Value>, input: u64, cached: u64, output_tokens: u64) -> Value {
    json!({ "type": "response.completed", "sequence_number": 99, "response": {
        "id": "resp_1", "object": "response", "status": "completed", "error": null,
        "incomplete_details": null, "output": output, "store": false,
        "usage": {
            "input_tokens": input, "output_tokens": output_tokens,
            "total_tokens": input + output_tokens,
            "input_tokens_details": { "cached_tokens": cached },
            "output_tokens_details": { "reasoning_tokens": 0 },
        } } })
}

/// The "fix the bug" script: read, edit, shell, then a final answer.
///
/// Token counts per step (total input / cached / output):
/// 120/0/20, 200/100/30, 260/200/15, 300/250/12.
fn fix_the_bug_script() -> Vec<ResponseTemplate> {
    vec![
        sse_response(&[
            text_delta("I'll look at "),
            text_delta("the file first."),
            completed(
                vec![
                    reasoning_item(),
                    message_item("I'll look at the file first."),
                    function_call_item("call_read", "read", &read_arguments()),
                ],
                120,
                0,
                20,
            ),
        ]),
        sse_response(&[completed(
            vec![function_call_item("call_edit", "edit", &edit_arguments())],
            200,
            100,
            30,
        )]),
        sse_response(&[completed(
            vec![function_call_item(
                "call_shell",
                "shell",
                &shell_arguments(),
            )],
            260,
            200,
            15,
        )]),
        sse_response(&[
            text_delta("Fixed: `add` now "),
            text_delta("returns a + b."),
            completed(vec![message_item(FINAL_ANSWER)], 300, 250, 12),
        ]),
    ]
}

/// Input shown is the input that was not cached: 120 + 100 + 60 + 50.
/// Cached: 0 + 100 + 200 + 250. Output: 20 + 30 + 15 + 12.
const FIX_THE_BUG_TOKENS: &str = "tokens: 330 input, 550 cached, 77 output";

// ----- Reading requests ------------------------------------------------------

/// The `function_call_output` item answering `call_id` in the request.
fn call_output<'a>(body: &'a Value, call_id: &str) -> &'a Value {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == call_id)
        .unwrap_or_else(|| panic!("no function_call_output for {call_id} in {body:#}"))
}

fn user_message(text: &str) -> Value {
    json!({ "type": "message", "role": "user",
            "content": [{ "type": "input_text", "text": text }] })
}

/// Checks the input items for what the API rejects: messages without text,
/// and reasoning items not followed by another output item.
fn assert_valid_input(body: &Value) {
    let input = body["input"].as_array().unwrap();
    assert!(!input.is_empty());
    for (i, item) in input.iter().enumerate() {
        if item["type"] == "message" {
            let empty = match &item["content"] {
                Value::String(text) => text.is_empty(),
                Value::Array(parts) => parts.is_empty() || parts.iter().any(|p| p["text"] == ""),
                _ => true,
            };
            assert!(!empty, "empty message {i} in {body:#}");
        }
        if item["type"] == "reasoning" {
            let next = input.get(i + 1).map(|next| &next["type"]);
            assert!(
                next.is_some_and(|t| t == "message" || t == "function_call"),
                "reasoning item {i} without a following item in {body:#}"
            );
        }
    }
}

// ----- Tests -----------------------------------------------------------------

#[tokio::test]
async fn fixes_the_bug_with_the_real_tools() {
    let api = FakeApi::start(Provider::OpenAi, fix_the_bug_script()).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &["--yes"]).await;

    assert_success(&run);
    assert_eq!(project.source(), FIXED_SOURCE);
    assert_eq!(
        run.stdout,
        format!("I'll look at the file first.\n{FINAL_ANSWER}\n")
    );
    assert!(
        run.stderr.contains("* read math_utils.py"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("* edit math_utils.py"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("* shell: cat math_utils.py"));
    assert!(
        run.stderr.trim_end().ends_with(FIX_THE_BUG_TOKENS),
        "{}",
        run.stderr
    );

    let request = api.first_request().await;
    assert_eq!(
        request.headers.get("authorization").unwrap(),
        &format!("Bearer {API_KEY}")
    );

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 4);
    for body in &bodies {
        assert_valid_input(body);
        assert_eq!(body["store"], false);
        let tools: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(tools, ["read", "write", "edit", "shell"]);
    }

    // The second request replays the first response item by item: the
    // reasoning exactly as received, the answer, the call to `read`, and the
    // call's real result, the file's content with line numbers.
    assert_eq!(
        bodies[1]["input"],
        json!([
            user_message("fix the bug in math_utils.py"),
            reasoning_item(),
            // The answer goes back as the item the API produced, with its id.
            { "type": "message", "role": "assistant", "id": "msg_1", "status": "completed",
              "content": [{ "type": "output_text", "text": "I'll look at the file first.",
                            "annotations": [] }] },
            { "type": "function_call", "call_id": "call_read", "name": "read",
              "arguments": read_arguments().to_string() },
            { "type": "function_call_output", "call_id": "call_read",
              "output": "1\tdef add(a, b):\n2\t    return a - b\n" },
        ])
    );

    // The third carries the edit and its result.
    let edit_call = &bodies[2]["input"][5];
    assert_eq!(edit_call["type"], "function_call");
    let arguments: Value = serde_json::from_str(edit_call["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments, edit_arguments());
    let edit = call_output(&bodies[2], "call_edit");
    assert!(
        !edit["output"].as_str().unwrap().contains("denied"),
        "{edit:#}"
    );

    // The fourth carries the shell call, whose real output shows the fix.
    let shell = call_output(&bodies[3], "call_shell");
    assert!(
        shell["output"].as_str().unwrap().contains("return a + b"),
        "{shell:#}"
    );
    assert_eq!(
        call_output(&bodies[3], "call_read"),
        call_output(&bodies[1], "call_read")
    );
}

#[tokio::test]
async fn without_yes_and_without_a_terminal_changes_are_denied() {
    let api = FakeApi::start(Provider::OpenAi, fix_the_bug_script()).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &[]).await;

    assert_success(&run);
    assert_eq!(project.source(), BUGGY_SOURCE);
    assert!(run.stderr.contains("--yes"), "{}", run.stderr);

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 4);
    let read = call_output(&bodies[1], "call_read");
    assert!(read["output"].as_str().unwrap().contains("return a - b"));
    // The Responses API has no error flag on a call's output, so the denial
    // is the output itself.
    let edit = call_output(&bodies[2], "call_edit")["output"]
        .as_str()
        .unwrap();
    assert!(edit.contains("denied"), "{edit}");
    assert!(edit.contains("--yes"), "{edit}");
    let shell = call_output(&bodies[3], "call_shell")["output"]
        .as_str()
        .unwrap();
    assert!(shell.contains("denied"), "{shell}");
}

#[tokio::test]
async fn a_rejected_key_fails_with_a_plain_message() {
    // OpenAI's real 401 message quotes the key it was given.
    let rejection = ResponseTemplate::new(401).set_body_json(json!({
        "error": {
            "message": format!("Incorrect API key provided: {API_KEY}."),
            "type": "invalid_request_error", "param": null, "code": "invalid_api_key",
        }
    }));
    let api = FakeApi::start(Provider::OpenAi, vec![rejection]).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &["--yes"]).await;

    assert!(!run.status.success());
    assert_eq!(run.stdout, "");
    assert!(
        run.stderr.contains("did not accept the API key"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("OPENAI_API_KEY"), "{}", run.stderr);
    assert!(!run.stderr.contains(API_KEY), "{}", run.stderr);
    assert_eq!(project.source(), BUGGY_SOURCE);
}

#[tokio::test]
async fn text_and_progress_lines_come_out_in_order() {
    let api = FakeApi::start(Provider::OpenAi, fix_the_bug_script()).await;
    let project = Project::new();
    let output_dir = tempfile::tempdir().unwrap();
    let output_file = output_dir.path().join("output.txt");

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--yes", "fix the bug in math_utils.py"],
        stdin: None,
        output: Output::Combined(output_file.clone()),
    })
    .await;

    assert_success(&run);
    let combined = std::fs::read_to_string(&output_file).unwrap();
    assert_eq!(
        combined,
        format!(
            "I'll look at the file first.\n\
             * read math_utils.py\n  done\n\
             * edit math_utils.py\n  done\n\
             * shell: cat math_utils.py\n  done\n\
             {FINAL_ANSWER}\n\
             {FIX_THE_BUG_TOKENS}\n"
        )
    );
}

#[tokio::test]
async fn an_unavailable_provider_is_retried_and_the_turn_succeeds() {
    let unavailable = ResponseTemplate::new(503).set_body_json(json!({
        "error": { "message": "The server is overloaded.", "type": "server_error",
                   "param": null, "code": null }
    }));
    let api = FakeApi::start(
        Provider::OpenAi,
        vec![
            unavailable,
            sse_response(&[
                text_delta("Recovered."),
                completed(vec![message_item("Recovered.")], 10, 0, 5),
            ]),
        ],
    )
    .await;
    let project = Project::new();
    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["hello"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&run);
    assert_eq!(run.stdout, "Recovered.\n");
    assert!(
        run.stderr.starts_with(
            "retrying in 0s (attempt 2 of 5): provider overloaded: The server is overloaded.\n"
        ),
        "{}",
        run.stderr
    );
    assert_eq!(run.stderr.matches("retrying").count(), 1, "{}", run.stderr);
    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0], bodies[1]);
}

#[tokio::test]
async fn input_after_a_failed_turn_joins_the_pending_tool_results() {
    let overloaded = ResponseTemplate::new(503).set_body_json(json!({
        "error": { "message": "The server is overloaded.", "type": "server_error",
                   "param": null, "code": null }
    }));
    // The first turn fails only once every attempt of its second call has
    // been refused.
    let mut script = vec![sse_response(&[completed(
        vec![function_call_item("call_read", "read", &read_arguments())],
        10,
        0,
        5,
    )])];
    script.extend(std::iter::repeat_n(overloaded, 5));
    script.push(sse_response(&[
        text_delta("Done."),
        completed(vec![message_item("Done.")], 10, 0, 5),
    ]));
    let api = FakeApi::start(Provider::OpenAi, script).await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &[],
        stdin: Some("read math_utils.py\nplease continue\n"),
        output: Output::Separate,
    })
    .await;

    assert_success(&run);
    assert!(run.stderr.contains("overloaded"), "{}", run.stderr);
    assert_eq!(
        run.stderr.matches("retrying in 0s").count(),
        4,
        "{}",
        run.stderr
    );
    assert_eq!(run.stdout, "Done.\n");

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 7);
    assert_valid_input(&bodies[6]);
    let input = bodies[6]["input"].as_array().unwrap();
    assert_eq!(input.len(), 4);
    assert_eq!(input[1]["type"], "function_call");
    assert_eq!(input[2]["type"], "function_call_output");
    assert_eq!(input[2]["call_id"], "call_read");
    assert_eq!(input[3], user_message("please continue"));
}

#[tokio::test]
async fn an_answer_with_only_reasoning_leaves_a_valid_history() {
    // The response was cut off while the model was still reasoning.
    let cut_off = json!({ "type": "response.incomplete", "sequence_number": 99, "response": {
        "id": "resp_1", "object": "response", "status": "incomplete", "error": null,
        "incomplete_details": { "reason": "max_output_tokens" },
        "output": [reasoning_item()], "usage": null } });
    let api = FakeApi::start(
        Provider::OpenAi,
        vec![
            sse_response(&[cut_off]),
            sse_response(&[
                text_delta("Hello."),
                completed(vec![message_item("Hello.")], 10, 0, 2),
            ]),
        ],
    )
    .await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &[],
        stdin: Some("hi\nhello?\n"),
        output: Output::Separate,
    })
    .await;

    assert_success(&run);
    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 2);
    assert_valid_input(&bodies[1]);
    assert_eq!(
        bodies[1]["input"],
        json!([user_message("hi"), user_message("hello?")])
    );
}

#[tokio::test]
async fn continue_replays_saved_openai_items_and_provider_metadata() {
    let api = FakeApi::start(
        Provider::OpenAi,
        vec![
            sse_response(&[
                text_delta("first answer"),
                completed(
                    vec![reasoning_item(), message_item("first answer")],
                    1,
                    0,
                    1,
                ),
            ]),
            sse_response(&[
                text_delta("second answer"),
                completed(vec![message_item("second answer")], 1, 0, 1),
            ]),
        ],
    )
    .await;
    let project = Project::new();
    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["first question"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&run);
    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["-c", "second question"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&run);
    let bodies = api.request_bodies().await;
    let input = bodies[1]["input"].as_array().unwrap();
    assert!(input.iter().any(|item| item["type"] == "reasoning"
        && item["encrypted_content"] == "gAAAAABencrypted-blob=="));
    assert!(
        input
            .iter()
            .any(|item| item["role"] == "assistant" && item["id"] == "msg_1")
    );
    assert!(input.contains(&user_message("first question")));
    assert!(input.contains(&user_message("second question")));
    assert_eq!(bodies[0]["instructions"], bodies[1]["instructions"]);
}

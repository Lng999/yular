//! The real binary against a fake Anthropic Messages API.
//!
//! The streamed responses are written in the same wire shapes as the
//! provider's own tests (`yular-providers/tests/anthropic.rs`), which follow
//! Anthropic's streaming documentation.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::support::*;

// ----- Building streamed responses -------------------------------------------

/// Usage as `message_start` reports it: every input count, and one output
/// token so far.
fn message_start(input: u64, cache_read: u64, cache_creation: u64) -> Value {
    json!({
        "type": "message_start",
        "message": {
            "id": "msg_test", "type": "message", "role": "assistant", "content": [],
            "model": "claude-opus-5-5", "stop_reason": null, "stop_sequence": null,
            "usage": {
                "input_tokens": input,
                "cache_read_input_tokens": cache_read,
                "cache_creation_input_tokens": cache_creation,
                "output_tokens": 1,
            },
        }
    })
}

/// The end of a message. `output` is the cumulative output token count,
/// which replaces the one from `message_start`.
fn message_end(stop_reason: &str, output: u64) -> [Value; 2] {
    [
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason, "stop_sequence": null },
            "usage": { "output_tokens": output },
        }),
        json!({ "type": "message_stop" }),
    ]
}

/// A text block streamed in the given pieces.
fn text_block(index: u64, pieces: &[&str]) -> Vec<Value> {
    let mut events = vec![json!({
        "type": "content_block_start", "index": index,
        "content_block": { "type": "text", "text": "" },
    })];
    for piece in pieces {
        events.push(json!({
            "type": "content_block_delta", "index": index,
            "delta": { "type": "text_delta", "text": piece },
        }));
    }
    events.push(json!({ "type": "content_block_stop", "index": index }));
    events
}

/// A tool call whose JSON arguments arrive split in two fragments, as the API
/// streams them.
fn tool_block(index: u64, id: &str, name: &str, input: &Value) -> Vec<Value> {
    let json = input.to_string();
    let (first, second) = json.split_at(json.len() / 2);
    vec![
        json!({
            "type": "content_block_start", "index": index,
            "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} },
        }),
        json!({
            "type": "content_block_delta", "index": index,
            "delta": { "type": "input_json_delta", "partial_json": first },
        }),
        json!({ "type": "ping" }),
        json!({
            "type": "content_block_delta", "index": index,
            "delta": { "type": "input_json_delta", "partial_json": second },
        }),
        json!({ "type": "content_block_stop", "index": index }),
    ]
}

fn response(start: Value, blocks: Vec<Vec<Value>>, end: [Value; 2]) -> ResponseTemplate {
    let mut events = vec![start];
    events.extend(blocks.into_iter().flatten());
    events.extend(end);
    sse_response(&events)
}

/// The "fix the bug" script: read, edit, shell, then a final answer.
///
/// Token counts per step (input / cache read / cache write / output):
/// 100/0/50/20, 30/150/0/30, 40/150/0/15, 50/150/0/12.
fn fix_the_bug_script() -> Vec<ResponseTemplate> {
    vec![
        response(
            message_start(100, 0, 50),
            vec![
                text_block(0, &["I'll look at ", "the file first."]),
                tool_block(1, "toolu_read", "read", &read_arguments()),
            ],
            message_end("tool_use", 20),
        ),
        response(
            message_start(30, 150, 0),
            vec![tool_block(0, "toolu_edit", "edit", &edit_arguments())],
            message_end("tool_use", 30),
        ),
        response(
            message_start(40, 150, 0),
            vec![tool_block(0, "toolu_shell", "shell", &shell_arguments())],
            message_end("tool_use", 15),
        ),
        response(
            message_start(50, 150, 0),
            vec![text_block(0, &["Fixed: `add` now ", "returns a + b."])],
            message_end("end_turn", 12),
        ),
    ]
}

/// Input shown is uncached input plus cache writes: 100+30+40+50 + 50.
/// Cached is the cache reads: 3 × 150. Output: 20+30+15+12.
const FIX_THE_BUG_TOKENS: &str = "tokens: 270 input, 450 cached, 77 output";

// ----- Reading requests ------------------------------------------------------

/// The `tool_result` block answering `tool_use_id` in the request's history.
fn tool_result<'a>(body: &'a Value, tool_use_id: &str) -> &'a Value {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == tool_use_id)
        .unwrap_or_else(|| panic!("no tool_result for {tool_use_id} in {body:#}"))
}

/// Checks that the request's history is in the shape the API accepts: roles
/// alternate, starting with the user, and no message or text block is empty.
fn assert_valid_history(body: &Value) {
    let messages = body["messages"].as_array().unwrap();
    assert!(!messages.is_empty());
    for (i, message) in messages.iter().enumerate() {
        let expected_role = if i % 2 == 0 { "user" } else { "assistant" };
        assert_eq!(message["role"], expected_role, "message {i} in {body:#}");
        let content = message["content"].as_array().unwrap();
        assert!(!content.is_empty(), "empty message {i} in {body:#}");
        for block in content {
            if block["type"] == "text" {
                assert_ne!(block["text"], "", "empty text block in {body:#}");
            }
        }
    }
    assert_eq!(messages.last().unwrap()["role"], "user");
}

// ----- Tests -----------------------------------------------------------------

#[tokio::test]
async fn fixes_the_bug_with_the_real_tools() {
    let api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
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
    assert_eq!(request.headers.get("x-api-key").unwrap(), API_KEY);

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 4);
    for body in &bodies {
        assert_valid_history(body);
        let tools: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(tools, ["read", "write", "edit", "shell"]);
    }

    // The second request carries the first answer, with the call to `read`
    // and its real result: the file's content with line numbers.
    let messages = bodies[1]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages[0]["content"],
        json!([{ "type": "text", "text": "fix the bug in math_utils.py" }])
    );
    assert_eq!(
        messages[1]["content"],
        json!([
            { "type": "text", "text": "I'll look at the file first." },
            { "type": "tool_use", "id": "toolu_read", "name": "read", "input": read_arguments() },
        ])
    );
    let read = tool_result(&bodies[1], "toolu_read");
    assert_eq!(read["is_error"], false);
    assert_eq!(read["content"], "1\tdef add(a, b):\n2\t    return a - b\n");

    // The third carries the edit and its result.
    let edit = tool_result(&bodies[2], "toolu_edit");
    assert_eq!(edit["is_error"], false, "{edit:#}");
    assert_eq!(
        bodies[2]["messages"][3]["content"][0]["input"],
        edit_arguments()
    );

    // The fourth carries the shell call, whose real output shows the fix.
    let shell = tool_result(&bodies[3], "toolu_shell");
    assert_eq!(shell["is_error"], false, "{shell:#}");
    assert!(
        shell["content"].as_str().unwrap().contains("return a + b"),
        "{shell:#}"
    );
    // ...and still the earlier results, in order.
    assert_eq!(bodies[3]["messages"].as_array().unwrap().len(), 7);
    assert_eq!(tool_result(&bodies[3], "toolu_read"), read);
}

#[tokio::test]
async fn without_yes_and_without_a_terminal_changes_are_denied() {
    let api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &[]).await;

    assert_success(&run);
    assert_eq!(project.source(), BUGGY_SOURCE);
    assert!(run.stderr.contains("--yes"), "{}", run.stderr);

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 4);
    // `read` needs no approval and ran.
    assert_eq!(tool_result(&bodies[1], "toolu_read")["is_error"], false);
    // The edit was denied, and the model is told so as the call's error.
    let edit = tool_result(&bodies[2], "toolu_edit");
    assert_eq!(edit["is_error"], true);
    let edit_text = edit["content"].as_str().unwrap();
    assert!(edit_text.contains("denied"), "{edit_text}");
    assert!(edit_text.contains("--yes"), "{edit_text}");
    // So was the shell command.
    let shell = tool_result(&bodies[3], "toolu_shell");
    assert_eq!(shell["is_error"], true);
    assert!(shell["content"].as_str().unwrap().contains("denied"));
}

#[tokio::test]
async fn a_rejected_key_fails_with_a_plain_message() {
    // The body echoes the key, as a proxy might: it must still not be shown.
    let rejection = ResponseTemplate::new(401).set_body_json(json!({
        "type": "error",
        "error": { "type": "authentication_error", "message": format!("invalid x-api-key {API_KEY}") },
    }));
    let api = FakeApi::start(Provider::Anthropic, vec![rejection]).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &["--yes"]).await;

    assert!(!run.status.success());
    assert_eq!(run.stdout, "");
    assert!(
        run.stderr.contains("did not accept the API key"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("ANTHROPIC_API_KEY"), "{}", run.stderr);
    assert!(!run.stderr.contains(API_KEY), "{}", run.stderr);
    assert_eq!(project.source(), BUGGY_SOURCE);
}

#[tokio::test]
async fn text_and_progress_lines_come_out_in_order() {
    let api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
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
async fn input_after_a_failed_turn_joins_the_pending_tool_results() {
    let overloaded = ResponseTemplate::new(529).set_body_json(json!({
        "type": "error",
        "error": { "type": "overloaded_error", "message": "Overloaded" },
    }));
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            response(
                message_start(10, 0, 0),
                vec![tool_block(0, "toolu_read", "read", &read_arguments())],
                message_end("tool_use", 5),
            ),
            overloaded,
            response(
                message_start(10, 0, 0),
                vec![text_block(0, &["Done."])],
                message_end("end_turn", 5),
            ),
        ],
    )
    .await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &[],
        stdin: Some("read math_utils.py\nplease continue\n"),
        output: Output::Separate,
    })
    .await;

    // The last turn succeeded, so the session as a whole did.
    assert_success(&run);
    assert!(run.stderr.contains("overloaded"), "{}", run.stderr);
    assert_eq!(run.stdout, "Done.\n");

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 3);
    assert_valid_history(&bodies[2]);
    // The new input sits in the same user message as the tool result,
    // after it, as the API requires.
    let messages = bodies[2]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    let last = &messages[2]["content"];
    assert_eq!(last[0]["type"], "tool_result");
    assert_eq!(last[0]["tool_use_id"], "toolu_read");
    assert_eq!(
        last[1],
        json!({ "type": "text", "text": "please continue" })
    );
}

#[tokio::test]
async fn an_empty_answer_leaves_a_valid_history() {
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            // A message with one empty text block and nothing else.
            response(
                message_start(10, 0, 0),
                vec![text_block(0, &[])],
                message_end("end_turn", 1),
            ),
            response(
                message_start(10, 0, 0),
                vec![text_block(0, &["Hello."])],
                message_end("end_turn", 2),
            ),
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
    assert_valid_history(&bodies[1]);
    // With the empty answer left out, both inputs form one user message.
    assert_eq!(
        bodies[1]["messages"],
        json!([{ "role": "user", "content": [
            { "type": "text", "text": "hi" },
            { "type": "text", "text": "hello?" },
        ] }])
    );
}

//! The real binary against a fake Anthropic Messages API.
//!
//! The streamed responses are written in the same wire shapes as the
//! provider's own tests (`yular-providers/tests/anthropic.rs`), which follow
//! Anthropic's streaming documentation.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;
use yular_protocol::{ApprovalDecision, Event, EventEnvelope, ToolStatus};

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
    // ...and still the earlier results, in order. Only the prompt cache
    // breakpoint, which moves to the newest block, has left it.
    assert_eq!(bodies[3]["messages"].as_array().unwrap().len(), 7);
    let mut earlier_read = read.clone();
    earlier_read
        .as_object_mut()
        .unwrap()
        .remove("cache_control");
    assert_eq!(tool_result(&bodies[3], "toolu_read"), &earlier_read);
}

#[tokio::test]
async fn shell_commands_do_not_see_the_provider_api_key() {
    // The binary runs with ANTHROPIC_API_KEY set; a command that lists its
    // environment must not hand that key to the model.
    let list_environment = if cfg!(windows) {
        "Get-ChildItem env: | ForEach-Object { $_.Name + '=' + $_.Value }"
    } else {
        "env"
    };
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            response(
                message_start(1, 0, 0),
                vec![tool_block(
                    0,
                    "toolu_env",
                    "shell",
                    &json!({ "command": list_environment }),
                )],
                message_end("tool_use", 1),
            ),
            response(
                message_start(1, 0, 0),
                vec![text_block(0, &["done"])],
                message_end("end_turn", 1),
            ),
        ],
    )
    .await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &["--yes"]).await;

    assert_success(&run);
    let bodies = api.request_bodies().await;
    let result = tool_result(&bodies[1], "toolu_env");
    assert_eq!(result["is_error"], false, "{result:#}");
    let listing = result["content"].as_str().unwrap();
    // The listing really is the environment: every platform has a PATH.
    assert!(listing.to_lowercase().contains("path="), "{listing}");
    assert!(!listing.contains(API_KEY), "{listing}");
    assert!(!listing.contains("ANTHROPIC_API_KEY"), "{listing}");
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
    // The first turn fails only once every attempt of its second call has
    // been refused.
    let mut script = vec![response(
        message_start(10, 0, 0),
        vec![tool_block(0, "toolu_read", "read", &read_arguments())],
        message_end("tool_use", 5),
    )];
    script.extend(std::iter::repeat_n(overloaded, 5));
    script.push(response(
        message_start(10, 0, 0),
        vec![text_block(0, &["Done."])],
        message_end("end_turn", 5),
    ));
    let api = FakeApi::start(Provider::Anthropic, script).await;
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
    assert_eq!(
        run.stderr.matches("retrying in 0s").count(),
        4,
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("gave up after 5 attempts"),
        "{}",
        run.stderr
    );
    assert_eq!(run.stdout, "Done.\n");

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 7);
    assert_valid_history(&bodies[6]);
    // The new input sits in the same user message as the tool result,
    // after it, as the API requires.
    let messages = bodies[6]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    let last = &messages[2]["content"];
    assert_eq!(last[0]["type"], "tool_result");
    assert_eq!(last[0]["tool_use_id"], "toolu_read");
    assert_eq!(
        last[1],
        json!({ "type": "text", "text": "please continue", "cache_control": { "type": "ephemeral" } })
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
            { "type": "text", "text": "hello?", "cache_control": { "type": "ephemeral" } },
        ] }])
    );
}

fn simple_answer(answer: &str) -> ResponseTemplate {
    response(
        message_start(1, 0, 0),
        vec![text_block(0, &[answer])],
        message_end("end_turn", 1),
    )
}

#[tokio::test]
async fn a_second_process_continues_saved_history_and_the_frozen_prompt() {
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            simple_answer("first answer"),
            simple_answer("second answer"),
        ],
    )
    .await;
    let project = Project::new();
    std::fs::write(
        project.path().join("AGENTS.md"),
        "Original project guidance.",
    )
    .unwrap();
    let first = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["first question"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&first);
    assert!(first.stderr.contains("Instructions:"));
    std::fs::write(
        project.path().join("AGENTS.md"),
        "Changed project guidance.",
    )
    .unwrap();
    let second = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--continue", "second question"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&second);
    assert!(second.stderr.contains("Resumed session"));
    assert!(second.stderr.contains("2 messages"));
    let bodies = api.request_bodies().await;
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 3);
    assert_eq!(
        bodies[1]["messages"][0]["content"][0]["text"],
        "first question"
    );
    assert_eq!(
        bodies[1]["messages"][1]["content"][0]["text"],
        "first answer"
    );
    assert_eq!(
        bodies[1]["messages"][2]["content"][0]["text"],
        "second question"
    );
    assert_eq!(bodies[0]["system"], bodies[1]["system"]);
    assert!(
        bodies[0]["system"]
            .to_string()
            .contains("Original project guidance.")
    );
}

#[tokio::test]
async fn session_listing_and_resume_by_suffix_work_without_loading_credentials() {
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![simple_answer("one"), simple_answer("two")],
    )
    .await;
    let project = Project::new();
    assert_success(&run_one_shot(&api, &project, &[]).await);
    std::fs::create_dir_all(project.config_dir()).unwrap();
    std::fs::write(
        project.config_dir().join("credentials.json"),
        "invalid credentials JSON",
    )
    .unwrap();
    let list = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["sessions"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&list);
    let suffix = list.stdout.split_whitespace().next().unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(list.stdout.contains("2 messages"));
    assert!(list.stdout.contains("fix the bug in math_utils.py"));
    let resumed = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--resume", suffix, "another question"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&resumed);
    assert!(resumed.stderr.contains(suffix));
    let list = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["sessions", "--all"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&list);
    assert!(list.stdout.contains("4 messages"), "{}", list.stdout);
    // `--all` names each session's directory the way yular prints every path:
    // inside the home directory it starts with `~`, so the user name is not
    // shown. The temporary directory is inside the home directory on Windows
    // (under the user's profile) but not on macOS or Linux, so the expected
    // spelling is worked out the same way rather than assumed.
    let cwd = yular_core::normalise_canonical_path(&project.path().canonicalize().unwrap());
    let expected = dirs::home_dir()
        .map(|home| yular_core::normalise_canonical_path(&home))
        .filter(|home| !home.as_os_str().is_empty())
        .and_then(|home| {
            cwd.strip_prefix(home)
                .ok()
                .map(std::path::Path::to_path_buf)
        })
        .map_or_else(
            || cwd.display().to_string(),
            |rest| format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        );
    assert!(
        list.stdout
            .lines()
            .any(|line| line.ends_with(&format!("  {expected}"))),
        "expected a row ending in {expected:?}, got:\n{}",
        list.stdout
    );
    assert_eq!(api.request_bodies().await.len(), 2);
}

#[tokio::test]
async fn ephemeral_sessions_leave_no_database_or_session_directory() {
    let api = FakeApi::start(Provider::Anthropic, vec![simple_answer("ok")]).await;
    let project = Project::new();
    assert_success(&run_one_shot(&api, &project, &["--ephemeral"]).await);
    assert!(!project.data_dir().exists());
    assert!(!project.config_dir().exists());
}

#[tokio::test]
async fn a_project_deny_rule_stops_a_tool_even_with_yes() {
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            response(
                message_start(1, 0, 0),
                vec![tool_block(0, "denied", "edit", &edit_arguments())],
                message_end("tool_use", 1),
            ),
            simple_answer("denied"),
        ],
    )
    .await;
    let project = Project::new();
    std::fs::create_dir(project.path().join(".yular")).unwrap();
    std::fs::write(
        project.path().join(".yular/permissions.toml"),
        "[[rule]]\neffect = \"deny\"\ntool = \"edit\"\npath = \"math_utils.py\"\n",
    )
    .unwrap();
    let run = run_one_shot(&api, &project, &["--yes"]).await;
    assert_success(&run);
    assert_eq!(project.source(), BUGGY_SOURCE);
    let bodies = api.request_bodies().await;
    assert_eq!(tool_result(&bodies[1], "denied")["is_error"], true);
    assert!(
        tool_result(&bodies[1], "denied")["content"]
            .as_str()
            .unwrap()
            .contains("denied by a rule")
    );
}

#[tokio::test]
async fn malformed_project_rules_fail_before_a_model_request() {
    let api = FakeApi::start(Provider::Anthropic, vec![]).await;
    let project = Project::new();
    std::fs::create_dir(project.path().join(".yular")).unwrap();
    std::fs::write(
        project.path().join(".yular/permissions.toml"),
        "[[rule]]\neffect = \"typo\"\n",
    )
    .unwrap();
    let run = run_one_shot(&api, &project, &["--yes"]).await;
    assert!(!run.status.success());
    assert!(run.stderr.contains("permissions.toml"));
    assert!(api.request_bodies().await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn ctrl_c_interrupts_a_running_turn_and_the_next_prompt_succeeds() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            simple_answer("discarded").set_delay(std::time::Duration::from_secs(10)),
            simple_answer("next succeeded"),
        ],
    )
    .await;
    let project = Project::new();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_yular"))
        .current_dir(project.path())
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env("ANTHROPIC_API_KEY", API_KEY)
        .env("ANTHROPIC_BASE_URL", api.uri())
        .env("YULAR_TEST_CONFIG_DIR", project.config_dir())
        .env("YULAR_TEST_DATA_DIR", project.data_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"first\n").await.unwrap();
    tokio::time::timeout(RUN_TIMEOUT, async {
        while api.request_bodies().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    kill(Pid::from_raw(child.id().unwrap() as i32), Signal::SIGINT).unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    tokio::time::timeout(RUN_TIMEOUT, async {
        loop {
            let mut line = String::new();
            assert!(stderr.read_line(&mut line).await.unwrap() > 0);
            if line.trim() == "interrupted" {
                break;
            }
        }
    })
    .await
    .unwrap();
    stdin.write_all(b"second\n/exit\n").await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "next succeeded\n"
    );
    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        bodies[1]["messages"][0]["content"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn the_two_tool_readme_example_has_matching_usage() {
    let mut script = fix_the_bug_script();
    // The example reads and edits, then answers, without the shell step.
    script.remove(2);
    let api = FakeApi::start(Provider::Anthropic, script).await;
    let project = Project::new();
    let run = run_one_shot(&api, &project, &["--yes"]).await;
    assert_success(&run);
    assert_eq!(project.source(), FIXED_SOURCE);
    let usage = run.stderr.lines().last().unwrap();
    assert_eq!(usage, "tokens: 230 input, 300 cached, 62 output");
    for (name, readme) in [
        ("README.md", include_str!("../../../../README.md")),
        ("README.tr.md", include_str!("../../../../README.tr.md")),
    ] {
        // Git on Windows checks text files out with CRLF line endings when
        // `core.autocrlf` is set, as it is on the CI runners, so the embedded
        // text is compared with its line endings made uniform.
        let readme = readme.replace("\r\n", "\n");
        for expected in [
            usage,
            "* read math_utils.py\n  done",
            "* edit math_utils.py\n  done",
        ] {
            assert!(
                readme.contains(expected),
                "{name} does not contain {expected:?}"
            );
        }
    }
    assert_eq!(api.request_bodies().await.len(), 3);
}

// ----- JSON output -----------------------------------------------------------

/// The model's text as text output shows it: each model call's text on its
/// own lines, because a progress line on stderr ends an unfinished line.
fn text_by_step(events: &[EventEnvelope]) -> String {
    let mut shown = String::new();
    let mut step = String::new();
    for envelope in events {
        match &envelope.event {
            Event::TextDelta { text } => step.push_str(text),
            Event::StepFinished { .. } if !step.is_empty() => {
                shown.push_str(&step);
                if !step.ends_with('\n') {
                    shown.push('\n');
                }
                step.clear();
            }
            _ => {}
        }
    }
    shown
}

/// The events of one kind, for counting or inspecting them.
fn events_of<'a>(events: &'a [EventEnvelope], kind: &str) -> Vec<&'a Event> {
    events
        .iter()
        .map(|envelope| &envelope.event)
        .filter(|event| serde_json::to_value(event).unwrap()["type"] == kind)
        .collect()
}

#[tokio::test]
async fn json_output_is_a_session_header_then_every_event_in_order() {
    let api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
    let project = Project::new();

    let run = run_one_shot(&api, &project, &["--json", "--yes"]).await;

    assert_success(&run);
    assert_eq!(project.source(), FIXED_SOURCE);
    // No progress lines for people: the events say it all.
    assert_eq!(run.stderr, "");
    let (header, events) = json_lines(&run.stdout);
    assert_eq!(header["protocol_version"], 3);
    assert_eq!(header["provider"], "anthropic");
    assert!(
        header["model"]
            .as_str()
            .is_some_and(|model| !model.is_empty())
    );
    assert_eq!(header["resumed"], false);
    assert_eq!(header["message_count"], 0);
    assert_eq!(header["warnings"], json!([]));
    let cwd = yular_core::normalise_canonical_path(&project.path().canonicalize().unwrap());
    assert_eq!(header["cwd"], cwd.display().to_string());

    for (envelope, seq) in events.iter().zip(1..) {
        assert_eq!(header["session_id"], envelope.session_id.as_str());
        assert_eq!(envelope.seq, seq, "{}", run.stdout);
    }
    assert!(matches!(events[0].event, Event::TurnStarted { .. }));
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 4, .. }
    ));
    assert_eq!(events_of(&events, "turn_finished").len(), 1);
    assert_eq!(events_of(&events, "step_finished").len(), 4);
    for id in ["toolu_read", "toolu_edit", "toolu_shell"] {
        let position = |wanted: &dyn Fn(&Event) -> bool| {
            events
                .iter()
                .position(|envelope| wanted(&envelope.event))
                .unwrap_or_else(|| panic!("an event missing for {id}: {}", run.stdout))
        };
        let requested =
            position(&|event| matches!(event, Event::ToolCallRequested { call } if call.id == id));
        let started = position(
            &|event| matches!(event, Event::ToolCallStarted { id: started } if started == id),
        );
        let finished = position(
            &|event| matches!(event, Event::ToolCallFinished { id: finished, status: ToolStatus::Ok, .. } if finished == id),
        );
        assert!(requested < started && started < finished);
    }

    // The same script as text: the text deltas are exactly what text output
    // prints on stdout.
    let text_api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
    let text_project = Project::new();
    let text_run = run_one_shot(&text_api, &text_project, &["--yes"]).await;
    assert_success(&text_run);
    assert_eq!(text_by_step(&events), text_run.stdout);
}

#[tokio::test]
async fn an_overloaded_provider_is_retried_with_a_progress_line_and_a_json_event() {
    let overloaded = || {
        ResponseTemplate::new(529).set_body_json(json!({
            "type": "error",
            "error": { "type": "overloaded_error", "message": "Overloaded" },
        }))
    };
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![overloaded(), simple_answer("Recovered.")],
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
    assert_eq!(
        run.stderr,
        "retrying in 0s (attempt 2 of 5): provider overloaded: Overloaded\n\
         tokens: 1 input, 0 cached, 1 output\n"
    );
    assert_eq!(api.request_bodies().await.len(), 2);

    let api = FakeApi::start(
        Provider::Anthropic,
        vec![overloaded(), simple_answer("Recovered.")],
    )
    .await;
    let project = Project::new();
    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--json", "hello"],
        stdin: None,
        output: Output::Separate,
    })
    .await;
    assert_success(&run);
    assert_eq!(run.stderr, "");
    let (header, events) = json_lines(&run.stdout);
    assert_eq!(header["protocol_version"], 3);
    let kinds: Vec<_> = events
        .iter()
        .map(|envelope| serde_json::to_value(&envelope.event).unwrap()["type"].clone())
        .collect();
    assert_eq!(
        kinds,
        [
            "turn_started",
            "retrying",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    assert_eq!(
        serde_json::to_value(&events[1].event).unwrap(),
        json!({
            "type": "retrying",
            "attempt": 1,
            "max_attempts": 5,
            "delay_ms": 0,
            "error": {
                "kind": { "type": "overloaded" },
                "message": "provider overloaded: Overloaded",
                "retry_after_ms": null,
            },
        })
    );
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 1, .. }
    ));
}

/// Anthropic's answer to a request too long for the model.
fn prompt_too_long() -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "prompt is too long: 215000 tokens > 200000 maximum",
        },
    }))
}

/// A saved session whose first answer is long, then a second run that
/// continues it with `args`, where the provider first refuses the request
/// as too long, then writes the summary, then answers.
async fn continue_into_an_overflow(args: &[&str]) -> (FakeApi, Run) {
    let long_answer = format!("first answer {}", "x".repeat(100_000));
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            simple_answer(&long_answer),
            prompt_too_long(),
            simple_answer("SUMMARY: the user asked a first question."),
            simple_answer("Recovered."),
        ],
    )
    .await;
    let project = Project::new();
    let first = run_one_shot(&api, &project, &[]).await;
    assert_success(&first);
    let mut all = vec!["--continue"];
    all.extend_from_slice(args);
    all.push("second question");
    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &all,
        stdin: None,
        output: Output::Separate,
    })
    .await;
    (api, run)
}

#[tokio::test]
async fn a_conversation_too_long_for_the_model_is_compacted_and_the_turn_succeeds() {
    let (api, run) = continue_into_an_overflow(&[]).await;
    assert_success(&run);
    // The summary is never shown as an answer.
    assert_eq!(run.stdout, "Recovered.\n");
    assert!(
        run.stderr.ends_with(
            "the conversation no longer fits in the model's context window; compacting it \
             (3 messages)…\n\
             compacted: 3 → 1 messages (tokens: 1 input, 0 cached, 1 output)\n\
             tokens: 1 input, 0 cached, 1 output\n"
        ),
        "{}",
        run.stderr
    );

    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 4);
    // The refused request held the whole history.
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 3);
    // The summary request: one message, no tools, the old part as text.
    let summary_request = &bodies[2];
    assert!(summary_request.get("tools").is_none());
    let messages = summary_request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    let prompt = messages[0]["content"][0]["text"].as_str().unwrap();
    assert!(prompt.contains("first answer xxx"), "{prompt}");
    // The same call again, with the summary in front of the new question.
    let retried = bodies[3]["messages"].as_array().unwrap();
    assert_eq!(retried.len(), 1);
    let content = retried[0]["content"].as_array().unwrap();
    let first_text = content[0]["text"].as_str().unwrap();
    assert!(first_text.starts_with("[Summary of the earlier conversation]"));
    assert!(first_text.contains("SUMMARY: the user asked a first question."));
    assert_eq!(content.last().unwrap()["text"], "second question");
    assert!(bodies[3].get("tools").is_some());
}

#[tokio::test]
async fn json_output_shows_the_compaction_events_of_a_recovered_turn() {
    let (_api, run) = continue_into_an_overflow(&["--json"]).await;
    assert_success(&run);
    assert_eq!(run.stderr, "");
    let (header, events) = json_lines(&run.stdout);
    assert_eq!(header["protocol_version"], 3);
    assert_eq!(header["message_count"], 2);
    let kinds: Vec<_> = events
        .iter()
        .map(|envelope| serde_json::to_value(&envelope.event).unwrap()["type"].clone())
        .collect();
    assert_eq!(
        kinds,
        [
            "turn_started",
            "compaction_started",
            "compaction_finished",
            "text_delta",
            "step_finished",
            "turn_finished"
        ]
    );
    assert_eq!(
        serde_json::to_value(&events[1].event).unwrap(),
        json!({"type": "compaction_started", "trigger": {"type": "recovery"}, "messages": 3})
    );
    assert_eq!(
        serde_json::to_value(&events[2].event).unwrap(),
        json!({
            "type": "compaction_finished",
            "trigger": {"type": "recovery"},
            "messages_before": 3,
            "messages_after": 1,
            "usage": {
                "input_tokens": 1,
                "output_tokens": 1,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
            },
        })
    );
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { steps: 1, .. }
    ));
}

#[tokio::test]
async fn json_output_runs_one_turn_per_line_of_input_after_one_header() {
    let api = FakeApi::start(
        Provider::Anthropic,
        vec![
            simple_answer("first answer"),
            simple_answer("second answer"),
        ],
    )
    .await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--json"],
        stdin: Some("first question\n\nsecond question\n"),
        output: Output::Separate,
    })
    .await;

    assert_success(&run);
    assert_eq!(run.stderr, "");
    // `json_lines` accepts only event envelopes after the first line, so the
    // header is there exactly once.
    let (_header, events) = json_lines(&run.stdout);
    for (envelope, seq) in events.iter().zip(1..) {
        assert_eq!(envelope.seq, seq, "{}", run.stdout);
    }
    let turns: Vec<u64> = events
        .iter()
        .filter_map(|envelope| match envelope.event {
            Event::TurnFinished { turn, .. } => Some(turn),
            _ => None,
        })
        .collect();
    assert_eq!(turns.len(), 2, "{}", run.stdout);
    assert!(turns[0] < turns[1]);
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
    assert_eq!(text_by_step(&events), "first answer\nsecond answer\n");
    assert_eq!(api.request_bodies().await.len(), 2);
}

#[tokio::test]
async fn json_output_denies_approvals_without_yes_and_shows_them_as_events() {
    let api = FakeApi::start(Provider::Anthropic, fix_the_bug_script()).await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &["--json", "-p", "fix the bug in math_utils.py"],
        stdin: None,
        output: Output::Separate,
    })
    .await;

    assert_success(&run);
    assert_eq!(project.source(), BUGGY_SOURCE);
    assert_eq!(run.stderr, "");
    let (_header, events) = json_lines(&run.stdout);
    let asked: Vec<(String, String)> = events_of(&events, "approval_requested")
        .into_iter()
        .map(|event| match event {
            Event::ApprovalRequested { request } => {
                (request.request_id.clone(), request.tool_use_id.clone())
            }
            _ => unreachable!(),
        })
        .collect();
    let asked_calls: Vec<&str> = asked.iter().map(|(_, call)| call.as_str()).collect();
    assert_eq!(asked_calls, ["toolu_edit", "toolu_shell"]);
    let answers = events_of(&events, "approval_resolved");
    assert_eq!(answers.len(), 2);
    for ((request_id, _), answer) in asked.iter().zip(answers) {
        let Event::ApprovalResolved {
            request_id: answered,
            decision: ApprovalDecision::Deny {
                reason: Some(reason),
            },
        } = answer
        else {
            panic!("not a denial: {answer:?}");
        };
        assert_eq!(answered, request_id);
        assert!(reason.contains("--yes"), "{reason}");
    }
    for id in ["toolu_edit", "toolu_shell"] {
        assert!(events.iter().any(|envelope| matches!(
            &envelope.event,
            Event::ToolCallFinished { id: finished, status: ToolStatus::Denied, .. } if finished == id
        )));
        assert!(!events.iter().any(|envelope| matches!(
            &envelope.event,
            Event::ToolCallStarted { id: started } if started == id
        )));
    }
    assert!(matches!(
        events.last().unwrap().event,
        Event::TurnFinished { .. }
    ));
}

#[tokio::test]
async fn json_output_reports_errors_before_the_session_opens_as_text() {
    let api = FakeApi::start(Provider::Anthropic, vec![]).await;
    let project = Project::new();
    std::fs::create_dir(project.path().join(".yular")).unwrap();
    std::fs::write(
        project.path().join(".yular/permissions.toml"),
        "[[rule]]\neffect = \"typo\"\n",
    )
    .unwrap();

    let run = run_one_shot(&api, &project, &["--json", "--yes"]).await;

    assert!(!run.status.success());
    assert_eq!(run.stdout, "");
    assert!(run.stderr.contains("permissions.toml"), "{}", run.stderr);
    assert!(api.request_bodies().await.is_empty());
}

#[tokio::test]
async fn without_a_terminal_a_plain_yular_keeps_the_line_mode() {
    let api = FakeApi::start(Provider::Anthropic, vec![simple_answer("Hello there.")]).await;
    let project = Project::new();

    let run = run_yular(Invocation {
        api: &api,
        project: &project,
        args: &[],
        stdin: Some("hi\n"),
        output: Output::Separate,
    })
    .await;

    assert_success(&run);
    // The answer as plain text, not painted by the terminal interface: no
    // escape sequences, no banner, no input box.
    assert_eq!(run.stdout, "Hello there.\n");
    assert!(!run.stderr.contains('\x1b'), "{:?}", run.stderr);
    assert!(!run.stderr.contains("yular v"), "{}", run.stderr);
    assert_eq!(api.request_bodies().await.len(), 1);
}

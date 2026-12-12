//! MCP servers from the user's `mcp.toml`, as the real binary handles them:
//! a configuration that cannot be used or a server that cannot start costs a
//! warning, never the session; commands that need no session start nothing;
//! and `yular mcp` reports on the servers.
//!
//! Only servers that fail are started here, so nothing outside the test is
//! run. A working server over pipes is tested in the CLI's unit tests.

use std::process::Stdio;

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::support::*;

/// A server whose program does not exist.
const BROKEN_SERVER: &str = "[servers.broken]\ncommand = \"boyle-bir-komut-yok\"\n";

/// A one-block streamed answer from the fake Anthropic API.
fn simple_answer(answer: &str) -> ResponseTemplate {
    let events = [
        json!({ "type": "message_start", "message": {
            "id": "msg_test", "type": "message", "role": "assistant", "content": [],
            "model": "claude-opus-5-5", "stop_reason": null, "stop_sequence": null,
            "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
        json!({ "type": "content_block_start", "index": 0,
                "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0,
                "delta": { "type": "text_delta", "text": answer } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta",
                "delta": { "stop_reason": "end_turn", "stop_sequence": null },
                "usage": { "output_tokens": 1 } }),
        json!({ "type": "message_stop" }),
    ];
    sse_response(&events)
}

/// Writes `mcp.toml` into the project's isolated configuration directory.
fn configure(project: &Project, contents: &str) {
    std::fs::create_dir_all(project.config_dir()).unwrap();
    std::fs::write(project.config_dir().join("mcp.toml"), contents).unwrap();
}

/// The names of the tools offered in a request to the model.
fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

/// Runs the binary with exactly these arguments (no `--provider`), with the
/// project's isolated directories and no credentials at all.
async fn run_command(project: &Project, args: &[&str]) -> Run {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_yular"))
        .args(args)
        .current_dir(project.path())
        .env("YULAR_TEST_CONFIG_DIR", project.config_dir())
        .env("YULAR_TEST_DATA_DIR", project.data_dir())
        .env("YULAR_TEST_NO_BROWSER", "1")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("start the yular binary")
        .wait_with_output();
    let output = tokio::time::timeout(RUN_TIMEOUT, output)
        .await
        .expect("yular did not finish in time: it hangs")
        .expect("wait for yular");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[tokio::test]
async fn a_configuration_that_is_not_toml_is_a_warning_and_the_session_still_runs() {
    let api = FakeApi::start(Provider::Anthropic, vec![simple_answer("Still here.")]).await;
    let project = Project::new();
    configure(&project, "[servers.docs\ncommand = ");

    let run = run_one_shot(&api, &project, &[]).await;

    assert_success(&run);
    assert_eq!(run.stdout, "Still here.\n");
    let first = run.stderr.lines().next().unwrap_or_default();
    assert!(first.starts_with("warning: "), "{}", run.stderr);
    assert!(
        first.contains("mcp.toml could not be used, so no MCP server was started"),
        "{}",
        run.stderr
    );
    assert!(!run.stderr.contains("Starting MCP"), "{}", run.stderr);
    assert_eq!(api.request_bodies().await.len(), 1);
}

#[tokio::test]
async fn a_server_that_cannot_start_is_a_warning_and_the_session_runs_without_it() {
    let api = FakeApi::start(Provider::Anthropic, vec![simple_answer("Still here.")]).await;
    let project = Project::new();
    configure(&project, BROKEN_SERVER);

    let run = run_one_shot(&api, &project, &[]).await;

    assert_success(&run);
    assert_eq!(run.stdout, "Still here.\n");
    let lines: Vec<&str> = run.stderr.lines().collect();
    assert_eq!(lines[0], "Starting MCP server: broken", "{}", run.stderr);
    assert!(
        lines[1].starts_with(
            "warning: MCP server `broken` failed to start: `boyle-bir-komut-yok` could not be run"
        ),
        "{}",
        run.stderr
    );
    let bodies = api.request_bodies().await;
    assert_eq!(bodies.len(), 1);
    let tools = tool_names(&bodies[0]);
    assert!(tools.iter().any(|name| name == "read"), "{tools:?}");
    assert!(!tools.iter().any(|name| name.contains("__")), "{tools:?}");
}

#[tokio::test]
async fn json_output_carries_mcp_warnings_in_its_header_and_keeps_stderr_quiet() {
    let api = FakeApi::start(Provider::Anthropic, vec![simple_answer("Still here.")]).await;
    let project = Project::new();
    configure(&project, BROKEN_SERVER);

    let run = run_one_shot(&api, &project, &["--json"]).await;

    assert_success(&run);
    assert_eq!(run.stderr, "");
    let (header, events) = json_lines(&run.stdout);
    let warnings = header["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{header}");
    assert!(
        warnings[0]
            .as_str()
            .unwrap()
            .starts_with("MCP server `broken` failed to start: "),
        "{header}"
    );
    assert!(!events.is_empty());
}

#[tokio::test]
async fn commands_that_need_no_session_start_no_mcp_server() {
    let project = Project::new();
    configure(&project, BROKEN_SERVER);
    for args in [
        &["auth"][..],
        &["sessions"],
        &["sessions", "--all"],
        &["login", "openai", "--paste-code"],
    ] {
        let run = run_command(&project, args).await;
        let output = format!("{}{}", run.stdout, run.stderr);
        assert!(!output.contains("MCP"), "{args:?}:\n{output}");
        assert!(
            !output.contains("boyle-bir-komut-yok"),
            "{args:?}:\n{output}"
        );
    }
}

#[tokio::test]
async fn yular_mcp_without_a_configuration_names_the_file_and_creates_nothing() {
    let project = Project::new();

    let run = run_command(&project, &["mcp"]).await;

    assert_success(&run);
    assert_eq!(run.stderr, "");
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{}", run.stdout);
    assert!(
        lines[0].starts_with("No MCP servers are configured: "),
        "{}",
        run.stdout
    );
    assert!(
        lines[0].ends_with("mcp.toml does not exist."),
        "{}",
        run.stdout
    );
    assert!(
        lines[1].starts_with("To add one, write a [servers.<name>] table"),
        "{}",
        run.stdout
    );
    assert!(!project.config_dir().exists());
    assert!(!project.data_dir().exists());
}

#[tokio::test]
async fn yular_mcp_lists_each_server_and_fails_when_one_did_not_start() {
    let project = Project::new();
    configure(
        &project,
        &format!("{BROKEN_SERVER}[servers.off]\ncommand = \"whatever\"\nenabled = false\n"),
    );

    let run = run_command(&project, &["mcp"]).await;

    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert_eq!(run.stderr, "Starting MCP server: broken\n");
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert!(lines[0].starts_with("MCP servers in "), "{}", run.stdout);
    assert!(lines[0].ends_with("mcp.toml:"), "{}", run.stdout);
    assert!(
        lines[1].starts_with("broken: failed to start: `boyle-bir-komut-yok` could not be run"),
        "{}",
        run.stdout
    );
    assert_eq!(lines.last(), Some(&"off: disabled (enabled = false)"));
    // Listing the servers opens no session database.
    assert!(!project.data_dir().exists());
}

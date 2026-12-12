//! The compiled binary, an isolated config/project, and loopback servers only.

use crate::claude_sign_in::*;
use crate::support::{RUN_TIMEOUT, Run, Script};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn command(server: &MockServer, config: &Path, cwd: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_yular"));
    command
        .current_dir(cwd)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("YULAR_TEST_OPENAI_ISSUER")
        .env_remove("YULAR_TEST_OPENAI_API_BASE")
        .env("YULAR_TEST_CONFIG_DIR", config)
        .env("YULAR_TEST_DATA_DIR", config.join("data"))
        .env("YULAR_TEST_ANTHROPIC_OAUTH_BASE", server.uri())
        .env("YULAR_TEST_NO_BROWSER", "1")
        .env("YULAR_TEST_RETRY_DELAY_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}
async fn finish(mut command: tokio::process::Command) -> Run {
    let output = tokio::time::timeout(RUN_TIMEOUT, command.spawn().unwrap().wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let run = Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    no_secrets(&run);
    run
}
fn no_secrets(run: &Run) {
    for secret in [ACCESS, REFRESH, NEW_ACCESS, NEW_REFRESH, "key-secret"] {
        assert!(!run.stdout.contains(secret), "{run:?}");
        assert!(!run.stderr.contains(secret), "{run:?}");
    }
}
async fn login_binary(server: &MockServer, config: &Path, cwd: &Path, key: bool) -> Run {
    let mut command = command(server, config, cwd);
    command.args(["login", "anthropic"]);
    if key {
        command.env("ANTHROPIC_API_KEY", "key-secret");
    }
    let mut child = command.spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut shown = String::new();
    let url = loop {
        let mut line = String::new();
        let count = tokio::time::timeout(RUN_TIMEOUT, stderr.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(count > 0, "no authorization URL: {shown}");
        shown.push_str(&line);
        if line.contains("/authorize?") {
            break line.trim().to_owned();
        }
    };
    let params = query(&url);
    assert_eq!(
        browser_return(&params, "bad-code", "other-attempt").await.0,
        400
    );
    assert_eq!(
        browser_return(&params, "the-code", &params["state"])
            .await
            .0,
        200
    );
    let mut tail = String::new();
    tokio::time::timeout(RUN_TIMEOUT, stderr.read_to_string(&mut tail))
        .await
        .unwrap()
        .unwrap();
    let output = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    shown.push_str(&tail);
    let run = Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: shown,
    };
    no_secrets(&run);
    run
}

#[tokio::test]
async fn login_status_notice_key_precedence_and_logout() {
    let server = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(ACCESS, REFRESH, 3600)),
    )
    .await;
    let run = login_binary(&server, config.path(), project.path(), true).await;
    assert!(run.status.success(), "{run:?}");
    for text in [
        "Signed in with Claude",
        "not sanctioned by Anthropic",
        "terms restrict",
        "limited or suspended",
        "block this route",
        "paid extra usage",
        "API key is the supported route",
        "not been tried against the live service",
        "ANTHROPIC_API_KEY is set",
    ] {
        assert!(run.stderr.contains(text), "missing {text}: {run:?}");
    }
    let run = login_binary(&server, config.path(), project.path(), false).await;
    assert!(run.status.success(), "{run:?}");
    assert!(!run.stderr.contains("Anthropic's terms"));
    let mut cmd = command(&server, config.path(), project.path());
    cmd.arg("auth");
    let run = finish(cmd).await;
    assert!(run.status.success(), "{run:?}");
    for text in [
        "Claude subscription sign-in: signed in",
        "can be renewed",
        "unsanctioned",
        FILE,
        "Anthropic with your Claude subscription sign-in",
    ] {
        assert!(run.stdout.contains(text), "{run:?}");
    }
    let count = server.received_requests().await.unwrap().len();
    let mut cmd = command(&server, config.path(), project.path());
    cmd.args(["logout", "anthropic", "--forget"]);
    let run = finish(cmd).await;
    assert!(run.status.success(), "{run:?}");
    assert!(run.stderr.contains("stored tokens were removed"));
    assert!(!config.path().join(FILE).exists());
    assert_eq!(server.received_requests().await.unwrap().len(), count);
}

#[tokio::test]
async fn api_key_wins_over_a_stored_sign_in_and_uses_its_own_base_url() {
    let subscription = MockServer::start().await;
    let api = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_credentials(config.path(), 0);
    answer_messages(&api, text_response()).await;
    let mut cmd = command(&subscription, config.path(), project.path());
    cmd.env("ANTHROPIC_API_KEY", "key-secret")
        .env("ANTHROPIC_BASE_URL", api.uri())
        .args(["--ephemeral", "--provider", "anthropic", "hello"]);
    let run = finish(cmd).await;
    assert!(run.status.success(), "{run:?}");
    assert!(run.stdout.contains("Hello"));
    assert!(!run.stderr.contains("Using Claude subscription"));
    assert!(subscription.received_requests().await.unwrap().is_empty());
    let requests = api.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["x-api-key"], "key-secret");
    assert!(!requests[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn expired_sign_in_refreshes_then_runs_a_real_tool_and_preserves_project_instructions() {
    let server = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_credentials(config.path(), 0);
    std::fs::write(
        project.path().join("AGENTS.md"),
        "Keep this exact project instruction.",
    )
    .unwrap();
    std::fs::write(project.path().join("sample.txt"), "example file contents").unwrap();
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(200).set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    let tool = sse(vec![
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"read-call","name":"mcp__read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"sample.txt\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ]);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(Script::new(vec![tool, text_response()]))
        .mount(&server)
        .await;
    let mut cmd = command(&server, config.path(), project.path());
    cmd.env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1").args([
        "--ephemeral",
        "--yes",
        "--provider",
        "anthropic",
        "read sample.txt",
    ]);
    let run = finish(cmd).await;
    assert!(run.status.success(), "{run:?}");
    assert!(run.stdout.contains("Hello"));
    assert!(run.stderr.contains("Using Claude subscription"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.url.path() == "/token").count(),
        1
    );
    let messages: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/v1/messages")
        .collect();
    assert_eq!(messages.len(), 2);
    let bodies: Vec<Value> = messages.iter().map(|r| r.body_json().unwrap()).collect();
    assert_eq!(bodies[0]["system"][0], json!({"type":"text","text":PREFIX}));
    assert!(
        bodies[0]["system"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Keep this exact project instruction.")
    );
    assert_eq!(bodies[0]["model"], "claude-opus-5-5");
    assert!(
        bodies[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"].as_str().unwrap().starts_with("mcp__"))
    );
    let history = bodies[1]["messages"].as_array().unwrap();
    let blocks: Vec<_> = history
        .iter()
        .flat_map(|m| m["content"].as_array().unwrap())
        .collect();
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "tool_use" && b["name"] == "mcp__read")
    );
    assert!(blocks.iter().any(|b| {
        b["type"] == "tool_result"
            && b["content"]
                .as_str()
                .is_some_and(|s| s.contains("example file contents"))
    }));
    assert_eq!(
        std::fs::read_to_string(project.path().join("sample.txt")).unwrap(),
        "example file contents"
    );
}

#[tokio::test]
async fn subscription_errors_have_specific_guidance_without_printing_secrets() {
    for (status, message, expected) in [
        (401, "token rejected", "yular login anthropic"),
        (403, "model unavailable", "does not have access"),
        (429, "too many requests", "temporarily rate limited"),
        (
            429,
            "usage_limit reached",
            "subscription usage limit reached",
        ),
        (
            400,
            "Third-party apps now draw from extra usage",
            "does not prove your plan is exhausted",
        ),
        (402, "billing restriction", "paid extra usage"),
        (418, "request refused", "HTTP 418"),
    ] {
        let server = MockServer::start().await;
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_credentials(config.path(), now());
        answer_messages(&server,ResponseTemplate::new(status).set_body_json(json!({"type":"error","error":{"type":"invalid_request_error","message":format!("{message} {ACCESS}")}}))).await;
        let mut cmd = command(&server, config.path(), project.path());
        cmd.args(["--ephemeral", "--provider", "anthropic", "hello"]);
        let run = finish(cmd).await;
        assert_eq!(run.status.code(), Some(1), "{run:?}");
        assert!(run.stderr.contains(expected), "{status}: {run:?}");
        assert!(!run.stderr.contains("HTTP 0"), "{run:?}");
        if matches!(status, 402 | 418) {
            assert_eq!(
                run.stderr.matches(&format!("HTTP {status}")).count(),
                1,
                "{run:?}"
            );
        }
    }
}

#[tokio::test]
async fn refresh_failure_and_corrupt_auth_report_the_anthropic_login_command() {
    let server = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_credentials(config.path(), 0);
    answer_token(
        &server,
        "refresh_token",
        ResponseTemplate::new(400)
            .set_body_json(json!({"error":"invalid_grant","description":REFRESH})),
    )
    .await;
    let mut cmd = command(&server, config.path(), project.path());
    cmd.args(["--ephemeral", "--provider", "anthropic", "hello"]);
    let run = finish(cmd).await;
    assert_eq!(run.status.code(), Some(1));
    assert!(run.stderr.contains("yular login anthropic"), "{run:?}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    std::fs::write(config.path().join(FILE), format!("{{{REFRESH}")).unwrap();
    let mut cmd = command(&server, config.path(), project.path());
    cmd.arg("auth");
    let run = finish(cmd).await;
    assert_eq!(run.status.code(), Some(1));
    assert!(run.stdout.contains("yular login anthropic"), "{run:?}");
    assert!(!run.stdout.contains("yular login openai` again"));
    let mut cmd = command(&server, config.path(), project.path());
    cmd.args(["logout", "anthropic"]);
    assert!(finish(cmd).await.status.success());
}

async fn paste_login_binary(server: &MockServer, config: &Path, cwd: &Path, mode: &str) -> Run {
    use tokio::io::AsyncWriteExt;
    let mut command = command(server, config, cwd);
    command
        .args(["login", "anthropic", "--paste-code"])
        .stdin(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut shown = String::new();
    let params = loop {
        let mut line = String::new();
        assert!(
            tokio::time::timeout(RUN_TIMEOUT, stderr.read_line(&mut line))
                .await
                .unwrap()
                .unwrap()
                > 0,
            "{shown}"
        );
        shown.push_str(&line);
        if line.contains("/authorize?") {
            break query(line.trim());
        }
    };
    assert_eq!(
        params["redirect_uri"],
        "https://console.anthropic.com/oauth/code/callback"
    );
    let pasted = match mode {
        "wrong state" => "pasted-code-secret#wrong-attempt".into(),
        "malformed" => "malformed-paste-secret".into(),
        _ => format!("pasted-code-secret#{}", params["state"]),
    };
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(format!("{pasted}\n").as_bytes())
        .await
        .unwrap();
    drop(stdin);
    let mut tail = String::new();
    tokio::time::timeout(RUN_TIMEOUT, stderr.read_to_string(&mut tail))
        .await
        .unwrap()
        .unwrap();
    let output = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    shown.push_str(&tail);
    let run = Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: shown,
    };
    no_secrets(&run);
    assert!(
        !run.stderr.contains("pasted-code-secret"),
        "pasted code was echoed"
    );
    assert!(
        !run.stdout.contains("pasted-code-secret"),
        "pasted code was echoed"
    );
    assert!(
        !run.stderr.contains("malformed-paste-secret"),
        "malformed paste was echoed"
    );
    assert!(
        !run.stdout.contains("malformed-paste-secret"),
        "malformed paste was echoed"
    );
    run
}

#[tokio::test]
async fn pasted_sign_in_completes_without_a_callback_and_without_echoing_the_code() {
    let server = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(ACCESS, REFRESH, 3600)),
    )
    .await;
    let run = paste_login_binary(&server, config.path(), project.path(), "valid").await;
    assert!(run.status.success(), "{run:?}");
    assert!(run.stderr.contains("input is hidden"));
    assert!(run.stderr.contains("Signed in with Claude"));
    assert!(run.stderr.contains("not sanctioned by Anthropic"));
    assert!(config.path().join(FILE).exists());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].body_json::<Value>().unwrap()["code"],
        "pasted-code-secret"
    );
}

#[tokio::test]
async fn pasted_sign_in_errors_never_echo_the_value_or_save_tokens() {
    for mode in ["wrong state", "malformed", "exchange failure"] {
        let server = MockServer::start().await;
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        answer_token(
            &server,
            "authorization_code",
            ResponseTemplate::new(400)
                .set_body_json(json!({"error":"invalid_grant","description":"pasted-code-secret"})),
        )
        .await;
        let run = paste_login_binary(&server, config.path(), project.path(), mode).await;
        assert_eq!(run.status.code(), Some(1), "{mode}: {run:?}");
        assert!(run.stderr.contains("yular login anthropic --paste-code"));
        assert!(!config.path().join(FILE).exists());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            usize::from(mode == "exchange failure")
        );
    }
}

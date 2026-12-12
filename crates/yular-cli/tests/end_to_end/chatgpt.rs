//! The real binary with a ChatGPT sign-in, against a local imitation of
//! OpenAI's sign-in server and Responses API (see `sign_in.rs`).
//!
//! The binary is pointed at the mock and at a temporary configuration
//! directory through environment variables that only debug builds read.

use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use crate::sign_in::*;
use crate::support::*;

/// Every secret the tests hand out. None may ever be printed.
const SECRETS: [&str; 4] = ["access-old", "refresh-old", "access-new", "refresh-new"];

// ----- Running the binary ------------------------------------------------------

/// The binary, set up for the sign-in path: no API keys, the mock's
/// endpoints, `config_dir` as the configuration directory, no browser.
fn yular(mock: &MockSignIn, config_dir: &Path, cwd: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_yular"));
    command
        .current_dir(cwd)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env("YULAR_TEST_CONFIG_DIR", config_dir)
        .env("YULAR_TEST_DATA_DIR", config_dir.join("test-data"))
        .env("YULAR_TEST_OPENAI_ISSUER", mock.issuer())
        .env("YULAR_TEST_OPENAI_API_BASE", mock.api_base())
        .env("YULAR_TEST_NO_BROWSER", "1")
        .env("YULAR_TEST_RETRY_DELAY_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Runs a prepared command to the end.
async fn finish(mut command: tokio::process::Command) -> Run {
    let child = command.spawn().expect("start the yular binary");
    let output = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output())
        .await
        .expect("yular did not finish in time: it hangs")
        .expect("wait for yular");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The account's email as yular prints it.
const MASKED_EMAIL: &str = "u…@example.com";

/// Checks that no token, and not the full email address, was printed.
fn assert_no_secrets(run: &Run) {
    for secret in SECRETS.iter().chain([&EMAIL]) {
        assert!(
            !run.stdout.contains(secret),
            "{secret} in stdout:\n{}",
            run.stdout
        );
        assert!(
            !run.stderr.contains(secret),
            "{secret} in stderr:\n{}",
            run.stderr
        );
    }
}

/// Writes a stored sign-in into `config_dir`, as `yular login` would have.
fn write_sign_in(mock: &MockSignIn, config_dir: &Path, saved_at: u64) {
    std::fs::create_dir_all(config_dir).unwrap();
    let file = credentials_file(&mock.issuer(), "access-old", "refresh-old", saved_at);
    std::fs::write(config_dir.join("credentials.json"), file.to_string()).unwrap();
}

fn read_sign_in(config_dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(config_dir.join("credentials.json")).unwrap())
        .unwrap()
}

// ----- The scripted model ------------------------------------------------------

fn text_delta(delta: &str) -> Value {
    json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
            "content_index": 0, "delta": delta, "sequence_number": 1 })
}

fn message_item(text: &str) -> Value {
    json!({ "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
            "content": [{ "type": "output_text", "text": text, "annotations": [] }] })
}

/// A function call as the model makes it on this route: in yular's
/// namespace.
fn namespaced_call(call_id: &str, name: &str, arguments: &Value) -> Value {
    json!({ "id": format!("fc_{call_id}"), "type": "function_call", "status": "completed",
            "call_id": call_id, "name": name, "namespace": "yular",
            "arguments": arguments.to_string() })
}

fn completed(output: Vec<Value>) -> Value {
    json!({ "type": "response.completed", "sequence_number": 99, "response": {
        "id": "resp_1", "object": "response", "status": "completed", "error": null,
        "incomplete_details": null, "output": output, "store": false,
        "usage": { "input_tokens": 100, "output_tokens": 10, "total_tokens": 110,
                   "input_tokens_details": { "cached_tokens": 0 } } } })
}

/// Read, edit, shell, then the final answer.
fn fix_the_bug_script() -> Vec<ResponseTemplate> {
    vec![
        sse_response(&[
            text_delta("I'll look at the file first."),
            completed(vec![
                message_item("I'll look at the file first."),
                namespaced_call("call_read", "read", &read_arguments()),
            ]),
        ]),
        sse_response(&[completed(vec![namespaced_call(
            "call_edit",
            "edit",
            &edit_arguments(),
        )])]),
        sse_response(&[completed(vec![namespaced_call(
            "call_shell",
            "shell",
            &shell_arguments(),
        )])]),
        sse_response(&[
            text_delta(FINAL_ANSWER),
            completed(vec![message_item(FINAL_ANSWER)]),
        ]),
    ]
}

async fn mount_model(mock: &MockSignIn, responses: Vec<ResponseTemplate>) {
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(Script::new(responses))
        .mount(&mock.server)
        .await;
}

// ----- Tests -------------------------------------------------------------------

#[tokio::test]
async fn fixes_the_bug_with_a_chatgpt_sign_in() {
    let mock = MockSignIn::start().await;
    let project = Project::new();
    let config = tempfile::tempdir().unwrap();
    // Saved two hours ago: the access token has expired and must be renewed
    // before the first request.
    write_sign_in(&mock, config.path(), now() - 7200);
    mock.on_refresh(ResponseTemplate::new(200).set_body_json(json!({
        "access_token": "access-new", "refresh_token": "refresh-new",
        "token_type": "Bearer", "expires_in": 3600, "scope": ALL_SCOPES,
    })))
    .await;
    mount_model(&mock, fix_the_bug_script()).await;

    // No --provider and no API key: the sign-in is the automatic choice.
    let mut command = yular(&mock, config.path(), project.path());
    command.args(["--yes", "fix the bug in math_utils.py"]);
    let run = finish(command).await;

    assert_success(&run);
    assert_no_secrets(&run);
    assert_eq!(project.source(), FIXED_SOURCE);
    assert_eq!(
        run.stdout,
        format!("I'll look at the file first.\n{FINAL_ANSWER}\n")
    );
    let first_line = run.stderr.lines().next().unwrap();
    assert_eq!(
        first_line,
        format!(
            "Using ChatGPT plan ({MASKED_EMAIL}). Manage usage: https://chatgpt.com/settings/usage"
        )
    );
    assert!(
        run.stderr.contains("* edit math_utils.py"),
        "{}",
        run.stderr
    );

    // One refresh, written back to the file.
    let refreshes = mock.token_forms().await;
    assert_eq!(refreshes.len(), 1);
    assert_eq!(refreshes[0]["grant_type"], "refresh_token");
    assert_eq!(refreshes[0]["refresh_token"], "refresh-old");
    let tokens = &read_sign_in(config.path())["openai_chatgpt"]["tokens"];
    assert_eq!(tokens["access_token"], "access-new");
    assert_eq!(tokens["refresh_token"], "refresh-new");

    let requests = mock.responses_requests().await;
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(
            request.headers.get("authorization").unwrap(),
            "Bearer access-new"
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], "gpt-6.2-sol");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert!(body.get("max_output_tokens").is_none(), "{body:#}");
        assert!(body.get("previous_response_id").is_none(), "{body:#}");
        assert!(body["instructions"].is_string());
        let tools = &body["tools"];
        assert_eq!(tools.as_array().unwrap().len(), 1);
        assert_eq!(tools[0]["type"], "namespace");
        assert_eq!(tools[0]["name"], "yular");
        let names: Vec<&str> = tools[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["read", "write", "edit", "shell"]);
        for item in body["input"].as_array().unwrap() {
            assert_ne!(item["role"], "system");
            if item["type"] == "function_call" {
                assert_eq!(item["namespace"], "yular", "{item:#}");
            }
        }
    }
    // The tool results went back to the model.
    let last: Value = serde_json::from_slice(&requests[3].body).unwrap();
    let shell_output = last["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == "call_shell")
        .unwrap();
    assert!(
        shell_output["output"]
            .as_str()
            .unwrap()
            .contains("return a + b")
    );
}

#[tokio::test]
async fn an_api_key_takes_precedence_over_the_sign_in() {
    let mock = MockSignIn::start().await;
    let project = Project::new();
    let config = tempfile::tempdir().unwrap();
    write_sign_in(&mock, config.path(), now());
    let api = FakeApi::start(
        Provider::OpenAi,
        vec![sse_response(&[
            text_delta("Hi."),
            completed(vec![message_item("Hi.")]),
        ])],
    )
    .await;

    let mut command = yular(&mock, config.path(), project.path());
    command
        .env("OPENAI_API_KEY", API_KEY)
        .env("OPENAI_BASE_URL", api.uri())
        .args(["--provider", "openai", "say hi"]);
    let run = finish(command).await;

    assert_success(&run);
    assert!(!run.stderr.contains("ChatGPT"), "{}", run.stderr);
    assert!(mock.responses_requests().await.is_empty());
    assert_eq!(
        api.first_request()
            .await
            .headers
            .get("authorization")
            .unwrap(),
        &format!("Bearer {API_KEY}")
    );
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_renewed_asks_to_sign_in_again() {
    let mock = MockSignIn::start().await;
    let project = Project::new();
    let config = tempfile::tempdir().unwrap();
    write_sign_in(&mock, config.path(), now() - 7200);
    mock.on_refresh(ResponseTemplate::new(400).set_body_json(json!({
        "error": "invalid_grant", "error_description": "refresh token expired"
    })))
    .await;
    mount_model(&mock, fix_the_bug_script()).await;

    let mut command = yular(&mock, config.path(), project.path());
    command.args(["--yes", "--provider", "openai", "fix the bug"]);
    let run = finish(command).await;

    assert!(!run.status.success());
    assert_no_secrets(&run);
    assert!(
        run.stderr
            .contains("Run `yular login openai` to sign in again"),
        "{}",
        run.stderr
    );
    assert!(mock.responses_requests().await.is_empty());
    assert_eq!(project.source(), BUGGY_SOURCE);

    // The unusable tokens are gone, so the next run says there is nothing to
    // use instead of trying again.
    let mut command = yular(&mock, config.path(), project.path());
    command.arg("fix the bug");
    let run = finish(command).await;
    assert!(!run.status.success());
    assert!(
        run.stderr.contains("no credentials found"),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn auth_reports_absurd_or_damaged_credentials_without_a_panic_or_a_leak() {
    let mock = MockSignIn::start().await;
    let project = Project::new();
    let config = tempfile::tempdir().unwrap();
    let path = config.path().join("credentials.json");
    for (field, value) in [
        ("expires_in", json!(u64::MAX)),
        ("saved_at", json!(u64::MAX)),
        // A token where a number belongs.
        ("expires_in", json!("access-old")),
    ] {
        let mut file = credentials_file(&mock.issuer(), "access-old", "refresh-old", now());
        file["openai_chatgpt"]["tokens"][field] = value;
        std::fs::write(&path, file.to_string()).unwrap();

        let mut command = yular(&mock, config.path(), project.path());
        command.arg("auth");
        let run = finish(command).await;

        // An error exit with a message, not a panic (exit code 101).
        assert_eq!(run.status.code(), Some(1), "{field}: {run:?}");
        assert!(run.stdout.contains("is damaged"), "{field}: {}", run.stdout);
        assert!(!run.stderr.contains("panicked"), "{field}: {}", run.stderr);
        assert_no_secrets(&run);
    }
}

#[tokio::test]
async fn login_status_and_logout() {
    let mock = MockSignIn::start().await;
    let project = Project::new();
    let config = tempfile::tempdir().unwrap();

    // ----- yular login openai
    let mut command = yular(&mock, config.path(), project.path());
    command.args(["login", "openai"]);
    let mut child = command.spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());

    // Read until the authorization URL appears, as the user would see it.
    let mut shown = String::new();
    let url = loop {
        let mut line = String::new();
        let read = tokio::time::timeout(RUN_TIMEOUT, stderr.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(read > 0, "yular ended before showing a URL:\n{shown}");
        shown.push_str(&line);
        if line.contains("/api/accounts/authorize?") {
            break line.trim().to_owned();
        }
    };
    assert!(shown.starts_with("Continue with ChatGPT"), "{shown}");
    let params = query(&url);
    assert_eq!(params["client_id"], "dynamic_agent_client");
    assert_eq!(params["agent_name_hint"], "yular");

    // OpenAI's side: the browser signs in and comes back with a code.
    let id_token = sign(&id_claims(
        &mock.issuer(),
        ISSUED_CLIENT_ID,
        &params["nonce"],
    ));
    mock.on_code_exchange(ResponseTemplate::new(200).set_body_json(token_response(
        &id_token,
        "access-old",
        "refresh-old",
        ALL_SCOPES,
    )))
    .await;
    // This is a local browser imitation, so system proxy settings must
    // never send the callback to a different server.
    let callback = reqwest::Url::parse_with_params(
        &params["redirect_uri"],
        &[
            ("code", "the-code"),
            ("state", &params["state"]),
            ("client_id", ISSUED_CLIENT_ID),
            ("scope", ALL_SCOPES),
        ],
    )
    .unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(callback)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let page = response.text().await.unwrap();
    assert_eq!(status, 200);
    assert!(page.contains("signed in"), "{page}");

    let mut rest = String::new();
    stderr.read_to_string(&mut rest).await.unwrap();
    let exit = tokio::time::timeout(RUN_TIMEOUT, child.wait())
        .await
        .unwrap()
        .unwrap();
    let login = Run {
        status: exit,
        stdout: String::new(),
        stderr: shown + &rest,
    };
    assert_success(&login);
    assert_no_secrets(&login);
    assert!(
        login
            .stderr
            .contains(&format!("Signed in with ChatGPT as {MASKED_EMAIL}")),
        "{}",
        login.stderr
    );
    assert!(
        login.stderr.contains("You're using your ChatGPT plan"),
        "{}",
        login.stderr
    );
    let saved = read_sign_in(config.path());
    assert_eq!(saved["openai_chatgpt"]["client_id"], ISSUED_CLIENT_ID);
    assert!(config.path().join("host-id").exists());

    // ----- yular auth
    let mut command = yular(&mock, config.path(), project.path());
    command.arg("auth");
    let status = finish(command).await;
    assert_success(&status);
    assert_no_secrets(&status);
    assert!(
        status
            .stdout
            .contains(&format!("signed in as {MASKED_EMAIL}")),
        "{}",
        status.stdout
    );
    assert!(status.stdout.contains("API key: not set (OPENAI_API_KEY)"));
    assert!(
        status
            .stdout
            .contains("Without --provider, yular uses: OpenAI with your ChatGPT sign-in"),
        "{}",
        status.stdout
    );

    // ----- yular logout openai
    let mut command = yular(&mock, config.path(), project.path());
    command.args(["logout", "openai"]);
    let logout = finish(command).await;
    assert_success(&logout);
    assert!(
        logout.stderr.contains("revoked and removed"),
        "{}",
        logout.stderr
    );
    let revocations = mock.forms("/oauth/revoke").await;
    assert_eq!(revocations.len(), 1);
    assert_eq!(revocations[0]["token"], "refresh-old");
    let text = std::fs::read_to_string(config.path().join("credentials.json")).unwrap();
    assert!(!text.contains("access-old") && !text.contains("refresh-old"));

    let mut command = yular(&mock, config.path(), project.path());
    command.arg("auth");
    let status = finish(command).await;
    assert!(status.stdout.contains("signed out"), "{}", status.stdout);

    // ----- yular logout openai --forget
    let mut command = yular(&mock, config.path(), project.path());
    command.args(["logout", "openai", "--forget"]);
    assert_success(&finish(command).await);
    assert!(!config.path().join("credentials.json").exists());
    assert!(config.path().join("host-id").exists());
}

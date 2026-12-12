//! Shared machinery for the end-to-end tests: a scripted fake model server,
//! a scratch project directory, and a way to run the real `yular` binary.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

/// The dummy API key every test uses. It must never show up in output.
pub const API_KEY: &str = "test-key-0123456789-do-not-print";

/// The file the "fix the bug" scenario works on.
pub const BUGGY_FILE: &str = "math_utils.py";
/// Its content before the fix. `\n` line endings on every platform: the test
/// writes the file itself, so nothing converts them.
pub const BUGGY_SOURCE: &str = "def add(a, b):\n    return a - b\n";
/// Its content after the fix.
pub const FIXED_SOURCE: &str = "def add(a, b):\n    return a + b\n";

/// The text the scripted model ends with in the "fix the bug" scenario.
pub const FINAL_ANSWER: &str = "Fixed: `add` now returns a + b.";

/// The shell command the scripted model runs. `cat` exists in bash and sh,
/// and PowerShell (both 5.1 and 7 on Windows) has it as an alias of
/// `Get-Content`, so the same command works with whichever shell the tool
/// picks.
pub const SHELL_COMMAND: &str = "cat math_utils.py";

/// How long one run of the binary may take before the test gives up. Far
/// more than a run needs; it exists so that a hang fails the test instead of
/// blocking CI forever.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// Which provider a test drives, and the provider-specific details of
/// reaching it.
#[derive(Debug, Clone, Copy)]
pub enum Provider {
    /// The Anthropic Messages API.
    Anthropic,
    /// The OpenAI Responses API.
    OpenAi,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Provider::Anthropic => "/v1/messages",
            Provider::OpenAi => "/v1/responses",
        }
    }

    fn key_var(self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
        }
    }

    fn base_url_var(self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_BASE_URL",
            Provider::OpenAi => "OPENAI_BASE_URL",
        }
    }
}

/// Answers the requests to the model endpoint with a fixed list of
/// responses, one per request, in order.
pub struct Script(Mutex<VecDeque<ResponseTemplate>>);

impl Script {
    /// A script that plays `responses` in order.
    pub fn new(responses: Vec<ResponseTemplate>) -> Self {
        Self(Mutex::new(responses.into()))
    }
}

impl Respond for Script {
    fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            // A request the script did not plan for is a bug in yular or in
            // the test; a status no provider maps to "retry" makes it fail
            // loudly.
            .unwrap_or_else(|| {
                ResponseTemplate::new(418).set_body_string("the test script has no more responses")
            })
    }
}

/// A local fake of a provider's API that plays a script.
pub struct FakeApi {
    server: MockServer,
    provider: Provider,
}

impl FakeApi {
    /// Starts a server that answers the provider's endpoint with `responses`.
    pub async fn start(provider: Provider, responses: Vec<ResponseTemplate>) -> Self {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(provider.endpoint()))
            .respond_with(Script::new(responses))
            .mount(&server)
            .await;
        Self { server, provider }
    }

    /// The server's address.
    // Only the sign-in tests use it, and they exist in debug builds only.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn uri(&self) -> String {
        self.server.uri()
    }

    /// The JSON bodies of every request the server received, in order.
    pub async fn request_bodies(&self) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .expect("request recording is on by default")
            .iter()
            .map(|request| {
                serde_json::from_slice(&request.body).expect("every request body is JSON")
            })
            .collect()
    }

    /// The headers of the first request, for checking authentication.
    pub async fn first_request(&self) -> wiremock::Request {
        self.server
            .received_requests()
            .await
            .expect("request recording is on by default")
            .into_iter()
            .next()
            .expect("at least one request")
    }
}

/// A server-sent-event response, the way both APIs stream.
pub fn sse_response(events: &[Value]) -> ResponseTemplate {
    let mut body = String::new();
    for event in events {
        let name = event["type"].as_str().expect("every event has a type");
        body.push_str(&format!("event: {name}\ndata: {event}\n\n"));
    }
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// A temporary project directory holding the buggy file.
pub struct Project {
    dir: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Project {
    /// Creates the directory and writes the buggy file into it.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        std::fs::write(dir.path().join(BUGGY_FILE), BUGGY_SOURCE).expect("write the buggy file");
        Self {
            dir,
            state: tempfile::tempdir().unwrap(),
        }
    }

    /// Where the directory is.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Isolated configuration shared across runs in this project.
    pub fn config_dir(&self) -> PathBuf {
        self.state.path().join("config")
    }

    /// Isolated data shared across runs in this project.
    pub fn data_dir(&self) -> PathBuf {
        self.state.path().join("data")
    }

    /// The buggy file's current content.
    pub fn source(&self) -> String {
        std::fs::read_to_string(self.dir.path().join(BUGGY_FILE)).expect("read the buggy file")
    }
}

/// How a run of the binary ended.
#[derive(Debug)]
pub struct Run {
    /// The exit status.
    pub status: ExitStatus,
    /// Everything written to stdout (empty with [`Output::Combined`]).
    pub stdout: String,
    /// Everything written to stderr (empty with [`Output::Combined`]).
    pub stderr: String,
}

/// Where the binary's output goes.
pub enum Output {
    /// Stdout and stderr to separate pipes.
    Separate,
    /// Stdout and stderr both appended to this one file, the way a terminal
    /// shows them, so their relative order can be checked.
    Combined(PathBuf),
}

/// Everything about one run of the binary.
pub struct Invocation<'a> {
    /// The fake API to talk to; it also decides the provider.
    pub api: &'a FakeApi,
    /// The directory to run in.
    pub project: &'a Project,
    /// Arguments after `--provider <name>`.
    pub args: &'a [&'a str],
    /// Lines written to the binary's stdin (a pipe, so never a terminal).
    /// `None` gives it no stdin at all.
    pub stdin: Option<&'a str>,
    /// Where the output goes.
    pub output: Output,
}

/// Runs the real `yular` binary against the fake API.
pub async fn run_yular(invocation: Invocation<'_>) -> Run {
    let provider = invocation.api.provider;
    // yular reads the stored ChatGPT sign-in at startup even when an API key
    // is set. An empty configuration directory keeps a real sign-in on the
    // developer's machine out of these tests.

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_yular"));
    command
        .env("YULAR_TEST_CONFIG_DIR", invocation.project.config_dir())
        .env("YULAR_TEST_DATA_DIR", invocation.project.data_dir())
        // Temporary errors are retried without waiting, so a test of one
        // does not take seconds.
        .env("YULAR_TEST_RETRY_DELAY_MS", "0")
        .args(invocation.args)
        .current_dir(invocation.project.path())
        // Real keys or servers from the developer's environment must never
        // be used; only the fake API, with the dummy key, is reachable.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env(provider.key_var(), API_KEY)
        .env(provider.base_url_var(), invocation.api.server.uri())
        // Kill the binary if the test gives up on it.
        .kill_on_drop(true);

    if invocation.args.first() != Some(&"sessions") {
        command.arg("--provider").arg(provider.name());
    }

    match &invocation.output {
        Output::Separate => {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        Output::Combined(file) => {
            let out = std::fs::File::create(file).expect("create the output file");
            let err = out.try_clone().expect("share the output file");
            command.stdout(Stdio::from(out)).stderr(Stdio::from(err));
        }
    }
    command.stdin(if invocation.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });

    let mut child = command.spawn().expect("start the yular binary");
    if let Some(lines) = invocation.stdin {
        let mut stdin = child.stdin.take().expect("a stdin pipe");
        stdin
            .write_all(lines.as_bytes())
            .await
            .expect("write to stdin");
        // Dropping the pipe closes it, which the binary sees as end of input.
        drop(stdin);
    }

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

/// Runs `yular --yes "<prompt>"` with separate stdout and stderr.
pub async fn run_one_shot(api: &FakeApi, project: &Project, extra_args: &[&str]) -> Run {
    let mut args = vec!["fix the bug in math_utils.py"];
    args.extend_from_slice(extra_args);
    run_yular(Invocation {
        api,
        project,
        args: &args,
        stdin: None,
        output: Output::Separate,
    })
    .await
}

/// Checks that a run succeeded, showing its output if it did not.
pub fn assert_success(run: &Run) {
    assert!(
        run.status.success(),
        "yular failed with {}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
}

/// The stdout of a `--json` run, split into its session header and the events
/// after it. Fails unless every line is one JSON object ending in `\n`, the
/// first is the header and every other one is an event envelope.
pub fn json_lines(stdout: &str) -> (Value, Vec<yular_protocol::EventEnvelope>) {
    assert!(stdout.ends_with('\n'), "{stdout}");
    let mut lines = stdout.lines();
    let header: Value =
        serde_json::from_str(lines.next().expect("a session header")).expect("the header is JSON");
    assert_eq!(header["type"], "session", "{header}");
    let events = lines
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("not an event envelope ({error}): {line}"))
        })
        .collect();
    (header, events)
}

/// The arguments of the scripted call to `read`.
pub fn read_arguments() -> Value {
    serde_json::json!({ "path": BUGGY_FILE })
}

/// The arguments of the scripted call to `edit`.
pub fn edit_arguments() -> Value {
    serde_json::json!({
        "path": BUGGY_FILE,
        "old_string": "return a - b",
        "new_string": "return a + b",
    })
}

/// The arguments of the scripted call to `shell`.
pub fn shell_arguments() -> Value {
    serde_json::json!({ "command": SHELL_COMMAND })
}

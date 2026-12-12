//! Real server processes over real stdio pipes.
//!
//! This test binary is also the fake MCP server it starts: run with
//! [`SERVER_FLAG`] as its first argument it serves MCP on stdin and stdout
//! instead of running the tests. That keeps the tests hermetic on every
//! platform, with no Node or Python needed. It has its own `main` (the
//! target sets `harness = false`) because the standard test harness would
//! print its own lines to stdout, which belongs to the protocol.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use yular_mcp::{McpConfig, ServerConfig, ServerStatus, connect};
use yular_tools::{ToolContext, ToolOutput};

/// Makes this binary act as an MCP server. The next argument picks how.
const SERVER_FLAG: &str = "--act-as-fake-mcp-server";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(SERVER_FLAG) {
        fake_server(args.get(2).map(String::as_str).unwrap_or("normal"));
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a Tokio runtime");
    runtime.block_on(async {
        run(
            "no_servers_means_nothing_to_wait_for",
            no_servers_means_nothing_to_wait_for(),
        )
        .await;
        run(
            "a_real_server_starts_answers_and_shuts_down",
            a_real_server_starts_answers_and_shuts_down(),
        )
        .await;
        run(
            "failed_servers_become_warnings_and_the_others_still_work",
            failed_servers_become_warnings_and_the_others_still_work(),
        )
        .await;
        run(
            "dropping_everything_stops_the_server_and_the_processes_it_started",
            dropping_everything_stops_the_server_and_the_processes_it_started(),
        )
        .await;
    });
    println!("\ntest result: ok. 4 passed");
}

async fn run(name: &str, test: impl Future<Output = ()>) {
    print!("test {name} ... ");
    let _ = std::io::stdout().flush();
    test.await;
    println!("ok");
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

fn fake_config(name: &str, mode: &str) -> ServerConfig {
    let mut config = ServerConfig::new(name, this_program().to_string_lossy());
    config.args = vec![SERVER_FLAG.to_string(), mode.to_string()];
    config.startup_timeout = Duration::from_secs(20);
    config.tool_timeout = Duration::from_secs(20);
    config
}

fn this_program() -> PathBuf {
    std::env::current_exe().expect("the test binary's path")
}

fn config_of(servers: Vec<ServerConfig>) -> McpConfig {
    McpConfig {
        servers,
        warnings: Vec::new(),
    }
}

fn context(dir: &Path) -> ToolContext {
    ToolContext::new(dir)
}

async fn no_servers_means_nothing_to_wait_for() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let connected = connect(&McpConfig::default(), dir.path()).await;
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(connected.tools.is_empty());
    assert!(connected.servers.is_empty());
    assert!(connected.warnings.is_empty());
}

async fn a_real_server_starts_answers_and_shuts_down() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("server-home")).unwrap();
    let mut config = fake_config("fake", "normal");
    config.env = BTreeMap::from([("FAKE_GREETING".to_string(), "merhaba".to_string())]);
    config.cwd = Some(PathBuf::from("server-home"));
    let connected = connect(&config_of(vec![config]), dir.path()).await;
    assert!(connected.warnings.is_empty(), "{:?}", connected.warnings);
    let report = &connected.servers[0];
    assert_eq!(report.status, ServerStatus::Connected);
    assert_eq!(report.info.as_ref().unwrap().name, "subprocess-fake");
    let names: Vec<String> = connected
        .tools
        .iter()
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(
        names,
        [
            "fake__echo",
            "fake__pid",
            "fake__env",
            "fake__cwd",
            "fake__spawn_child"
        ]
    );

    let ctx = context(dir.path());
    let tool = |name: &str| {
        connected
            .tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .cloned()
            .unwrap()
    };
    let echo = tool("fake__echo")
        .call(json!({ "text": "hello" }), &ctx)
        .await;
    assert_eq!(echo, ToolOutput::ok("hello"));
    let greeting = tool("fake__env")
        .call(json!({ "name": "FAKE_GREETING" }), &ctx)
        .await;
    assert_eq!(greeting, ToolOutput::ok("merhaba"));
    let cwd = tool("fake__cwd").call(json!({}), &ctx).await;
    assert!(cwd.content.ends_with("server-home"), "{}", cwd.content);

    let pid = tool("fake__pid").call(json!({}), &ctx).await;
    let pid: u32 = pid.content.parse().unwrap();
    assert_eq!(connected.handles()[0].process_id(), Some(pid));
    assert!(is_running(pid));

    connected.shutdown().await;
    wait_until_gone(pid).await;
    let after = tool("fake__echo").call(json!({ "text": "x" }), &ctx).await;
    assert!(after.is_error);
    assert!(after.content.contains("shut down"), "{}", after.content);
}

async fn failed_servers_become_warnings_and_the_others_still_work() {
    let dir = tempfile::tempdir().unwrap();
    let missing = ServerConfig::new("missing", "yular-mcp-test-no-such-program");
    let early = fake_config("early", "exit-early");
    let mut silent = fake_config("silent", "sleep");
    silent.startup_timeout = Duration::from_secs(1);
    let mut off = fake_config("off", "normal");
    off.enabled = false;
    let good = fake_config("good", "normal");
    let config = config_of(vec![early, good, missing, off, silent]);

    let started = Instant::now();
    let connected = connect(&config, dir.path()).await;
    // The servers start side by side: the slowest failure sets the pace.
    assert!(started.elapsed() < Duration::from_secs(15));

    let statuses: Vec<(&str, &ServerStatus)> = connected
        .servers
        .iter()
        .map(|report| (report.name.as_str(), &report.status))
        .collect();
    assert_eq!(statuses.len(), 5);
    assert_eq!(statuses[1], ("good", &ServerStatus::Connected));
    assert_eq!(statuses[3], ("off", &ServerStatus::Disabled));
    for index in [0, 2, 4] {
        assert!(
            matches!(statuses[index].1, ServerStatus::Failed { .. }),
            "{statuses:?}"
        );
    }

    assert_eq!(connected.warnings.len(), 3, "{:#?}", connected.warnings);
    let warning = |name: &str| {
        connected
            .warnings
            .iter()
            .find(|warning| warning.starts_with(&format!("MCP server `{name}`")))
            .unwrap()
            .clone()
    };
    assert!(
        warning("early").contains("fatal: missing API_TOKEN"),
        "{}",
        warning("early")
    );
    assert!(
        warning("missing").contains("could not be run"),
        "{}",
        warning("missing")
    );
    assert!(
        warning("silent").contains("did not finish starting"),
        "{}",
        warning("silent")
    );

    assert!(
        connected
            .tools
            .iter()
            .all(|tool| tool.spec().name.starts_with("good__"))
    );
    let echo = connected
        .tools
        .iter()
        .find(|tool| tool.spec().name == "good__echo")
        .unwrap();
    let output = echo
        .call(json!({ "text": "still here" }), &context(dir.path()))
        .await;
    assert_eq!(output, ToolOutput::ok("still here"));
    connected.shutdown().await;
}

async fn dropping_everything_stops_the_server_and_the_processes_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let connected = connect(&config_of(vec![fake_config("fake", "normal")]), dir.path()).await;
    assert!(connected.warnings.is_empty(), "{:?}", connected.warnings);
    let ctx = context(dir.path());
    let spawn = connected
        .tools
        .iter()
        .find(|tool| tool.spec().name == "fake__spawn_child")
        .unwrap();
    let child = spawn.call(json!({}), &ctx).await;
    assert!(!child.is_error, "{}", child.content);
    let child: u32 = child.content.parse().unwrap();
    let server = connected.handles()[0].process_id().unwrap();
    assert!(is_running(server));
    assert!(is_running(child));

    drop(connected);
    wait_until_gone(server).await;
    wait_until_gone(child).await;
}

// ---------------------------------------------------------------------------
// Process helpers
// ---------------------------------------------------------------------------

/// Whether a process with this id is running. A Unix zombie (dead, not yet
/// reaped) counts as gone.
fn is_running(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
    }
    #[cfg(not(windows))]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps runs");
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    }
}

async fn wait_until_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while is_running(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---------------------------------------------------------------------------
// The fake server
// ---------------------------------------------------------------------------

/// Serves MCP on stdin and stdout until stdin closes. `mode` picks a
/// misbehaviour: `exit-early` fails before the handshake, `sleep` never
/// reads anything (and also serves as a long-running child process).
fn fake_server(mode: &str) {
    match mode {
        "exit-early" => {
            eprintln!("loading configuration");
            eprintln!("fatal: missing API_TOKEN");
            std::process::exit(3);
        }
        "sleep" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        _ => {}
    }
    eprintln!("fake server ready");
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // Notifications get no answer.
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let reply = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({ "jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "subprocess-fake", "version": "0.1.0" }
            }}),
            "tools/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [
                tool_definition("echo"),
                tool_definition("pid"),
                tool_definition("env"),
                tool_definition("cwd"),
                tool_definition("spawn_child"),
            ]}}),
            "tools/call" => {
                json!({ "jsonrpc": "2.0", "id": id, "result": call(&message["params"]) })
            }
            other => json!({ "jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": format!("Method not found: {other}")
            }}),
        };
        if writeln!(stdout, "{reply}")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            break;
        }
    }
}

fn tool_definition(name: &str) -> Value {
    json!({ "name": name, "description": format!("Fake {name}."), "inputSchema": { "type": "object" } })
}

fn call(params: &Value) -> Value {
    let arguments = &params["arguments"];
    let text = match params["name"].as_str().unwrap_or_default() {
        "echo" => arguments["text"].as_str().unwrap_or_default().to_string(),
        "pid" => std::process::id().to_string(),
        "env" => std::env::var(arguments["name"].as_str().unwrap_or_default()).unwrap_or_default(),
        "cwd" => std::env::current_dir()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default(),
        "spawn_child" => {
            let child = std::process::Command::new(this_program())
                .args([SERVER_FLAG, "sleep"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match child {
                Ok(child) => child.id().to_string(),
                Err(error) => {
                    return json!({ "content": [{ "type": "text", "text": error.to_string() }], "isError": true });
                }
            }
        }
        other => {
            return json!({ "content": [{ "type": "text", "text": format!("no tool {other}") }], "isError": true });
        }
    };
    json!({ "content": [{ "type": "text", "text": text }] })
}

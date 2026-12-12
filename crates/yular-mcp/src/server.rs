//! One connected MCP server: the handshake, its tool list, and tool calls.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::client::{Client, RequestError};
use crate::process::ProcessGuard;
use crate::text::{single_line, truncate_chars};
use crate::transport::Tail;

/// The MCP protocol revisions yular speaks, newest first. All of them begin
/// with the `initialize` handshake. The newest is sent in `initialize`; the
/// server may answer with any of these.
///
/// The `2026-07-28` revision, which drops the handshake for per-request
/// metadata, is not among them: a server that speaks only that revision
/// rejects `initialize`, and its error message is shown to the user.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The largest message accepted from a server by default, in bytes. Large
/// enough for a tool result carrying a screenshot; anything bigger is
/// dropped unread so a misbehaving server cannot exhaust memory.
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// The most `tools/list` pages read from one server, so a server that keeps
/// sending new cursors cannot keep yular starting forever.
const MAX_TOOL_PAGES: usize = 100;

/// How many lines of diagnostics a server reached over streams keeps.
const DIAGNOSTIC_LINES: usize = 20;

/// Limits for one server connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamOptions {
    /// How long the handshake and the tool listing may take together.
    pub startup_timeout: Duration,
    /// How long one tool call may take.
    pub tool_timeout: Duration,
    /// The longest message accepted from the server, in bytes.
    pub max_message_bytes: usize,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            startup_timeout: crate::config::DEFAULT_STARTUP_TIMEOUT,
            tool_timeout: crate::config::DEFAULT_TOOL_TIMEOUT,
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
        }
    }
}

/// What a server said about itself in the handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// The server's name for itself (`serverInfo.name`).
    pub name: String,
    /// Its version (`serverInfo.version`).
    pub version: String,
    /// Its display name, if it gave one.
    pub title: Option<String>,
    /// The protocol revision agreed on.
    pub protocol_version: String,
    /// Advice on using the server, meant for the model, if it gave any.
    /// Nothing passes it on yet; a host may add it to the system prompt.
    pub instructions: Option<String>,
}

/// A tool as the server described it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTool {
    /// The tool's name on the server, used to call it.
    pub name: String,
    /// Its display name (`title`, or else `annotations.title`), if any.
    pub title: Option<String>,
    /// Its description, if any.
    pub description: Option<String>,
    /// Its `inputSchema`, exactly as sent (possibly missing or invalid; the
    /// tool layer replaces an unusable one).
    pub input_schema: Value,
    /// Whether the server says the tool changes nothing (`readOnlyHint`).
    /// Only a hint, from a server that may not be trustworthy.
    pub read_only_hint: bool,
}

/// A server failed to start or to finish the handshake.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct StartError {
    /// What went wrong, as a sentence fragment for the user.
    pub reason: String,
}

impl StartError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// A connected MCP server. Cloning gives another handle to the same
/// connection; the connection (and the server process, if yular started it)
/// ends when the last handle is dropped, or at [`McpServer::shutdown`].
#[derive(Debug, Clone)]
pub struct McpServer {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// The process, if yular started one. Taken out by `shutdown`. It comes
    /// first because fields are dropped in order: the process and its
    /// children must be stopped before the client closes the server's stdin
    /// (see `ProcessGuard`).
    process: Mutex<Option<ProcessGuard>>,
    name: String,
    client: Client,
    info: ServerInfo,
    tools: Vec<RemoteTool>,
    tool_timeout: Duration,
    /// What the server wrote outside the protocol (stderr, stray stdout).
    diagnostics: Arc<Tail>,
    /// Problems found while starting that did not stop the server.
    warnings: Vec<String>,
    pid: Option<u32>,
    shut_down: AtomicBool,
}

impl McpServer {
    /// Connects to a server over an already open pair of streams (the
    /// server's stdout and stdin, or anything else that carries the stdio
    /// framing): performs the handshake and reads the tool list, all within
    /// `options.startup_timeout`.
    pub async fn connect_streams<R, W>(
        name: impl Into<String>,
        reader: R,
        writer: W,
        options: StreamOptions,
    ) -> Result<McpServer, StartError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let diagnostics = Arc::new(Tail::new(DIAGNOSTIC_LINES));
        Self::start(name.into(), reader, writer, diagnostics, None, &options).await
    }

    /// Like [`McpServer::connect_streams`], for a server process yular
    /// started; the process is stopped if starting fails.
    pub(crate) async fn start<R, W>(
        name: String,
        reader: R,
        writer: W,
        diagnostics: Arc<Tail>,
        process: Option<ProcessGuard>,
        options: &StreamOptions,
    ) -> Result<McpServer, StartError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let client = Client::new(
            reader,
            writer,
            options.max_message_bytes,
            Arc::clone(&diagnostics),
        );
        // Each request may wait a little longer than the whole start, so the
        // outer limit always decides and its message is the one shown.
        let request_timeout = options
            .startup_timeout
            .saturating_add(Duration::from_secs(1));
        let started =
            tokio::time::timeout(options.startup_timeout, handshake(&client, request_timeout))
                .await;
        let failure = match started {
            Ok(Ok(started)) => Ok(started),
            Ok(Err(error)) => Err(error),
            Err(_elapsed) => Err(StartError::new(format!(
                "it did not finish starting within {} s (the handshake and the tool list \
                 must both arrive in that time; raise `startup_timeout_secs` if the server \
                 is just slow)",
                options.startup_timeout.as_secs_f64()
            ))),
        };
        let (info, tools, warnings) = match failure {
            Ok(started) => started,
            Err(error) => {
                // Stop the process before the client closes its stdin, for
                // the same reason `Inner` lists the process first.
                drop(process);
                drop(client);
                return Err(error);
            }
        };
        let pid = process.as_ref().and_then(ProcessGuard::id);
        Ok(McpServer {
            inner: Arc::new(Inner {
                name,
                client,
                info,
                tools,
                tool_timeout: options.tool_timeout,
                diagnostics,
                warnings,
                process: Mutex::new(process),
                pid,
                shut_down: AtomicBool::new(false),
            }),
        })
    }

    /// The name the server has in yular's configuration.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// What the server said about itself.
    pub fn info(&self) -> &ServerInfo {
        &self.inner.info
    }

    /// The server's tools, in the order it listed them.
    pub fn tools(&self) -> &[RemoteTool] {
        &self.inner.tools
    }

    /// Problems found while starting that did not stop the server, such as
    /// a tool listed without a name.
    pub fn warnings(&self) -> &[String] {
        &self.inner.warnings
    }

    /// The server process's id, if yular started a process.
    pub fn process_id(&self) -> Option<u32> {
        self.inner.pid
    }

    /// The last lines the server wrote outside the protocol: its stderr, and
    /// stdout lines that were not protocol messages. Oldest first.
    pub fn diagnostics(&self) -> Vec<String> {
        self.inner.diagnostics.lines()
    }

    /// Why the connection is no longer usable, or `None` while it is.
    pub fn closed_reason(&self) -> Option<String> {
        if self.inner.shut_down.load(Ordering::SeqCst) {
            return Some("the server was shut down".to_string());
        }
        self.inner.client.closed()
    }

    /// Calls a tool by its name on the server and returns the raw result.
    /// Waits at most the configured tool timeout; if `cancel` fires first the
    /// server is told the call is cancelled and [`RequestError::Cancelled`]
    /// is returned at once. The connection stays usable either way.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, RequestError> {
        if let Some(reason) = self.closed_reason() {
            return Err(RequestError::Closed(reason));
        }
        self.inner
            .client
            .request(
                "tools/call",
                Some(json!({ "name": name, "arguments": arguments })),
                self.inner.tool_timeout,
                Some(cancel),
                true,
            )
            .await
    }

    /// Ends the connection gracefully: closes the server's stdin, gives it a
    /// moment to exit, then stops it and every process it started. Calls
    /// made afterwards fail with a message saying the server was shut down.
    /// Doing this more than once is harmless.
    pub async fn shutdown(&self) {
        self.inner.shut_down.store(true, Ordering::SeqCst);
        self.inner.client.close("the server was shut down");
        let process = self
            .inner
            .process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(process) = process {
            process.shutdown().await;
        }
    }

    /// A description of the server's exit, if its process has exited.
    pub(crate) fn exit_description(&self) -> Option<String> {
        self.inner
            .process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
            .and_then(ProcessGuard::exit_description)
    }
}

/// `initialize`, `notifications/initialized`, then every page of
/// `tools/list`.
async fn handshake(
    client: &Client,
    timeout: Duration,
) -> Result<(ServerInfo, Vec<RemoteTool>, Vec<String>), StartError> {
    let params = json!({
        "protocolVersion": SUPPORTED_PROTOCOL_VERSIONS[0],
        // No client features (roots, sampling, elicitation) are offered.
        "capabilities": {},
        "clientInfo": { "name": "yular", "version": env!("CARGO_PKG_VERSION") },
    });
    // The specification forbids cancelling `initialize`.
    let result = client
        .request("initialize", Some(params), timeout, None, false)
        .await
        .map_err(|error| describe_initialize_failure(&error))?;
    let info = parse_initialize_result(&result)?;
    client
        .notify("notifications/initialized", None)
        .map_err(|error| StartError::new(format!("it closed the connection: {error}")))?;

    let mut warnings = Vec::new();
    // Only capabilities the server declared may be used.
    if result.pointer("/capabilities/tools").is_none() {
        warnings.push("it offers no tools".to_string());
        return Ok((info, Vec::new(), warnings));
    }
    let tools = list_tools(client, timeout, &mut warnings).await?;
    Ok((info, tools, warnings))
}

fn describe_initialize_failure(error: &RequestError) -> StartError {
    match error {
        RequestError::Rpc(rpc) => {
            let mut reason = format!(
                "it rejected the MCP handshake: {} (error {})",
                single_line(&rpc.message),
                rpc.code
            );
            if let Some(supported) = rpc.data.as_ref().and_then(|data| data.get("supported")) {
                reason.push_str(&format!(
                    "; it supports protocol versions {}, yular supports {}",
                    truncate_chars(&single_line(&supported.to_string()), 200),
                    SUPPORTED_PROTOCOL_VERSIONS.join(", ")
                ));
            }
            StartError::new(reason)
        }
        RequestError::Closed(reason) => StartError::new(format!(
            "it stopped before completing the MCP handshake ({reason})"
        )),
        other => StartError::new(format!("the MCP handshake failed: {other}")),
    }
}

fn parse_initialize_result(result: &Value) -> Result<ServerInfo, StartError> {
    let Some(version) = result.get("protocolVersion").and_then(Value::as_str) else {
        return Err(StartError::new(
            "its answer to the MCP handshake has no `protocolVersion`",
        ));
    };
    if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
        return Err(StartError::new(format!(
            "it wants MCP protocol version `{}`, but yular supports only {}",
            truncate_chars(&single_line(version), 50),
            SUPPORTED_PROTOCOL_VERSIONS.join(", ")
        )));
    }
    let text = |pointer: &str| {
        result
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(|text| truncate_chars(&single_line(text), 100))
    };
    Ok(ServerInfo {
        name: text("/serverInfo/name").unwrap_or_else(|| "?".to_string()),
        version: text("/serverInfo/version").unwrap_or_else(|| "?".to_string()),
        title: text("/serverInfo/title"),
        protocol_version: version.to_string(),
        instructions: result
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

async fn list_tools(
    client: &Client,
    timeout: Duration,
    warnings: &mut Vec<String>,
) -> Result<Vec<RemoteTool>, StartError> {
    let mut tools = Vec::new();
    let mut names = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    for _page in 0..MAX_TOOL_PAGES {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let page = client
            .request("tools/list", Some(params), timeout, None, true)
            .await
            .map_err(|error| match error {
                RequestError::Rpc(rpc) => StartError::new(format!(
                    "it could not list its tools: {} (error {})",
                    single_line(&rpc.message),
                    rpc.code
                )),
                other => StartError::new(format!("it could not list its tools: {other}")),
            })?;
        let Some(entries) = page.get("tools").and_then(Value::as_array) else {
            return Err(StartError::new(
                "its tool list is malformed (no `tools` array)",
            ));
        };
        for entry in entries {
            match parse_tool(entry) {
                Some(tool) if names.insert(tool.name.clone()) => tools.push(tool),
                Some(tool) => warnings.push(format!(
                    "it listed the tool `{}` twice; only the first is used",
                    truncate_chars(&single_line(&tool.name), 100)
                )),
                None => {
                    warnings.push("it listed a tool without a name, which was skipped".to_string())
                }
            }
        }
        // A missing cursor ends the list. Cursors are opaque, but one seen
        // before means the server is going round in circles.
        match page.get("nextCursor").and_then(Value::as_str) {
            Some(next) if cursors.insert(next.to_string()) => cursor = Some(next.to_string()),
            Some(_) => {
                warnings.push(
                    "its tool list repeated a page; the listing was stopped there".to_string(),
                );
                return Ok(tools);
            }
            None => return Ok(tools),
        }
    }
    warnings.push(format!(
        "its tool list had more than {MAX_TOOL_PAGES} pages; only those were read"
    ));
    Ok(tools)
}

fn parse_tool(entry: &Value) -> Option<RemoteTool> {
    let name = entry.get("name").and_then(Value::as_str)?;
    if name.is_empty() {
        return None;
    }
    let string = |pointer: &str| {
        entry
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    Some(RemoteTool {
        name: name.to_string(),
        title: string("/title").or_else(|| string("/annotations/title")),
        description: string("/description"),
        input_schema: entry.get("inputSchema").cloned().unwrap_or(Value::Null),
        read_only_hint: entry.pointer("/annotations/readOnlyHint") == Some(&Value::Bool(true)),
    })
}

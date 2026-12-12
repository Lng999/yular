//! MCP (Model Context Protocol) client: runs the configured MCP servers and
//! offers their tools to the agent as ordinary yular [`Tool`]s.
//!
//! The whole crate is used through one call:
//!
//! ```no_run
//! # async fn example(text: &str, cwd: &std::path::Path) -> Result<(), yular_mcp::ConfigError> {
//! let config = yular_mcp::McpConfig::parse(text)?;
//! let connected = yular_mcp::connect(&config, cwd).await;
//! // `connected.tools` go next to the built-in tools; `connected.warnings`
//! // and `connected.servers` are for the user.
//! # Ok(()) }
//! ```
//!
//! Each server is a child process that speaks JSON-RPC over its stdin and
//! stdout (the MCP "stdio" transport). yular is a client of the `initialize`
//! handshake revisions listed in [`SUPPORTED_PROTOCOL_VERSIONS`] and uses
//! only the server's tools: it offers no client features (roots, sampling,
//! elicitation), answers the server's `ping`, and answers every other
//! request from the server with "method not found".
//!
//! The tool list is read once, when the server starts. A server's
//! `notifications/tools/list_changed` is ignored for now: picking up a
//! changed list would change the tools in the middle of a conversation,
//! which needs support from the host first.
//!
//! Servers live as long as the [`Connected`] value, any clone of it, or any
//! of its tools: when the last of them is dropped, every server process is
//! stopped together with the processes it started. [`Connected::shutdown`]
//! stops them gracefully instead. The tools can be shared by any number of
//! sessions; starting a new session does not restart the servers.

use std::path::Path;
use std::sync::Arc;

use yular_tools::Tool;

mod client;
mod config;
mod naming;
mod process;
mod server;
mod text;
mod tool;
mod transport;

pub use client::{RequestError, RpcError};
pub use config::{
    ConfigError, DEFAULT_STARTUP_TIMEOUT, DEFAULT_TOOL_TIMEOUT, McpConfig, ServerConfig,
    is_valid_server_name,
};
pub use naming::MAX_TOOL_NAME_LEN;
pub use server::{
    DEFAULT_MAX_MESSAGE_BYTES, McpServer, RemoteTool, SUPPORTED_PROTOCOL_VERSIONS, ServerInfo,
    StartError, StreamOptions,
};

use crate::tool::McpTool;

/// How long to wait, after a server failed to start, for the rest of its
/// stderr, which usually says why it failed.
const STDERR_SETTLE: std::time::Duration = std::time::Duration::from_secs(1);

/// The result of [`connect`]: the tools of every server that started, and
/// what happened to each server.
#[derive(Clone)]
pub struct Connected {
    /// The tools of every connected server, servers in configuration order
    /// and each server's tools in the order it listed them.
    pub tools: Vec<Arc<dyn Tool>>,
    /// One report per configured server, in configuration order.
    pub servers: Vec<ServerReport>,
    /// Problems to show to the user: configuration warnings, servers that
    /// failed to start, and smaller problems of servers that did start.
    pub warnings: Vec<String>,
    handles: Vec<McpServer>,
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tools: Vec<String> = self.tools.iter().map(|tool| tool.spec().name).collect();
        f.debug_struct("Connected")
            .field("tools", &tools)
            .field("servers", &self.servers)
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

/// What happened to one configured server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerReport {
    /// The server's name in the configuration.
    pub name: String,
    /// Whether it is running.
    pub status: ServerStatus,
    /// What the server said about itself, if it connected.
    pub info: Option<ServerInfo>,
    /// Its tools, if it connected.
    pub tools: Vec<ToolReport>,
}

/// Whether a server is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerStatus {
    /// It started and its tools are available.
    Connected,
    /// It did not start, for this reason (which includes the last lines of
    /// its stderr, if it wrote any).
    Failed {
        /// Why, as text for the user.
        reason: String,
    },
    /// The configuration says `enabled = false`.
    Disabled,
}

/// One tool of a connected server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReport {
    /// The name the model sees, such as `docs__search`.
    pub name: String,
    /// The tool's name on the server, such as `search`.
    pub server_tool: String,
    /// Whether the server says the tool only reads (an unverified hint).
    pub read_only_hint: bool,
}

/// How one configured server ended up.
enum Outcome {
    Started(McpServer),
    Failed { name: String, reason: String },
    Disabled { name: String },
}

impl Connected {
    /// Nothing connected: no tools, no servers, no warnings.
    pub fn empty() -> Self {
        Self {
            tools: Vec::new(),
            servers: Vec::new(),
            warnings: Vec::new(),
            handles: Vec::new(),
        }
    }

    /// Gathers servers connected by other means (such as
    /// [`McpServer::connect_streams`]) into one set of tools, named the same
    /// way [`connect`] names them.
    pub fn from_servers(servers: Vec<McpServer>) -> Self {
        Self::assemble(
            servers.into_iter().map(Outcome::Started).collect(),
            Vec::new(),
        )
    }

    /// The connected servers.
    pub fn handles(&self) -> &[McpServer] {
        &self.handles
    }

    /// Stops every server gracefully (see [`McpServer::shutdown`]), all at
    /// once. Tool calls made afterwards fail with a message saying so.
    pub async fn shutdown(&self) {
        futures::future::join_all(self.handles.iter().map(McpServer::shutdown)).await;
    }

    fn assemble(outcomes: Vec<Outcome>, mut warnings: Vec<String>) -> Self {
        let handles: Vec<McpServer> = outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                Outcome::Started(server) => Some(server.clone()),
                _ => None,
            })
            .collect();
        let pairs: Vec<(&str, &str)> = handles
            .iter()
            .flat_map(|server| {
                server
                    .tools()
                    .iter()
                    .map(move |tool| (server.name(), tool.name.as_str()))
            })
            .collect();
        let mut names = naming::assign_names(&pairs).into_iter();

        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
        let mut reports = Vec::new();
        for outcome in outcomes {
            match outcome {
                Outcome::Started(server) => {
                    for warning in server.warnings() {
                        warnings.push(format!("MCP server `{}`: {warning}.", server.name()));
                    }
                    let mut tool_reports = Vec::new();
                    for remote in server.tools() {
                        let name = names.next().unwrap_or_default();
                        tool_reports.push(ToolReport {
                            name: name.clone(),
                            server_tool: remote.name.clone(),
                            read_only_hint: remote.read_only_hint,
                        });
                        tools.push(Arc::new(McpTool::new(server.clone(), remote.clone(), name)));
                    }
                    reports.push(ServerReport {
                        name: server.name().to_string(),
                        status: ServerStatus::Connected,
                        info: Some(server.info().clone()),
                        tools: tool_reports,
                    });
                }
                Outcome::Failed { name, reason } => {
                    warnings.push(format!("MCP server `{name}` failed to start: {reason}"));
                    reports.push(ServerReport {
                        name,
                        status: ServerStatus::Failed { reason },
                        info: None,
                        tools: Vec::new(),
                    });
                }
                Outcome::Disabled { name } => reports.push(ServerReport {
                    name,
                    status: ServerStatus::Disabled,
                    info: None,
                    tools: Vec::new(),
                }),
            }
        }
        Self {
            tools,
            servers: reports,
            warnings,
            handles,
        }
    }
}

/// Starts every enabled server in `config` at the same time, performs the
/// MCP handshake with each and reads their tools.
///
/// Never fails as a whole: a server that cannot be started, does not
/// complete the handshake or misses its `startup_timeout` is stopped and
/// reported (in [`Connected::warnings`] and its [`ServerReport`], with the
/// last lines of its stderr) while the others carry on. With no servers it
/// returns at once.
///
/// Servers run in `cwd`, the session's working directory, unless their
/// configuration names another directory (relative ones are taken relative
/// to `cwd`).
pub async fn connect(config: &McpConfig, cwd: &Path) -> Connected {
    let warnings = config.warnings.clone();
    if config.servers.is_empty() {
        return Connected {
            warnings,
            ..Connected::empty()
        };
    }
    let starts = config.servers.iter().map(|server| async move {
        if !server.enabled {
            return Outcome::Disabled {
                name: server.name.clone(),
            };
        }
        match start_process(server, cwd).await {
            Ok(started) => Outcome::Started(started),
            Err(reason) => Outcome::Failed {
                name: server.name.clone(),
                reason,
            },
        }
    });
    let outcomes = futures::future::join_all(starts).await;
    Connected::assemble(outcomes, warnings)
}

/// Starts one server process and connects to it. On failure the process is
/// stopped and the reason comes with the last lines of its stderr.
async fn start_process(config: &ServerConfig, cwd: &Path) -> Result<McpServer, String> {
    if !is_valid_server_name(&config.name) {
        return Err("its name may contain only ASCII letters, digits, `_` and `-`".to_string());
    }
    let spawned = process::spawn(config, cwd)
        .map_err(|error| format!("`{}` could not be run: {error}.", config.command))?;
    let options = StreamOptions {
        startup_timeout: config.startup_timeout,
        tool_timeout: config.tool_timeout,
        max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
    };
    let diagnostics = Arc::clone(&spawned.diagnostics);
    let started = McpServer::start(
        config.name.clone(),
        spawned.stdout,
        spawned.stdin,
        spawned.diagnostics,
        Some(spawned.process),
        &options,
    )
    .await;
    match started {
        Ok(server) => Ok(server),
        Err(StartError { reason }) => {
            // The process is stopped by now; let its stderr reach its end.
            let _ = tokio::time::timeout(STDERR_SETTLE, spawned.stderr_task).await;
            let lines = diagnostics.lines();
            let mut reason = format!("{reason}.");
            if !lines.is_empty() {
                reason.push_str("\nThe last lines it wrote to stderr:\n");
                reason.push_str(&lines.join("\n"));
            }
            Err(reason)
        }
    }
}

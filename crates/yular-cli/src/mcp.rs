//! MCP servers: reading `<config>/mcp.toml`, starting the servers once per
//! run, and reporting on them (`yular mcp`).
//!
//! The servers come only from the user's own configuration directory, never
//! from the project. A project file (`.yular/mcp.toml`, say) would let any
//! repository run a program of its choosing on the machine of whoever opens
//! it with yular, before a single question is asked.
//!
//! Reading never creates anything: a missing file means no servers, and an
//! `--ephemeral` run must leave the configuration directory untouched.
//!
//! The servers start before the first session opens and live as long as the
//! process. Sessions opened later (`/model`, `/resume`, `/new`) get the same
//! tools; the servers are not started again.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use yular_mcp::{Connected, McpConfig, ServerReport, ServerStatus};
use yular_tools::Tool;

use crate::output::Printer;
use crate::text;

/// The file name inside the configuration directory.
const FILE_NAME: &str = "mcp.toml";

/// How long stopping the servers may hold up yular's exit. Each server gets
/// a moment to exit once its stdin is closed and is then killed with the
/// processes it started; a server that ignores all of that is killed when
/// this runs out (see [`McpServers::shutdown`]).
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// Where the MCP configuration lives.
pub fn config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(FILE_NAME)
}

/// The MCP servers of one run of yular: what the configuration said and what
/// came of it. Cloning shares the same running servers.
#[derive(Debug, Clone)]
pub struct McpServers {
    path: PathBuf,
    found: bool,
    /// Why the file could not be used at all, ready to show.
    unusable: Option<String>,
    /// What was wrong with the file without stopping it from being used.
    config_warnings: Vec<String>,
    connected: Connected,
}

/// What reading the file gave.
enum Loaded {
    Missing,
    Unusable(String),
    Config(McpConfig),
}

impl McpServers {
    /// No servers, without reading anything: for commands that start none.
    pub fn not_started(config_dir: &Path) -> Self {
        Self {
            path: config_path(config_dir),
            found: false,
            unusable: None,
            config_warnings: Vec::new(),
            connected: Connected::empty(),
        }
    }

    /// Reads the configuration and starts every enabled server, all at once,
    /// in `cwd`. Before waiting for them, says which ones are starting with a
    /// progress line on `printer` (a slow server can take a while). Without a
    /// configuration file, nothing is printed and nothing is started.
    pub async fn start(config_dir: &Path, cwd: &Path, printer: &Printer) -> Self {
        let path = config_path(config_dir);
        let (found, unusable, config) = match load(&path) {
            Loaded::Missing => (false, None, McpConfig::default()),
            Loaded::Unusable(problem) => (true, Some(problem), McpConfig::default()),
            Loaded::Config(config) => (true, None, config),
        };
        let starting: Vec<&str> = config
            .servers
            .iter()
            .filter(|server| server.enabled)
            .map(|server| server.name.as_str())
            .collect();
        if !starting.is_empty() {
            printer.progress(&text::mcp_starting(&starting));
        }
        let connected = yular_mcp::connect(&config, cwd).await;
        Self {
            path,
            found,
            unusable,
            config_warnings: config.warnings,
            connected,
        }
    }

    /// Servers connected by other means, as if they came from `mcp.toml` in
    /// `config_dir`.
    #[cfg(test)]
    pub fn from_connected(config_dir: &Path, connected: Connected) -> Self {
        Self {
            path: config_path(config_dir),
            found: true,
            unusable: None,
            config_warnings: Vec::new(),
            connected,
        }
    }

    /// The tools of every connected server, for each session.
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.connected.tools.clone()
    }

    /// Everything to tell the user at startup: a file that could not be
    /// used, the file's smaller problems, servers that did not start and
    /// problems of servers that did.
    pub fn warnings(&self) -> Vec<String> {
        self.unusable
            .iter()
            .chain(&self.connected.warnings)
            .cloned()
            .collect()
    }

    /// Where the configuration is read from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the configuration file exists.
    pub fn found(&self) -> bool {
        self.found
    }

    /// What is wrong with the configuration file itself, as opposed to the
    /// servers it names.
    pub fn problems(&self) -> Vec<String> {
        self.unusable
            .iter()
            .chain(&self.config_warnings)
            .cloned()
            .collect()
    }

    /// One report per configured server, in configuration order.
    pub fn servers(&self) -> &[ServerReport] {
        &self.connected.servers
    }

    /// Problems of a server that started anyway, such as a tool listed
    /// twice.
    fn server_warnings(&self, name: &str) -> Vec<String> {
        self.connected
            .handles()
            .iter()
            .filter(|server| server.name() == name)
            .flat_map(|server| server.warnings().iter().cloned())
            .collect()
    }

    /// Stops every server gracefully, waiting at most [`SHUTDOWN_WAIT`].
    /// Doing it twice is harmless. Past the wait, the servers still running
    /// are killed with the processes they started as the stopping is
    /// abandoned.
    pub async fn shutdown(&self) {
        if self.connected.handles().is_empty() {
            return;
        }
        let _ = tokio::time::timeout(SHUTDOWN_WAIT, self.connected.shutdown()).await;
    }
}

/// Reads and parses the file. A missing file is not a problem; one that
/// cannot be read or is not TOML is, and none of its servers is started.
fn load(path: &Path) -> Loaded {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => return Loaded::Missing,
        Err(error) => return Loaded::Unusable(text::mcp_config_unusable(path, &error.to_string())),
    };
    match McpConfig::parse(&contents) {
        Ok(config) => Loaded::Config(config),
        Err(error) => Loaded::Unusable(text::mcp_config_unusable(path, &error.to_string())),
    }
}

/// `yular mcp`: starts the configured servers, prints what became of each
/// and their tools, and stops them. Fails if a server did not start or the
/// file could not be used.
pub async fn report(config_dir: &Path, cwd: &Path, printer: &Printer) -> ExitCode {
    let servers = McpServers::start(config_dir, cwd, printer).await;
    let failed = print_report(&servers, printer);
    servers.shutdown().await;
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Prints the report: the servers and their tools on stdout, problems with
/// the file on stderr. Returns whether anything failed.
fn print_report(servers: &McpServers, printer: &Printer) -> bool {
    let line = |text: &str| printer.text(&format!("{text}\n"));
    for problem in servers.problems() {
        printer.line(&text::warning(&problem));
    }
    let reports = servers.servers();
    if reports.is_empty() {
        if servers.found() {
            line(&text::mcp_no_servers(servers.path()));
        } else {
            line(&text::mcp_not_configured(servers.path()));
        }
        line(text::MCP_ADD_HINT);
        return servers.unusable.is_some();
    }
    line(&text::mcp_heading(servers.path()));
    let mut failed = servers.unusable.is_some();
    for report in reports {
        match &report.status {
            ServerStatus::Connected => {
                line(&text::mcp_connected(
                    &report.name,
                    report.info.as_ref(),
                    report.tools.len(),
                ));
                for tool in &report.tools {
                    line(&format!("    {}", tool.name));
                }
                for warning in servers.server_warnings(&report.name) {
                    line(&format!("    {}", text::warning(&warning)));
                }
            }
            ServerStatus::Failed { reason } => {
                failed = true;
                line(&text::mcp_failed(&report.name, reason));
            }
            ServerStatus::Disabled => line(&text::mcp_disabled(&report.name)),
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::testing::Capture;

    #[tokio::test]
    async fn without_a_file_nothing_starts_nothing_is_printed_and_nothing_is_created() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let capture = Capture::default();
        let servers = McpServers::start(&config, temp.path(), &capture.printer()).await;
        assert!(!servers.found());
        assert!(servers.tools().is_empty());
        assert!(servers.warnings().is_empty());
        assert!(servers.servers().is_empty());
        assert!(capture.writes().is_empty());
        assert!(!config.exists());
        servers.shutdown().await;
    }

    #[tokio::test]
    async fn a_file_that_is_not_toml_is_one_warning_and_starts_nothing() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(config_path(temp.path()), "[servers.a\ncommand = ").unwrap();
        let capture = Capture::default();
        let servers = McpServers::start(temp.path(), temp.path(), &capture.printer()).await;
        assert!(servers.found());
        let warnings = servers.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("mcp.toml could not be used"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("not valid TOML"), "{warnings:?}");
        assert_eq!(servers.problems(), warnings);
        assert!(capture.writes().is_empty());
    }

    #[tokio::test]
    async fn a_server_that_cannot_run_is_announced_then_reported_and_the_others_kept() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            config_path(temp.path()),
            "colour = 1\n[servers.broken]\ncommand = \"boyle-bir-komut-yok\"\n\
             [servers.off]\ncommand = \"x\"\nenabled = false\n",
        )
        .unwrap();
        let capture = Capture::default();
        let printer = capture.printer();
        let servers = McpServers::start(temp.path(), temp.path(), &printer).await;
        // Only enabled servers are announced.
        assert_eq!(capture.stream("err"), "Starting MCP server: broken\n");
        assert!(servers.tools().is_empty());
        let warnings = servers.warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("`colour`"));
        assert!(
            warnings[1].starts_with("MCP server `broken` failed to start: `boyle-bir-komut-yok`"),
            "{warnings:?}"
        );
        assert_eq!(servers.problems().len(), 1);
        assert!(matches!(
            servers.servers()[0].status,
            ServerStatus::Failed { .. }
        ));
        assert_eq!(servers.servers()[1].status, ServerStatus::Disabled);

        let capture = Capture::default();
        assert!(print_report(&servers, &capture.printer()));
        let out = capture.stream("out");
        assert!(out.starts_with("MCP servers in "), "{out}");
        assert!(
            out.contains("broken: failed to start: `boyle-bir-komut-yok`"),
            "{out}"
        );
        assert!(out.contains("off: disabled (enabled = false)"), "{out}");
        assert!(
            capture
                .stream("err")
                .contains("warning: MCP configuration: unknown key `colour`")
        );
    }

    #[test]
    fn json_output_hears_nothing_of_the_servers_starting() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            config_path(temp.path()),
            "[servers.broken]\ncommand = \"boyle-bir-komut-yok\"\n",
        )
        .unwrap();
        let capture = Capture::default();
        let printer = capture.printer().with_format(crate::output::Format::Json);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let servers = runtime.block_on(McpServers::start(temp.path(), temp.path(), &printer));
        assert!(capture.writes().is_empty());
        assert_eq!(servers.warnings().len(), 1);
    }

    #[test]
    fn a_report_without_a_file_names_the_file_and_how_to_add_a_server() {
        let temp = tempfile::tempdir().unwrap();
        let servers = McpServers::not_started(temp.path());
        let capture = Capture::default();
        assert!(!print_report(&servers, &capture.printer()));
        let out = capture.stream("out");
        assert!(out.starts_with("No MCP servers are configured: "), "{out}");
        assert!(out.contains("mcp.toml does not exist."), "{out}");
        assert!(out.contains("[servers.<name>]"), "{out}");
        assert_eq!(capture.stream("err"), "");
    }
}

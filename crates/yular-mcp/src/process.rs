//! Starting a server process and stopping it with everything it started.
//!
//! Servers are often launchers (`npx`, `uvx`, a `.cmd` script) that start
//! the real server as a child, so stopping only the process we started could
//! leave the real server running. As in the `shell` tool, the whole process
//! tree is stopped: on Unix the server leads its own process group and the
//! group is signalled; on Windows `taskkill /T` stops the tree, which it
//! finds through parent process ids, so a process whose parent has already
//! exited is missed. That limitation is the same as the `shell` tool's.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::config::ServerConfig;
use crate::transport::{Tail, drain_into_tail};

/// How many of the last stderr lines are kept for error messages.
const STDERR_LINES: usize = 20;

/// How long a server may take to exit by itself after its stdin is closed.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// How long to wait for a server to exit after it was told to stop.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// A started server process.
pub(crate) struct Spawned {
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) process: ProcessGuard,
    /// The last lines of its stderr, and of anything else it wrote outside
    /// the protocol.
    pub(crate) diagnostics: Arc<Tail>,
    /// Ends when the server's stderr closes.
    pub(crate) stderr_task: JoinHandle<()>,
}

/// Starts the server described by `config`, with pipes for stdin, stdout
/// and stderr. The stderr is drained continuously into the returned tail.
pub(crate) fn spawn(config: &ServerConfig, session_cwd: &Path) -> std::io::Result<Spawned> {
    let cwd = match &config.cwd {
        Some(cwd) => session_cwd.join(cwd),
        None => session_cwd.to_path_buf(),
    };
    let mut command = Command::new(program(config));
    command
        .args(&config.args)
        // Provider keys are not the server's business, as with the `shell`
        // tool. A server that needs one can be given it through `env`.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .envs(&config.env)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // On Unix the server leads a new process group so the whole group can be
    // stopped, and the kill-on-drop is a last resort behind `ProcessGuard`.
    // On Windows it stays off: killing the server before `taskkill /T` has
    // walked its tree would orphan its children, and the guard kills it
    // anyway.
    #[cfg(unix)]
    command.process_group(0).kill_on_drop(true);

    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        // Cannot happen: all three were requested as pipes above.
        let guard = ProcessGuard::new(child);
        drop(guard);
        return Err(std::io::Error::other("the server's pipes were not created"));
    };
    let diagnostics = Arc::new(Tail::new(STDERR_LINES));
    let tail = Arc::clone(&diagnostics);
    let stderr_task = tokio::spawn(async move { drain_into_tail(stderr, &tail).await });
    Ok(Spawned {
        stdin,
        stdout,
        process: ProcessGuard::new(child),
        diagnostics,
        stderr_task,
    })
}

/// The program to start. On Windows, a bare name such as `npx` is looked up
/// on `PATH` with the extensions in `PATHEXT`, because the standard library
/// only finds `.exe` files and most launchers there are `.cmd` scripts.
#[cfg(windows)]
fn program(config: &ServerConfig) -> PathBuf {
    let command = Path::new(&config.command);
    if command.extension().is_some() || command.components().count() > 1 {
        return command.to_path_buf();
    }
    // The server's own PATH, if the configuration sets one, decides.
    let path = config
        .env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os("PATH"));
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let Some(path) = path else {
        return command.to_path_buf();
    };
    for directory in std::env::split_paths(&path) {
        for extension in extensions.split(';').filter(|ext| !ext.is_empty()) {
            let candidate = directory.join(format!("{}{extension}", config.command));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    command.to_path_buf()
}

/// The program to start; the operating system looks it up on `PATH`.
#[cfg(not(windows))]
fn program(config: &ServerConfig) -> PathBuf {
    PathBuf::from(&config.command)
}

/// Owns a server process. Dropping it stops the process and its children at
/// once; [`ProcessGuard::shutdown`] stops them gracefully.
#[derive(Debug)]
pub(crate) struct ProcessGuard {
    /// `None` once the process has been waited for.
    child: Option<Child>,
    pid: Option<u32>,
}

impl ProcessGuard {
    fn new(child: Child) -> Self {
        let pid = child.id();
        Self {
            child: Some(child),
            pid,
        }
    }

    pub(crate) fn id(&self) -> Option<u32> {
        self.pid
    }

    /// The exit status, described, if the process has already exited.
    pub(crate) fn exit_description(&mut self) -> Option<String> {
        let status = self.child.as_mut()?.try_wait().ok()??;
        Some(match status.code() {
            Some(code) => format!("it exited with code {code}"),
            None => format!("it ended: {status}"),
        })
    }

    /// Stops the process the way the MCP specification recommends for
    /// stdio: the caller has closed its stdin; wait for it to exit, then ask
    /// it to terminate (on Unix), then kill it with its children. Bounded in
    /// time even if the process ignores everything.
    pub(crate) async fn shutdown(mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        if tokio::time::timeout(EXIT_GRACE, child.wait()).await.is_ok() {
            self.child = None;
            return;
        }
        #[cfg(unix)]
        {
            signal_group(self.pid, nix::sys::signal::Signal::SIGTERM);
            if tokio::time::timeout(KILL_GRACE, child.wait()).await.is_ok() {
                self.child = None;
                return;
            }
        }
        kill_tree(self.pid).await;
        let _ = child.start_kill();
        let _ = tokio::time::timeout(KILL_GRACE, child.wait()).await;
        self.child = None;
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        kill_tree_now(self.pid, child);
    }
}

/// Stops the process group the server leads.
#[cfg(unix)]
fn signal_group(pid: Option<u32>, signal: nix::sys::signal::Signal) {
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), signal);
    }
}

#[cfg(unix)]
async fn kill_tree(pid: Option<u32>) {
    signal_group(pid, nix::sys::signal::Signal::SIGKILL);
}

#[cfg(windows)]
async fn kill_tree(pid: Option<u32>) {
    if let Some(pid) = pid {
        let taskkill = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        let _ = tokio::time::timeout(Duration::from_secs(5), taskkill).await;
    }
}

/// Kills the process tree without waiting, because `Drop` cannot wait.
#[cfg(unix)]
fn kill_tree_now(pid: Option<u32>, mut child: Child) {
    signal_group(pid, nix::sys::signal::Signal::SIGKILL);
    let _ = child.start_kill();
    // Dropping the child lets Tokio reap it in the background.
}

/// Kills the process tree before returning, so it is gone before anything
/// else of the connection is dropped: closing the server's stdin first would
/// let it exit by itself and orphan its children, which `taskkill /T` could
/// then no longer find. `taskkill` normally takes a fraction of a second; it
/// is given at most [`KILL_GRACE`], so a `Drop` can never hang on it.
#[cfg(windows)]
fn kill_tree_now(pid: Option<u32>, mut child: Child) {
    if let Some(pid) = pid {
        let taskkill = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut taskkill) = taskkill {
            let deadline = std::time::Instant::now() + KILL_GRACE;
            while matches!(taskkill.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let _ = child.start_kill();
}

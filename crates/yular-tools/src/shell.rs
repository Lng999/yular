//! The `shell` tool: runs a command and returns its output.
//!
//! The command runs in the session's working directory with stdin closed, so
//! anything that waits for keyboard input fails at once instead of hanging.
//! Stdout and stderr are collected into one buffer in the order the chunks
//! arrive, which is how they would appear interleaved in a terminal.
//!
//! A command ends in one of three ways: it exits, it runs past its timeout, or
//! the call is cancelled through [`ToolContext::cancel`]. In the last two
//! cases the command is killed together with every process it started, so
//! nothing it began keeps running behind the user's back.

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use yular_protocol::ToolSpec;

use crate::args::{as_object, one_line, optional_positive_integer, required_non_empty_string};
use crate::{Access, Tool, ToolContext, ToolOutput};

/// How long a command may run when the model does not say.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// The longest timeout the model may ask for (10 minutes).
const MAX_TIMEOUT_MS: u64 = 600_000;

/// Output longer than this many characters is shortened in the middle.
const MAX_OUTPUT_CHARS: usize = 30_000;

/// When output is shortened, this many characters of the beginning are kept…
const KEPT_HEAD_CHARS: usize = 10_000;

/// …and this many of the end. The end gets more because that is where build
/// and test logs put errors and summaries.
const KEPT_TAIL_CHARS: usize = 20_000;

/// How long to keep reading the output pipes after the command has exited or
/// been killed. Normally they close at once; if a process the command started
/// is still holding them open, we stop waiting after this and return what we
/// have, so the tool can never hang on a lingering child.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// The capture buffer is kept below roughly this size so a command that
/// prints endlessly (`yes`, a log tail) cannot exhaust memory before its
/// timeout. Only 30,000 characters are shown in the end anyway.
const BUFFER_LIMIT_BYTES: usize = 4 * 1024 * 1024;
/// When the buffer is compacted, this many bytes of the beginning are kept…
const BUFFER_HEAD_BYTES: usize = 1024 * 1024;
/// …and this many of the end.
const BUFFER_TAIL_BYTES: usize = 2 * 1024 * 1024;

/// Runs a command in the platform's shell (bash or sh on Unix, PowerShell on
/// Windows). Provider API keys (ANTHROPIC_API_KEY and OPENAI_API_KEY) are
/// removed from the child environment, so commands cannot echo them to the model.
#[derive(Debug, Default, Clone, Copy)]
pub struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        let shell = detect_shell();
        let syntax_hint = match shell.kind {
            ShellKind::Bash | ShellKind::Sh => "Use POSIX shell syntax.".to_string(),
            ShellKind::Pwsh | ShellKind::WindowsPowerShell => {
                "Use PowerShell syntax, not cmd.exe or bash syntax. When a native program \
                 fails, PowerShell reports exit code 1 rather than the program's own code; end \
                 the command with `exit $LASTEXITCODE` if you need the exact code."
                    .to_string()
            }
        };
        ToolSpec {
            name: "shell".to_string(),
            description: format!(
                "Run a shell command on the user's machine and return its output. Commands run \
                 with {shell_name} on {os}. {syntax_hint} Each call starts a fresh shell in the \
                 working directory, so `cd` and variables do not carry over to the next call. \
                 Stdin is closed: interactive prompts fail, so pass flags such as `--yes` or \
                 `--no-pager` where needed. Stdout and stderr are returned together; if the exit \
                 code is not 0, it is stated on the last line. Output over {MAX_OUTPUT_CHARS} \
                 characters is shortened by cutting the middle. The command is stopped after \
                 `timeout_ms` (default {DEFAULT_TIMEOUT_MS} ms), so do not start servers or \
                 other processes that never exit. Prefer the read, write and edit tools for \
                 working with files.",
                shell_name = shell.kind.name(),
                os = operating_system_name(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": format!("The command to run with {}.", shell.kind.name())
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TIMEOUT_MS,
                        "description": format!("How long the command may run, in milliseconds, before it is stopped. Defaults to {DEFAULT_TIMEOUT_MS}; at most {MAX_TIMEOUT_MS}.")
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn summarize(&self, input: &Value) -> String {
        match input.get("command").and_then(Value::as_str) {
            Some(command) => format!("shell: {}", one_line(command, 100)),
            None => "shell: ?".to_string(),
        }
    }

    fn access(&self, input: &Value, _ctx: &ToolContext) -> Access {
        match input.get("command").and_then(Value::as_str) {
            Some(command) if !command.is_empty() => Access::Execute {
                command: command.to_string(),
            },
            _ => Access::Unknown,
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        if ctx.cancel.is_cancelled() {
            return ToolOutput::cancelled();
        }
        run_command(&input, ctx).await.unwrap_or_else(|error| error)
    }
}

/// How the wait for a running command ended.
enum Ending {
    /// The command exited (or waiting for it failed).
    Exited(std::io::Result<ExitStatus>),
    /// The timeout passed first.
    TimedOut,
    /// The call was cancelled first.
    Cancelled,
}

async fn run_command(input: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let args = as_object(input)?;
    let command_text = required_non_empty_string(args, "command")?;
    let timeout_ms = optional_positive_integer(args, "timeout_ms")?.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(ToolOutput::error(format!(
            "Argument `timeout_ms` must be at most {MAX_TIMEOUT_MS} (10 minutes), but got \
             {timeout_ms}."
        )));
    }

    let shell = detect_shell();
    let mut command = shell_command(shell, command_text);
    remove_provider_credentials(&mut command);
    command
        .current_dir(&ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // If the tool call itself is cancelled (the future is dropped), at
        // least the shell is killed rather than left running.
        .kill_on_drop(true);
    // Start the shell as the leader of a new process group, so that on a
    // timeout we can kill it together with everything it started.
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().map_err(|error| {
        ToolOutput::error(format!(
            "Could not start {} to run the command: {error}.",
            shell.kind.name()
        ))
    })?;

    // Read both pipes in background tasks into one shared buffer. Reading
    // must happen while the command runs: a pipe holds only a few kilobytes,
    // and a command whose pipe is full blocks forever.
    let captured = Arc::new(Mutex::new(CapturedOutput::default()));
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(tokio::spawn(copy_into(stdout, Arc::clone(&captured))));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(tokio::spawn(copy_into(stderr, Arc::clone(&captured))));
    }

    let timeout = Duration::from_millis(timeout_ms);
    // Wait for whichever comes first: the command exits, the timeout passes,
    // or the call is cancelled.
    let ending = tokio::select! {
        waited = tokio::time::timeout(timeout, child.wait()) => match waited {
            Ok(result) => Ending::Exited(result),
            Err(_elapsed) => Ending::TimedOut,
        },
        () = ctx.cancel.cancelled() => Ending::Cancelled,
    };

    match ending {
        Ending::Exited(Ok(status)) => {
            let pipes_closed = wait_for_readers(readers).await;
            let mut text = take_text(&captured);
            if !pipes_closed {
                text.push_str(
                    "\n[A process started by the command is still running and holding the \
                     output open; anything it prints from now on is not captured.]\n",
                );
            }
            Ok(finish(text, status))
        }
        Ending::Exited(Err(error)) => {
            kill_process_tree(&mut child).await;
            wait_for_readers(readers).await;
            Err(ToolOutput::error(format!(
                "Could not wait for the command to finish: {error}."
            )))
        }
        Ending::TimedOut => {
            kill_process_tree(&mut child).await;
            wait_for_readers(readers).await;
            let text = take_text(&captured);
            Err(ToolOutput::error(format!(
                "The command timed out after {timeout_ms} ms and was stopped. If it needs more \
                 time, run it again with a larger `timeout_ms` (at most {MAX_TIMEOUT_MS}). \
                 Output before the timeout:\n{}",
                or_no_output(&text)
            )))
        }
        Ending::Cancelled => {
            // The same path as a timeout: kill the whole process tree, then
            // collect what was printed. Both steps are bounded in time, so
            // cancelling never waits on a command that refuses to stop.
            kill_process_tree(&mut child).await;
            wait_for_readers(readers).await;
            let text = take_text(&captured);
            Err(ToolOutput::error(format!(
                "{} The command was stopped. Output before it was stopped:\n{}",
                ToolOutput::cancelled().content,
                or_no_output(&text)
            )))
        }
    }
}

/// The text, or a note saying there was none.
fn or_no_output(text: &str) -> &str {
    if text.is_empty() { "(no output)" } else { text }
}

/// Builds the final result from the captured output and the exit status.
fn finish(mut text: String, status: ExitStatus) -> ToolOutput {
    if text.is_empty() {
        text.push_str("(no output)");
    }
    match describe_failure(status) {
        None => ToolOutput::ok(text),
        Some(failure) => {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&failure);
            ToolOutput::error(text)
        }
    }
}

/// Describes a non-successful exit, or returns `None` for success.
fn describe_failure(status: ExitStatus) -> Option<String> {
    if status.success() {
        return None;
    }
    if let Some(code) = status.code() {
        return Some(format!("Exit code: {code}"));
    }
    // On Unix a process killed by a signal has no exit code.
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Some(format!("Killed by signal {signal}"));
        }
    }
    Some("The command ended without an exit code.".to_string())
}

/// Which shell runs the commands.
///
/// All four variants exist on every platform so that the code handling them
/// is compiled (and type-checked) everywhere; each platform only ever picks
/// its own two, hence the `dead_code` allowances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    #[cfg_attr(windows, allow(dead_code))]
    Bash,
    #[cfg_attr(windows, allow(dead_code))]
    Sh,
    #[cfg_attr(not(windows), allow(dead_code))]
    Pwsh,
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsPowerShell,
}

impl ShellKind {
    /// The name shown to the model.
    fn name(self) -> &'static str {
        match self {
            ShellKind::Bash => "bash",
            ShellKind::Sh => "sh",
            ShellKind::Pwsh => "PowerShell 7 (pwsh)",
            ShellKind::WindowsPowerShell => "Windows PowerShell 5.1 (powershell.exe)",
        }
    }
}

/// The shell program and its kind.
#[derive(Debug)]
struct Shell {
    kind: ShellKind,
    program: PathBuf,
}

/// Finds the shell once and remembers it, because the tool description and
/// every call must agree on which shell is used.
fn detect_shell() -> &'static Shell {
    static SHELL: OnceLock<Shell> = OnceLock::new();
    SHELL.get_or_init(find_shell)
}

#[cfg(not(windows))]
fn find_shell() -> Shell {
    match find_on_path("bash") {
        Some(program) => Shell {
            kind: ShellKind::Bash,
            program,
        },
        // Every POSIX system has `sh`; let the OS look it up.
        None => Shell {
            kind: ShellKind::Sh,
            program: PathBuf::from("sh"),
        },
    }
}

#[cfg(windows)]
fn find_shell() -> Shell {
    match find_on_path("pwsh.exe") {
        Some(program) => Shell {
            kind: ShellKind::Pwsh,
            program,
        },
        // Windows PowerShell ships with every supported Windows version.
        None => Shell {
            kind: ShellKind::WindowsPowerShell,
            program: PathBuf::from("powershell.exe"),
        },
    }
}

/// Looks for an executable file with this exact name in the directories
/// listed in `PATH`.
fn find_on_path(file_name: &str) -> Option<PathBuf> {
    let path_variable = std::env::var_os("PATH")?;
    std::env::split_paths(&path_variable)
        .map(|directory| directory.join(file_name))
        .find(|candidate| candidate.is_file())
}

/// Builds the command line that makes `shell` run `command_text`.
fn shell_command(shell: &Shell, command_text: &str) -> Command {
    let mut command = Command::new(&shell.program);
    match shell.kind {
        ShellKind::Bash | ShellKind::Sh => {
            command.arg("-c").arg(command_text);
        }
        ShellKind::Pwsh | ShellKind::WindowsPowerShell => {
            // No profile: user profiles can be slow, print banners or change
            // behaviour. Non-interactive: fail instead of prompting.
            command
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(command_text);
        }
    }
    command
}

fn operating_system_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        "freebsd" => "FreeBSD",
        other => other,
    }
}

/// Kills the command and, as far as possible, every process it started.
#[cfg(unix)]
async fn kill_process_tree(child: &mut Child) {
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // The shell leads its own process group (see `process_group(0)`), so
        // the group id is the shell's pid. Signalling the group also reaches
        // children and grandchildren that would otherwise keep running and
        // keep our output pipes open.
        let group = nix::unistd::Pid::from_raw(pid);
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(PIPE_GRACE, child.wait()).await;
}

/// Kills the command and, as far as possible, every process it started.
///
/// Limitation: Windows has no process groups that can be killed as a unit
/// without calling the Win32 API (a job object), which needs `unsafe` code or
/// a larger dependency. Instead we ask `taskkill /T` to kill the process tree.
/// It finds children through their parent process id, so a process whose
/// parent has already exited is missed and may keep running. Such a leftover
/// cannot make this tool hang, because we stop reading the output pipes after
/// [`PIPE_GRACE`].
#[cfg(windows)]
async fn kill_process_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        let taskkill = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        let _ = tokio::time::timeout(Duration::from_secs(5), taskkill).await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(PIPE_GRACE, child.wait()).await;
}

/// Copies everything from one pipe into the shared buffer until the pipe
/// closes.
async fn copy_into(mut pipe: impl AsyncRead + Unpin, captured: Arc<Mutex<CapturedOutput>>) {
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => lock(&captured).push(&chunk[..read]),
        }
    }
}

/// Waits up to [`PIPE_GRACE`] for the pipe readers to finish and stops the
/// ones that do not. Returns whether all of them finished on their own.
async fn wait_for_readers(readers: Vec<JoinHandle<()>>) -> bool {
    let deadline = tokio::time::Instant::now() + PIPE_GRACE;
    let mut all_finished = true;
    for mut reader in readers {
        if tokio::time::timeout_at(deadline, &mut reader)
            .await
            .is_err()
        {
            reader.abort();
            all_finished = false;
        }
    }
    all_finished
}

/// Locks the buffer. A poisoned lock (a reader task panicked while holding
/// it) still holds usable bytes, so we take them rather than panic too.
fn lock(captured: &Mutex<CapturedOutput>) -> std::sync::MutexGuard<'_, CapturedOutput> {
    captured
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Turns the captured bytes into the text shown to the model.
fn take_text(captured: &Mutex<CapturedOutput>) -> String {
    let captured = lock(captured);
    // Commands may print bytes that are not UTF-8 (other encodings, binary
    // data); those become U+FFFD replacement characters.
    let text = String::from_utf8_lossy(&captured.bytes);
    shorten(&text, captured.omitted_bytes)
}

/// The output collected so far, with a bounded size.
#[derive(Debug, Default)]
struct CapturedOutput {
    bytes: Vec<u8>,
    /// How many bytes were already dropped from the middle to bound memory.
    omitted_bytes: usize,
}

impl CapturedOutput {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > BUFFER_LIMIT_BYTES {
            // Drop the middle, keeping a beginning and an end that are both
            // far larger than what `shorten` will finally keep.
            let middle_end = self.bytes.len() - BUFFER_TAIL_BYTES;
            self.bytes.drain(BUFFER_HEAD_BYTES..middle_end);
            self.omitted_bytes += middle_end - BUFFER_HEAD_BYTES;
        }
    }
}

/// Shortens text over [`MAX_OUTPUT_CHARS`] characters by keeping its
/// beginning and end and replacing the middle with a marker.
///
/// `already_omitted` counts bytes dropped earlier from the middle of the
/// capture buffer; they are added to the number in the marker. For ASCII
/// output bytes and characters are the same; otherwise the count is a slight
/// overestimate.
fn shorten(text: &str, already_omitted: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= MAX_OUTPUT_CHARS && already_omitted == 0 {
        return text.to_string();
    }
    let head_chars = KEPT_HEAD_CHARS.min(total_chars);
    let tail_start_char = total_chars.saturating_sub(KEPT_TAIL_CHARS).max(head_chars);
    let omitted = tail_start_char - head_chars + already_omitted;

    let head_end = byte_index_of_char(text, head_chars);
    let tail_start = byte_index_of_char(text, tail_start_char);
    format!(
        "{}\n\n[... {omitted} characters omitted ...]\n\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// The byte position where the character with this index starts, so we
/// never slice through the middle of a multi-byte character.
fn byte_index_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte_index, _)| byte_index)
}

/// Keep provider credentials out of commands and their descendants.
fn remove_provider_credentials(command: &mut Command) {
    command
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn context(dir: &tempfile::TempDir) -> ToolContext {
        ToolContext::new(dir.path())
    }

    async fn run(command: &str) -> ToolOutput {
        let dir = tempfile::tempdir().unwrap();
        ShellTool
            .call(json!({ "command": command }), &context(&dir))
            .await
    }

    #[tokio::test]
    async fn returns_the_output_of_a_successful_command() {
        let output = run("echo hello").await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("hello"));
        assert!(!output.content.contains("Exit code"));
    }

    #[tokio::test]
    async fn reports_a_non_zero_exit_code() {
        // `exit` means the same in bash, sh and PowerShell.
        let output = run("echo before; exit 3").await;
        assert!(output.is_error);
        assert!(output.content.contains("before"));
        assert!(
            output.content.trim_end().ends_with("Exit code: 3"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn says_so_when_there_is_no_output() {
        let output = run("exit 0").await;
        assert!(!output.is_error);
        assert_eq!(output.content, "(no output)");
    }

    #[tokio::test]
    async fn captures_stdout_and_stderr_together() {
        #[cfg(unix)]
        let command = "echo to-stdout; echo to-stderr >&2";
        #[cfg(windows)]
        let command = "Write-Output to-stdout; [Console]::Error.WriteLine('to-stderr')";
        let output = run(command).await;
        assert!(output.content.contains("to-stdout"), "{}", output.content);
        assert!(output.content.contains("to-stderr"), "{}", output.content);
    }

    #[tokio::test]
    async fn runs_in_the_working_directory() {
        // Compare by listing a file rather than printing the directory name:
        // temp paths differ in spelling (symlinks on macOS, short 8.3 names
        // on Windows) even when they point to the same directory.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker-for-cwd-test.txt"), "").unwrap();
        #[cfg(unix)]
        let command = "ls";
        #[cfg(windows)]
        let command = "Get-ChildItem -Name";
        let output = ShellTool
            .call(json!({ "command": command }), &context(&dir))
            .await;
        assert!(
            output.content.contains("marker-for-cwd-test.txt"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn stdin_is_closed() {
        // With an open stdin these would wait for input until the timeout.
        #[cfg(unix)]
        let command = "cat; echo done";
        #[cfg(windows)]
        let command = "$null = [Console]::In.ReadToEnd(); 'done'";
        let dir = tempfile::tempdir().unwrap();
        let output = ShellTool
            .call(
                json!({ "command": command, "timeout_ms": 20000 }),
                &context(&dir),
            )
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("done"));
    }

    #[tokio::test]
    async fn shortens_long_output_keeping_both_ends() {
        #[cfg(unix)]
        let command = r#"i=0; while [ $i -lt 5000 ]; do echo "line $i"; i=$((i+1)); done"#;
        #[cfg(windows)]
        let command = r#"0..4999 | ForEach-Object { "line $_" }"#;
        let output = run(command).await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.starts_with("line 0"));
        assert!(output.content.trim_end().ends_with("line 4999"));
        assert!(output.content.contains("characters omitted"));
        assert!(output.content.chars().count() < MAX_OUTPUT_CHARS + 100);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_the_command_and_its_children_without_hanging() {
        // The backgrounded `sleep` is a child that keeps the output pipes
        // open; without killing the whole process group we would wait for it.
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let output = ShellTool
            .call(
                json!({ "command": "echo started; sleep 30 & sleep 30", "timeout_ms": 500 }),
                &context(&dir),
            )
            .await;
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(output.is_error);
        assert!(output.content.contains("timed out"), "{}", output.content);
        assert!(output.content.contains("started"), "{}", output.content);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_lingering_background_process_does_not_block_a_finished_command() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let output = ShellTool
            .call(json!({ "command": "sleep 30 & echo done" }), &context(&dir))
            .await;
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("done"));
        assert!(output.content.contains("still running"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timeout_kills_the_command_and_its_children_without_hanging() {
        // `ping` is a native child process that inherits the output pipes.
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let output = ShellTool
            .call(
                json!({ "command": "Write-Output started; ping -n 30 127.0.0.1", "timeout_ms": 3000 }),
                &context(&dir),
            )
            .await;
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(output.is_error);
        assert!(output.content.contains("timed out"), "{}", output.content);
    }

    #[tokio::test]
    async fn validates_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            (json!({}), "`command`"),
            (json!({ "command": 5 }), "`command`"),
            (json!({ "command": "" }), "`command`"),
            (
                json!({ "command": "echo", "timeout_ms": 0 }),
                "`timeout_ms`",
            ),
            (
                json!({ "command": "echo", "timeout_ms": 600001 }),
                "`timeout_ms`",
            ),
            (
                json!({ "command": "echo", "timeout_ms": "fast" }),
                "`timeout_ms`",
            ),
            (json!("echo hi"), "JSON object"),
        ];
        for (input, expected) in cases {
            let output = ShellTool.call(input, &context(&dir)).await;
            assert!(output.is_error);
            assert!(output.content.contains(expected), "{}", output.content);
        }
    }

    #[test]
    fn shorten_keeps_short_text_unchanged() {
        assert_eq!(shorten("abc", 0), "abc");
        let exactly_max = "x".repeat(MAX_OUTPUT_CHARS);
        assert_eq!(shorten(&exactly_max, 0), exactly_max);
    }

    #[test]
    fn shorten_keeps_more_of_the_end_and_counts_what_it_drops() {
        let text = format!(
            "{}{}{}",
            "h".repeat(KEPT_HEAD_CHARS),
            "m".repeat(5000),
            "é".repeat(KEPT_TAIL_CHARS)
        );
        let short = shorten(&text, 0);
        assert!(short.starts_with(&"h".repeat(KEPT_HEAD_CHARS)));
        assert!(short.ends_with(&"é".repeat(KEPT_TAIL_CHARS)));
        assert!(short.contains("[... 5000 characters omitted ...]"));
        assert!(!short.contains("mm"));
        assert_eq!(
            shorten("abc", 7),
            "abc\n\n[... 7 characters omitted ...]\n\n"
        );
    }

    #[test]
    fn capture_buffer_stays_bounded() {
        let mut captured = CapturedOutput::default();
        let chunk = vec![b'x'; 100_000];
        for _ in 0..100 {
            captured.push(&chunk);
        }
        assert!(captured.bytes.len() <= BUFFER_LIMIT_BYTES);
        assert_eq!(captured.bytes.len() + captured.omitted_bytes, 10_000_000);
    }

    #[test]
    fn summarize_shows_only_the_first_line_cut_short() {
        assert_eq!(
            ShellTool.summarize(&json!({ "command": "cargo test" })),
            "shell: cargo test"
        );
        assert_eq!(
            ShellTool.summarize(&json!({ "command": "cd x\ncargo build" })),
            "shell: cd x…"
        );
        let long = ShellTool.summarize(&json!({ "command": "ü".repeat(500) }));
        assert_eq!(long.chars().count(), "shell: ".len() + 100 + 1);
        assert_eq!(ShellTool.summarize(&json!({ "command": null })), "shell: ?");
        assert_eq!(ShellTool.summarize(&json!(17)), "shell: ?");
    }

    #[test]
    fn description_names_the_shell_and_operating_system() {
        let description = ShellTool.spec().description;
        assert!(description.contains(detect_shell().kind.name()));
        assert!(description.contains(operating_system_name()));
    }

    #[tokio::test]
    async fn does_nothing_once_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        ctx.cancel.cancel();
        let output = ShellTool
            .call(json!({ "command": "echo hi > made.txt" }), &ctx)
            .await;
        assert_eq!(output, ToolOutput::cancelled());
        assert!(!dir.path().join("made.txt").exists());
    }

    #[test]
    fn access_is_the_full_command() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        let command = "cd sub && cargo test\nrm -rf target";
        assert_eq!(
            ShellTool.access(&json!({ "command": command, "timeout_ms": 5 }), &ctx),
            Access::Execute {
                command: command.to_string()
            }
        );
        for malformed in [
            json!({}),
            json!({ "command": "" }),
            json!({ "command": 1 }),
            json!(null),
        ] {
            assert_eq!(
                ShellTool.access(&malformed, &ctx),
                Access::Unknown,
                "{malformed}"
            );
        }
    }

    /// Waits until `file` exists and is not empty, which the command under
    /// test uses to say it is running. Returns its trimmed content. The bytes
    /// are decoded leniently because Windows PowerShell may not write UTF-8.
    async fn wait_for_file(file: &std::path::Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(bytes) = std::fs::read(file) {
                if !bytes.is_empty() {
                    return String::from_utf8_lossy(&bytes).trim().to_string();
                }
            }
            assert!(Instant::now() < deadline, "the command never started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_kills_the_command_and_its_children_without_hanging() {
        // The backgrounded `sleep` keeps the output pipes open and would
        // outlive the shell if only the shell were killed. Its process id is
        // written to a file so the test can check that it is gone.
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        let cancel = ctx.cancel.clone();
        let call = tokio::spawn(async move {
            ShellTool
                .call(
                    json!({ "command": "echo started; sleep 30 & echo $! > child.pid; wait" }),
                    &ctx,
                )
                .await
        });

        let pid: i32 = wait_for_file(&dir.path().join("child.pid"))
            .await
            .parse()
            .unwrap();
        let cancelled_at = Instant::now();
        cancel.cancel();
        let output = call.await.unwrap();
        assert!(cancelled_at.elapsed() < Duration::from_secs(5));
        assert!(output.is_error);
        assert!(output.content.contains("cancelled"), "{}", output.content);
        assert!(output.content.contains("started"), "{}", output.content);

        // The child may linger for a moment as a zombie until it is reaped,
        // and signalling a zombie still succeeds, so poll until it is gone.
        let child = nix::unistd::Pid::from_raw(pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        while nix::sys::signal::kill(child, None).is_ok() {
            assert!(Instant::now() < deadline, "process {pid} is still running");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancelling_kills_the_command_and_its_children_without_hanging() {
        // `ping` is a native child process that inherits the output pipes.
        // The marker file says PowerShell is running before we cancel.
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        let cancel = ctx.cancel.clone();
        let call = tokio::spawn(async move {
            ShellTool
                .call(
                    json!({ "command": "Write-Output started; Set-Content -Path started.txt -Value yes; ping -n 30 127.0.0.1" }),
                    &ctx,
                )
                .await
        });

        wait_for_file(&dir.path().join("started.txt")).await;
        let cancelled_at = Instant::now();
        cancel.cancel();
        let output = call.await.unwrap();
        assert!(cancelled_at.elapsed() < Duration::from_secs(20));
        assert!(output.is_error);
        assert!(output.content.contains("cancelled"), "{}", output.content);
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[tokio::test]
    async fn commands_do_not_inherit_provider_keys() {
        let script = if cfg!(windows) {
            r#"Write-Output "$env:ANTHROPIC_API_KEY/$env:OPENAI_API_KEY""#
        } else {
            r#"printf '%s/%s' "$ANTHROPIC_API_KEY" "$OPENAI_API_KEY""#
        };
        let mut command = shell_command(detect_shell(), script);
        // No process-wide environment mutation: this test is safe in parallel.
        command
            .env("ANTHROPIC_API_KEY", "dummy-anthropic")
            .env("OPENAI_API_KEY", "dummy-openai");
        remove_provider_credentials(&mut command);
        let output = command.output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "/");
    }
}

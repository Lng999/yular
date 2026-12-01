//! Built-in tools the agent can call: read, write, edit, shell, search.
//!
//! A tool is anything that implements [`Tool`]. The core knows tools only
//! through that trait: it shows their [`ToolSpec`]s to the model, asks the user
//! for approval where needed, and feeds each [`ToolOutput`] back to the model.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use yular_protocol::ToolSpec;

mod args;
mod edit;
mod read;
mod shell;
mod write;

pub use edit::EditTool;
pub use read::ReadTool;
pub use shell::ShellTool;
pub use write::WriteTool;

/// What a tool knows about the session it runs in.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// The session's working directory, as an absolute path. Relative paths in
    /// a tool's arguments are resolved against it, and commands start in it.
    pub cwd: PathBuf,
    /// Tells the call to stop.
    ///
    /// When the token is cancelled, a running tool stops what it is doing and
    /// returns promptly with [`ToolOutput::cancelled`]; a tool that has not
    /// started yet returns that at once, without doing anything. "Promptly"
    /// means within a few seconds at most, even if the work it started (such
    /// as a process the `shell` tool ran) does not cooperate.
    pub cancel: CancellationToken,
}

impl ToolContext {
    /// A context for the given working directory, with a token that nothing
    /// has cancelled.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            cancel: CancellationToken::new(),
        }
    }
}

/// What a tool call would touch, worked out from its arguments alone.
///
/// The permission engine decides on this rather than on the raw arguments,
/// so every tool states its effect in the same few terms.
///
/// Paths are absolute: a relative path in the arguments is resolved against
/// [`ToolContext::cwd`], and the result is normalized lexically, meaning `.`
/// and `..` components are removed by looking at the text alone. The file
/// system is not consulted, so symbolic links are not resolved and the path
/// need not exist; a check that cares about where a path really leads must
/// resolve links itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Reads this file.
    Read {
        /// The file, as an absolute, lexically normalized path.
        path: PathBuf,
    },
    /// Creates or changes this file.
    Write {
        /// The file, as an absolute, lexically normalized path.
        path: PathBuf,
    },
    /// Runs this command line.
    Execute {
        /// The full command, exactly as the model wrote it.
        command: String,
    },
    /// The arguments are malformed, so nothing can be said. The call itself
    /// would fail with an error message.
    Unknown,
}

/// What a tool call produced, as it will be shown to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// The result, or an error message the model can act on.
    pub content: String,
    /// Whether the call failed.
    pub is_error: bool,
}

impl ToolOutput {
    /// A successful result.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    /// A failed call. The message should tell the model what went wrong and,
    /// where possible, what to do instead.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }

    /// The result of a call that stopped, or never started, because
    /// [`ToolContext::cancel`] was cancelled.
    pub fn cancelled() -> Self {
        Self::error("The tool call was cancelled before it finished.")
    }
}

/// Something the model can ask yular to do.
#[async_trait]
pub trait Tool: Send + Sync {
    /// How the tool is described to the model.
    fn spec(&self) -> ToolSpec;

    /// Whether the tool only observes. A read-only tool changes nothing on the
    /// machine and runs without asking the user; every other tool needs
    /// approval before each call.
    fn is_read_only(&self) -> bool;

    /// A one-line description of a call with these arguments, shown to the
    /// user in approval prompts and progress output (for example
    /// `edit src/main.rs`). Must not panic on malformed arguments.
    fn summarize(&self, input: &Value) -> String;

    /// What a call with these arguments would read, write or run (see
    /// [`Access`]). Must not panic, whatever the input; arguments it cannot
    /// make sense of give [`Access::Unknown`].
    fn access(&self, input: &Value, ctx: &ToolContext) -> Access;

    /// Runs the tool.
    ///
    /// Never panics and never returns a Rust error: every failure, including
    /// malformed arguments, is reported as [`ToolOutput::error`] so the model
    /// can see it and react.
    ///
    /// Must honour [`ToolContext::cancel`]: if the token is already cancelled,
    /// return [`ToolOutput::cancelled`] without doing anything; if it is
    /// cancelled while the tool runs, stop and return it promptly.
    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput;
}

/// Every tool that ships with yular, in the order they are shown to the model.
pub fn builtin_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool),
        Arc::new(WriteTool),
        Arc::new(EditTool),
        Arc::new(ShellTool),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_tools_come_in_order_and_only_read_is_read_only() {
        let tools = builtin_tools();
        let names: Vec<String> = tools.iter().map(|tool| tool.spec().name).collect();
        assert_eq!(names, ["read", "write", "edit", "shell"]);
        let read_only: Vec<bool> = tools.iter().map(|tool| tool.is_read_only()).collect();
        assert_eq!(read_only, [true, false, false, false]);
        // No tool's `access` may panic, whatever it is given.
        let ctx = ToolContext::new(std::env::temp_dir());
        let inputs = [
            serde_json::json!(null),
            serde_json::json!("text"),
            serde_json::json!([1, 2]),
            serde_json::json!({ "path": { "nested": true }, "command": [] }),
        ];
        for tool in &tools {
            for input in &inputs {
                assert_eq!(tool.access(input, &ctx), Access::Unknown);
            }
        }
        for tool in &tools {
            let spec = tool.spec();
            assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
            assert!(!spec.description.is_empty());
        }
    }
}

//! Built-in tools the agent can call: read, write, edit, shell, search.
//!
//! A tool is anything that implements [`Tool`]. The core knows tools only
//! through that trait: it shows their [`ToolSpec`]s to the model, asks the user
//! for approval where needed, and feeds each [`ToolOutput`] back to the model.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolContext {
    /// The session's working directory, as an absolute path. Relative paths in
    /// a tool's arguments are resolved against it, and commands start in it.
    pub cwd: PathBuf,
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

    /// Runs the tool.
    ///
    /// Never panics and never returns a Rust error: every failure, including
    /// malformed arguments, is reported as [`ToolOutput::error`] so the model
    /// can see it and react.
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
        for tool in &tools {
            let spec = tool.spec();
            assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
            assert!(!spec.description.is_empty());
        }
    }
}

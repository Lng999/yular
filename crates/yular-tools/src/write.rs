//! The `write` tool: creates a file or replaces its whole content.

use async_trait::async_trait;
use serde_json::{Value, json};
use yular_protocol::ToolSpec;

use crate::args::{
    as_object, path_argument, required_non_empty_string, required_string, resolve_path,
    summary_field,
};
use crate::read::io_error;
use crate::{Access, Tool, ToolContext, ToolOutput};

/// Writes a whole file, creating it and any missing parent directories.
#[derive(Debug, Default, Clone, Copy)]
pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write".to_string(),
            description: "Write a file with exactly the given content. Creates the file (and any \
                 missing parent directories) or completely replaces an existing file. Use it for \
                 new files and for rewriting a file from scratch; to change part of an existing \
                 file, use `edit` instead, which is safer and cheaper. The content is written as \
                 is: no line-number prefixes, and include the final newline if the file should \
                 end with one."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The file to write. Relative paths are resolved against the working directory."
                    },
                    "content": {
                        "type": "string",
                        "description": "The complete new content of the file."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        }
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn summarize(&self, input: &Value) -> String {
        let path = summary_field(input, "path");
        match input.get("content").and_then(Value::as_str) {
            Some(content) => format!("write {path} ({})", plural_lines(count_lines(content))),
            None => format!("write {path}"),
        }
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        match path_argument(input, ctx) {
            Some(path) => Access::Write { path },
            None => Access::Unknown,
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        if ctx.cancel.is_cancelled() {
            return ToolOutput::cancelled();
        }
        write_file(&input, ctx).await.unwrap_or_else(|error| error)
    }
}

async fn write_file(input: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let args = as_object(input)?;
    let path_arg = required_non_empty_string(args, "path")?;
    let content = required_string(args, "content")?;
    let path = resolve_path(ctx, path_arg);

    let existed = match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_dir() => {
            return Err(ToolOutput::error(format!(
                "{path_arg} is an existing directory; choose a file path instead."
            )));
        }
        Ok(_) => true,
        Err(_) => false,
    };

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|error| {
            ToolOutput::error(format!(
                "Could not create the parent directories of {path_arg}: {error}."
            ))
        })?;
    }
    tokio::fs::write(&path, content)
        .await
        .map_err(|error| io_error(path_arg, &error))?;

    let verb = if existed { "Overwrote" } else { "Created" };
    Ok(ToolOutput::ok(format!(
        "{verb} {path_arg} ({}).",
        plural_lines(count_lines(content))
    )))
}

/// Counts lines the way an editor shows them: a final newline does not start
/// an extra line, and an empty file has none.
fn count_lines(content: &str) -> usize {
    content.lines().count()
}

fn plural_lines(count: usize) -> String {
    if count == 1 {
        "1 line".to_string()
    } else {
        format!("{count} lines")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(dir: &tempfile::TempDir) -> ToolContext {
        ToolContext::new(dir.path())
    }

    #[tokio::test]
    async fn creates_a_file_and_its_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let output = WriteTool
            .call(
                json!({ "path": "deep/er/new.txt", "content": "a\nb\nc\n" }),
                &context(&dir),
            )
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.starts_with("Created"));
        assert!(output.content.contains("3 lines"));
        let written = std::fs::read(dir.path().join("deep").join("er").join("new.txt")).unwrap();
        assert_eq!(written, b"a\nb\nc\n");
    }

    #[tokio::test]
    async fn overwrites_an_existing_file_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old content that is longer\n").unwrap();
        let output = WriteTool
            .call(
                json!({ "path": "a.txt", "content": "new\r\nno final newline" }),
                &context(&dir),
            )
            .await;
        assert!(!output.is_error);
        assert!(output.content.starts_with("Overwrote"));
        assert!(output.content.contains("2 lines"));
        assert_eq!(std::fs::read(&file).unwrap(), b"new\r\nno final newline");
    }

    #[tokio::test]
    async fn writes_an_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let output = WriteTool
            .call(json!({ "path": "empty", "content": "" }), &context(&dir))
            .await;
        assert!(!output.is_error);
        assert!(output.content.contains("0 lines"));
        assert_eq!(std::fs::read(dir.path().join("empty")).unwrap(), b"");
    }

    #[tokio::test]
    async fn refuses_to_replace_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let output = WriteTool
            .call(json!({ "path": "sub", "content": "x" }), &context(&dir))
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("directory"));
    }

    #[tokio::test]
    async fn validates_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let missing = WriteTool
            .call(json!({ "path": "a.txt" }), &context(&dir))
            .await;
        assert!(missing.is_error);
        assert!(missing.content.contains("`content`"));

        let wrong = WriteTool
            .call(json!({ "path": ["a"], "content": "x" }), &context(&dir))
            .await;
        assert!(wrong.is_error);
        assert!(wrong.content.contains("`path`"));
        assert!(!dir.path().join("a.txt").exists());
    }

    #[test]
    fn summarize_never_panics() {
        assert_eq!(
            WriteTool.summarize(&json!({ "path": "src/new.rs", "content": "a\nb\n" })),
            "write src/new.rs (2 lines)"
        );
        assert_eq!(
            WriteTool.summarize(&json!({ "path": "x", "content": 3 })),
            "write x"
        );
        assert_eq!(WriteTool.summarize(&json!(42)), "write ?");
    }

    #[tokio::test]
    async fn does_nothing_once_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        ctx.cancel.cancel();
        let output = WriteTool
            .call(json!({ "path": "a.txt", "content": "x" }), &ctx)
            .await;
        assert_eq!(output, ToolOutput::cancelled());
        assert!(!dir.path().join("a.txt").exists());
    }

    #[test]
    fn access_is_a_write_of_the_normalized_path() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        assert_eq!(
            WriteTool.access(&json!({ "path": "./new/../b.txt", "content": "x" }), &ctx),
            Access::Write {
                path: dir.path().join("b.txt")
            }
        );
        for malformed in [json!(null), json!({ "path": "" }), json!({ "path": ["a"] })] {
            assert_eq!(
                WriteTool.access(&malformed, &ctx),
                Access::Unknown,
                "{malformed}"
            );
        }
    }
}

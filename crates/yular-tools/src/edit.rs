//! The `edit` tool: replaces an exact piece of text in an existing file.

use async_trait::async_trait;
use serde_json::{Value, json};
use yular_protocol::ToolSpec;

use crate::args::{
    as_object, optional_bool, path_argument, required_non_empty_string, required_string,
    resolve_path, summary_field,
};
use crate::read::io_error;
use crate::{Access, Tool, ToolContext, ToolOutput};

/// Replaces an exact, unique occurrence of some text in a file.
#[derive(Debug, Default, Clone, Copy)]
pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".to_string(),
            description: "Change part of an existing file by replacing an exact piece of text. \
                 Read the file first, then copy the text to change into `old_string` exactly as \
                 it appears, including whitespace and indentation, but without the line-number \
                 prefixes that `read` adds. `old_string` must match exactly one place in the \
                 file: if it matches several, include more surrounding lines to make it unique, \
                 or set `replace_all` to change every occurrence (useful for renaming). This \
                 tool does not create files; use `write` for that. Line endings are handled for \
                 you: in a file with CRLF line endings, plain newlines in your strings match \
                 and are written as CRLF."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The file to edit. Relative paths are resolved against the working directory."
                    },
                    "old_string": {
                        "type": "string",
                        "description": "The exact text to replace. Must not be empty and must match exactly one place unless replace_all is true."
                    },
                    "new_string": {
                        "type": "string",
                        "description": "The text to put in its place. Must differ from old_string. May be empty to delete the text."
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Replace every occurrence instead of requiring a unique match. Defaults to false."
                    }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }),
        }
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn summarize(&self, input: &Value) -> String {
        format!("edit {}", summary_field(input, "path"))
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
        edit_file(&input, ctx).await.unwrap_or_else(|error| error)
    }
}

async fn edit_file(input: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let args = as_object(input)?;
    let path_arg = required_non_empty_string(args, "path")?;
    let old_string = required_string(args, "old_string")?;
    let new_string = required_string(args, "new_string")?;
    let replace_all = optional_bool(args, "replace_all")?.unwrap_or(false);

    if old_string.is_empty() {
        return Err(ToolOutput::error(
            "`old_string` must not be empty. To create a file or replace all of its content, \
             use `write` instead.",
        ));
    }
    if old_string == new_string {
        return Err(ToolOutput::error(
            "`old_string` and `new_string` are identical, so the edit would change nothing.",
        ));
    }

    let path = resolve_path(ctx, path_arg);
    match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_dir() => {
            return Err(ToolOutput::error(format!(
                "{path_arg} is a directory, not a file."
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolOutput::error(format!(
                "File not found: {path_arg}. `edit` only changes existing files; use `write` \
                 to create a new one."
            )));
        }
        Err(error) => return Err(io_error(path_arg, &error)),
    }

    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|error| io_error(path_arg, &error))?;
    let content = String::from_utf8(bytes).map_err(|_| {
        ToolOutput::error(format!(
            "{path_arg} is not a UTF-8 text file, so it cannot be edited with this tool."
        ))
    })?;

    let edited = match replace_text(&content, old_string, new_string, replace_all) {
        Ok(edited) => edited,
        Err(EditError::NoMatch) => {
            return Err(ToolOutput::error(format!(
                "`old_string` was not found in {path_arg}. Read the file again and copy the \
                 text exactly as it appears now, including whitespace and indentation, without \
                 the line-number prefixes."
            )));
        }
        Err(EditError::SeveralMatches(count)) => {
            return Err(ToolOutput::error(format!(
                "`old_string` matches {count} places in {path_arg}, but it must match exactly \
                 one. Include more surrounding lines in `old_string` to make it unique, or set \
                 `replace_all` to true to replace all {count}."
            )));
        }
    };

    // Checked again here because this is the last moment the edit can still
    // be called off without changing anything.
    if ctx.cancel.is_cancelled() {
        return Err(ToolOutput::cancelled());
    }
    tokio::fs::write(&path, &edited.content)
        .await
        .map_err(|error| io_error(path_arg, &error))?;

    let occurrences = if edited.replacements == 1 {
        "1 occurrence".to_string()
    } else {
        format!("{} occurrences", edited.replacements)
    };
    Ok(ToolOutput::ok(format!(
        "Edited {path_arg}: replaced {occurrences}, the first at line {}.",
        edited.first_line
    )))
}

/// The result of a successful replacement.
#[derive(Debug, PartialEq, Eq)]
struct Edited {
    /// The new content of the whole file.
    content: String,
    /// How many occurrences were replaced.
    replacements: usize,
    /// The 1-based line on which the first replacement starts.
    first_line: usize,
}

/// Why a replacement could not be made.
#[derive(Debug, PartialEq, Eq)]
enum EditError {
    NoMatch,
    SeveralMatches(usize),
}

/// Replaces `old` with `new` in `content`, leaving every other byte as it was.
///
/// Line endings get one special case, because models almost always write
/// plain `\n` newlines even when the file uses Windows-style `\r\n`: in a file
/// that contains `\r\n`, both strings are first tried with their newlines
/// converted to `\r\n`, so the match succeeds and the file keeps its line
/// endings. If that finds nothing, the strings are tried exactly as given
/// (for files that mix both kinds of line ending). Nothing else is fuzzy:
/// spaces and tabs must match exactly.
fn replace_text(
    content: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<Edited, EditError> {
    let mut attempts = Vec::new();
    if content.contains("\r\n") {
        attempts.push((to_crlf(old), to_crlf(new)));
    }
    if attempts.first() != Some(&(old.to_string(), new.to_string())) {
        attempts.push((old.to_string(), new.to_string()));
    }

    for (old, new) in &attempts {
        let count = content.matches(old.as_str()).count();
        if count == 0 {
            continue;
        }
        if count > 1 && !replace_all {
            return Err(EditError::SeveralMatches(count));
        }
        // `find` cannot fail here because `count` is at least 1.
        let first_index = content.find(old.as_str()).unwrap_or(0);
        let first_line = content[..first_index].matches('\n').count() + 1;
        let new_content = if replace_all {
            content.replace(old.as_str(), new)
        } else {
            content.replacen(old.as_str(), new, 1)
        };
        return Ok(Edited {
            content: new_content,
            replacements: count,
            first_line,
        });
    }
    Err(EditError::NoMatch)
}

/// Converts every newline to `\r\n`, without doubling existing `\r\n`s.
fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(dir: &tempfile::TempDir) -> ToolContext {
        ToolContext::new(dir.path())
    }

    /// Writes `original` to a file, runs one edit on it, and returns the tool
    /// output together with the file's bytes afterwards.
    async fn edit(original: &[u8], args: Value) -> (ToolOutput, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        std::fs::write(&file, original).unwrap();
        let mut args = args;
        args["path"] = json!("file.txt");
        let output = EditTool.call(args, &context(&dir)).await;
        (output, std::fs::read(&file).unwrap())
    }

    #[tokio::test]
    async fn replaces_a_unique_match_and_reports_the_line() {
        let (output, after) = edit(
            b"fn main() {\n    println!(\"hi\");\n}\n",
            json!({ "old_string": "\"hi\"", "new_string": "\"hello\"" }),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("replaced 1 occurrence"));
        assert!(output.content.contains("line 2"));
        assert_eq!(after, b"fn main() {\n    println!(\"hello\");\n}\n");
    }

    #[tokio::test]
    async fn preserves_everything_else_byte_for_byte() {
        // No final newline, a tab, trailing spaces, a BOM and non-ASCII text
        // must all survive untouched.
        let original = "\u{FEFF}a\tb  \nvalue = 1\nünïcödé\nlast line without newline";
        let (output, after) = edit(
            original.as_bytes(),
            json!({ "old_string": "value = 1", "new_string": "value = 2" }),
        )
        .await;
        assert!(!output.is_error);
        let expected = original.replace("value = 1", "value = 2");
        assert_eq!(after, expected.as_bytes());

        let (_, after) = edit(
            b"keep\nme\n",
            json!({ "old_string": "me", "new_string": "you" }),
        )
        .await;
        assert_eq!(after, b"keep\nyou\n");
    }

    #[tokio::test]
    async fn refuses_an_ambiguous_match() {
        let original = b"x = 1\nx = 1\nx = 1\n";
        let (output, after) = edit(
            original,
            json!({ "old_string": "x = 1", "new_string": "x = 2" }),
        )
        .await;
        assert!(output.is_error);
        assert!(output.content.contains("matches 3 places"));
        assert!(output.content.contains("replace_all"));
        assert_eq!(after, original);
    }

    #[tokio::test]
    async fn replace_all_changes_every_occurrence() {
        let (output, after) = edit(
            b"a\nold\nb old\n",
            json!({ "old_string": "old", "new_string": "new", "replace_all": true }),
        )
        .await;
        assert!(!output.is_error);
        assert!(output.content.contains("replaced 2 occurrences"));
        assert!(output.content.contains("line 2"));
        assert_eq!(after, b"a\nnew\nb new\n");
    }

    #[tokio::test]
    async fn no_match_tells_the_model_to_reread() {
        let original = b"    indented\n";
        // A tab where the file has spaces must not match: whitespace is
        // never fuzzy.
        let (output, after) = edit(
            original,
            json!({ "old_string": "\tindented", "new_string": "x" }),
        )
        .await;
        assert!(output.is_error);
        assert!(output.content.contains("not found"));
        assert!(output.content.contains("Read the file again"));
        assert!(output.content.contains("indentation"));
        assert_eq!(after, original);
    }

    #[tokio::test]
    async fn lf_strings_match_a_crlf_file_and_keep_crlf() {
        let (output, after) = edit(
            b"one\r\ntwo\r\nthree\r\n",
            json!({ "old_string": "one\ntwo\n", "new_string": "uno\ndos\nextra\n" }),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(after, b"uno\r\ndos\r\nextra\r\nthree\r\n");

        // A single-line old_string with a multi-line new_string also gets CRLF.
        let (_, after) = edit(
            b"a\r\nb\r\n",
            json!({ "old_string": "a", "new_string": "a\nadded" }),
        )
        .await;
        assert_eq!(after, b"a\r\nadded\r\nb\r\n");
    }

    #[tokio::test]
    async fn rejects_empty_and_identical_strings() {
        let (empty, _) = edit(b"text\n", json!({ "old_string": "", "new_string": "x" })).await;
        assert!(empty.is_error);
        assert!(empty.content.contains("must not be empty"));

        let (same, _) = edit(
            b"text\n",
            json!({ "old_string": "text", "new_string": "text" }),
        )
        .await;
        assert!(same.is_error);
        assert!(same.content.contains("identical"));
    }

    #[tokio::test]
    async fn does_not_create_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let output = EditTool
            .call(
                json!({ "path": "missing.txt", "old_string": "a", "new_string": "b" }),
                &context(&dir),
            )
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("not found"));
        assert!(output.content.contains("`write`"));
        assert!(!dir.path().join("missing.txt").exists());
    }

    #[tokio::test]
    async fn validates_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let missing = EditTool
            .call(json!({ "path": "a", "old_string": "x" }), &context(&dir))
            .await;
        assert!(missing.is_error);
        assert!(missing.content.contains("`new_string`"));

        let wrong = EditTool
            .call(
                json!({ "path": "a", "old_string": "x", "new_string": "y", "replace_all": "yes" }),
                &context(&dir),
            )
            .await;
        assert!(wrong.is_error);
        assert!(wrong.content.contains("`replace_all`"));
    }

    #[test]
    fn summarize_never_panics() {
        assert_eq!(
            EditTool.summarize(&json!({ "path": "src/main.rs" })),
            "edit src/main.rs"
        );
        assert_eq!(EditTool.summarize(&json!("garbage")), "edit ?");
    }

    #[tokio::test]
    async fn does_nothing_once_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old\n").unwrap();
        let ctx = context(&dir);
        ctx.cancel.cancel();
        let output = EditTool
            .call(
                json!({ "path": "a.txt", "old_string": "old", "new_string": "new" }),
                &ctx,
            )
            .await;
        assert_eq!(output, ToolOutput::cancelled());
        assert_eq!(std::fs::read(&file).unwrap(), b"old\n");
    }

    #[test]
    fn access_is_a_write_of_the_normalized_path() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        assert_eq!(
            EditTool.access(&json!({ "path": "a/b/../../c.txt" }), &ctx),
            Access::Write {
                path: dir.path().join("c.txt")
            }
        );
        for malformed in [json!({}), json!({ "path": false }), json!(7)] {
            assert_eq!(
                EditTool.access(&malformed, &ctx),
                Access::Unknown,
                "{malformed}"
            );
        }
    }
}

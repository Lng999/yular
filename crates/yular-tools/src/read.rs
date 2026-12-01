//! The `read` tool: shows a text file's lines with line numbers.

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use yular_protocol::ToolSpec;

use crate::args::{
    as_object, optional_positive_integer, path_argument, required_non_empty_string, resolve_path,
    summary_field,
};
use crate::{Access, Tool, ToolContext, ToolOutput};

/// How many lines are returned when the model does not ask for fewer. It is
/// also the most a single call returns, so one call can never flood the
/// model's context with an enormous file.
const MAX_LINES: u64 = 2000;

/// Lines longer than this many characters are cut. Minified files and data
/// dumps can have a single line of megabytes.
const MAX_LINE_CHARS: usize = 2000;

/// Reads a text file and returns its lines prefixed with line numbers.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".to_string(),
            description: format!(
                "Read a text file. Returns its lines, each prefixed with its line number and a \
                 tab (the prefix is not part of the file). Use this to look at a file before \
                 editing it; `edit` needs the exact text, so copy from this output without the \
                 line-number prefix. Returns at most {MAX_LINES} lines per call; when a file is \
                 longer, a note at the end tells you the total and the `offset` to continue \
                 from. Lines longer than {MAX_LINE_CHARS} characters are cut. Binary files \
                 cannot be read. To list a directory, use the shell tool."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The file to read. Relative paths are resolved against the working directory."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The line number to start from (1 is the first line). Defaults to 1."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LINES,
                        "description": format!("The maximum number of lines to return. Defaults to {MAX_LINES}, which is also the maximum.")
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        format!("read {}", summary_field(input, "path"))
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        match path_argument(input, ctx) {
            Some(path) => Access::Read { path },
            None => Access::Unknown,
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        // Reading is quick and changes nothing, so checking once before
        // starting is enough.
        if ctx.cancel.is_cancelled() {
            return ToolOutput::cancelled();
        }
        read_file(&input, ctx).await.unwrap_or_else(|error| error)
    }
}

async fn read_file(input: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let args = as_object(input)?;
    let path_arg = required_non_empty_string(args, "path")?;
    let offset = optional_positive_integer(args, "offset")?.unwrap_or(1);
    // A larger limit is quietly capped; the note at the end of the output
    // tells the model which lines it actually got.
    let limit = optional_positive_integer(args, "limit")?
        .unwrap_or(MAX_LINES)
        .min(MAX_LINES);
    let path = resolve_path(ctx, path_arg);

    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|error| io_error(path_arg, &error))?;
    if metadata.is_dir() {
        return Err(ToolOutput::error(format!(
            "{path_arg} is a directory, not a file. Use the shell tool to list its contents."
        )));
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| io_error(path_arg, &error))?;

    // Read line by line instead of loading the whole file: only the requested
    // lines are kept, but every line is still checked so that a binary file is
    // rejected and the total line count is known.
    let mut reader = BufReader::new(file);
    let mut raw_line = Vec::new();
    let mut total_lines: u64 = 0;
    let mut shown_lines: u64 = 0;
    let mut output = String::new();
    loop {
        raw_line.clear();
        let bytes_read = reader
            .read_until(b'\n', &mut raw_line)
            .await
            .map_err(|error| io_error(path_arg, &error))?;
        if bytes_read == 0 {
            break;
        }
        total_lines += 1;

        // A NUL byte is valid UTF-8 but practically never appears in text, so
        // it is the usual sign of a binary file.
        let line = match std::str::from_utf8(&raw_line) {
            Ok(text) if !text.contains('\0') => text,
            _ => return Err(binary_error(path_arg)),
        };

        if total_lines >= offset && shown_lines < limit {
            let line = line.strip_suffix('\n').unwrap_or(line);
            let line = line.strip_suffix('\r').unwrap_or(line);
            output.push_str(&format!("{total_lines}\t{}\n", cut_long_line(line)));
            shown_lines += 1;
        }
    }

    if total_lines == 0 {
        return Ok(ToolOutput::ok(format!("{path_arg} is empty.")));
    }
    if offset > total_lines {
        return Err(ToolOutput::error(format!(
            "offset {offset} is past the end of {path_arg}, which has {total_lines} lines."
        )));
    }

    if shown_lines < total_lines {
        let last_shown = offset + shown_lines - 1;
        output.push_str(&format!(
            "\n[Showing lines {offset}-{last_shown} of {total_lines}."
        ));
        if last_shown < total_lines {
            output.push_str(&format!(
                " To read more, call read again with offset={}.",
                last_shown + 1
            ));
        }
        output.push_str("]\n");
    }
    Ok(ToolOutput::ok(output))
}

/// Cuts a line to [`MAX_LINE_CHARS`] characters, marking the cut.
fn cut_long_line(line: &str) -> String {
    let total_chars = line.chars().count();
    if total_chars <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let kept: String = line.chars().take(MAX_LINE_CHARS).collect();
    format!("{kept} [... line cut: {total_chars} characters in total]")
}

fn binary_error(path_arg: &str) -> ToolOutput {
    ToolOutput::error(format!(
        "{path_arg} is not a UTF-8 text file (it looks binary), so it cannot be read with this \
         tool. Use the shell tool if you need to inspect it."
    ))
}

/// Turns a file-system error into a message the model can act on.
pub(crate) fn io_error(path_arg: &str, error: &std::io::Error) -> ToolOutput {
    match error.kind() {
        std::io::ErrorKind::NotFound => ToolOutput::error(format!(
            "File not found: {path_arg}. Check the path; relative paths are resolved against \
             the working directory."
        )),
        std::io::ErrorKind::PermissionDenied => {
            ToolOutput::error(format!("Permission denied: {path_arg}."))
        }
        _ => ToolOutput::error(format!("Could not access {path_arg}: {error}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(dir: &tempfile::TempDir) -> ToolContext {
        ToolContext::new(dir.path())
    }

    async fn read(dir: &tempfile::TempDir, input: Value) -> ToolOutput {
        ReadTool.call(input, &context(dir)).await
    }

    #[tokio::test]
    async fn reads_a_whole_file_with_line_numbers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "first\nsecond\n").unwrap();
        let output = read(&dir, json!({ "path": "a.txt" })).await;
        assert!(!output.is_error);
        assert_eq!(output.content, "1\tfirst\n2\tsecond\n");
    }

    #[tokio::test]
    async fn strips_crlf_and_handles_a_missing_final_newline() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\r\ntwo").unwrap();
        let output = read(&dir, json!({ "path": "a.txt" })).await;
        assert_eq!(output.content, "1\tone\n2\ttwo\n");
    }

    #[tokio::test]
    async fn accepts_an_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("abs.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let output = read(&elsewhere, json!({ "path": file.to_str().unwrap() })).await;
        assert_eq!(output.content, "1\thello\n");
    }

    #[tokio::test]
    async fn offset_and_limit_select_lines_and_add_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=10).map(|n| format!("line {n}\n")).collect();
        std::fs::write(dir.path().join("a.txt"), text).unwrap();

        let output = read(&dir, json!({ "path": "a.txt", "offset": 3, "limit": 2 })).await;
        assert!(!output.is_error);
        assert!(output.content.starts_with("3\tline 3\n4\tline 4\n"));
        assert!(output.content.contains("Showing lines 3-4 of 10"));
        assert!(output.content.contains("offset=5"));

        // Reading up to the end: the note gives the range but no "read more".
        let output = read(&dir, json!({ "path": "a.txt", "offset": 9 })).await;
        assert!(output.content.starts_with("9\tline 9\n10\tline 10\n"));
        assert!(output.content.contains("Showing lines 9-10 of 10"));
        assert!(!output.content.contains("offset="));
    }

    #[tokio::test]
    async fn caps_the_number_of_lines() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=2500).map(|n| format!("{n}\n")).collect();
        std::fs::write(dir.path().join("big.txt"), text).unwrap();
        let output = read(&dir, json!({ "path": "big.txt", "limit": 100000 })).await;
        assert!(output.content.contains("2000\t2000\n"));
        assert!(!output.content.contains("2001\t2001"));
        assert!(output.content.contains("Showing lines 1-2000 of 2500"));
        assert!(output.content.contains("offset=2001"));
    }

    #[tokio::test]
    async fn cuts_long_lines() {
        let dir = tempfile::tempdir().unwrap();
        let long = "é".repeat(MAX_LINE_CHARS + 500);
        std::fs::write(dir.path().join("long.txt"), format!("{long}\nshort\n")).unwrap();
        let output = read(&dir, json!({ "path": "long.txt" })).await;
        assert!(
            output
                .content
                .contains("line cut: 2500 characters in total")
        );
        assert!(output.content.contains("2\tshort"));
        let first_line = output.content.lines().next().unwrap();
        assert!(first_line.chars().count() < MAX_LINE_CHARS + 100);
    }

    #[tokio::test]
    async fn empty_file_gets_a_note() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.txt"), "").unwrap();
        let output = read(&dir, json!({ "path": "empty.txt" })).await;
        assert!(!output.is_error);
        assert!(output.content.contains("is empty"));
    }

    #[tokio::test]
    async fn reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join("bin"), [0x89, b'P', b'N', b'G', 0xFF, 0x00]).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();

        let missing = read(&dir, json!({ "path": "nope.txt" })).await;
        assert!(missing.is_error);
        assert!(missing.content.contains("not found"));

        let directory = read(&dir, json!({ "path": "sub" })).await;
        assert!(directory.is_error);
        assert!(directory.content.contains("is a directory"));

        let binary = read(&dir, json!({ "path": "bin" })).await;
        assert!(binary.is_error);
        assert!(binary.content.contains("binary"));

        let past_end = read(&dir, json!({ "path": "a.txt", "offset": 3 })).await;
        assert!(past_end.is_error);
        assert!(past_end.content.contains("past the end"));
        assert!(past_end.content.contains("2 lines"));
    }

    #[tokio::test]
    async fn validates_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let missing = read(&dir, json!({})).await;
        assert!(missing.is_error);
        assert!(missing.content.contains("`path`"));

        let wrong = read(&dir, json!({ "path": "a.txt", "offset": "two" })).await;
        assert!(wrong.is_error);
        assert!(wrong.content.contains("`offset`"));

        let zero = read(&dir, json!({ "path": "a.txt", "limit": 0 })).await;
        assert!(zero.is_error);
        assert!(zero.content.contains("`limit`"));
    }

    #[test]
    fn summarize_never_panics() {
        assert_eq!(
            ReadTool.summarize(&json!({ "path": "src/main.rs" })),
            "read src/main.rs"
        );
        assert_eq!(ReadTool.summarize(&json!(null)), "read ?");
        assert_eq!(ReadTool.summarize(&json!({ "path": 7 })), "read ?");
        assert_eq!(ReadTool.summarize(&json!([1, 2])), "read ?");
    }

    #[tokio::test]
    async fn does_nothing_once_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "secret\n").unwrap();
        let ctx = context(&dir);
        ctx.cancel.cancel();
        let output = ReadTool.call(json!({ "path": "a.txt" }), &ctx).await;
        assert_eq!(output, ToolOutput::cancelled());
    }

    #[test]
    fn access_is_a_read_of_the_normalized_path() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir);
        assert_eq!(
            ReadTool.access(&json!({ "path": "src/../a.txt", "offset": 2 }), &ctx),
            Access::Read {
                path: dir.path().join("a.txt")
            }
        );
        for malformed in [
            json!({}),
            json!({ "path": "" }),
            json!({ "path": 1 }),
            json!("a.txt"),
        ] {
            assert_eq!(
                ReadTool.access(&malformed, &ctx),
                Access::Unknown,
                "{malformed}"
            );
        }
    }
}

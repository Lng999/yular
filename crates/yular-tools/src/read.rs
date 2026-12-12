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

/// The most bytes one call returns. Without it, [`MAX_LINES`] lines of up to
/// [`MAX_LINE_CHARS`] characters could put megabytes into the conversation,
/// which is resent with every later model call. 256 KiB still fits
/// [`MAX_LINES`] lines averaging over 120 bytes, so ordinary source files are
/// limited only by the line count; files of many long lines stop earlier.
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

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
                 line-number prefix. Returns at most {MAX_LINES} lines and about {} KB per \
                 call; when a file is longer, a note at the end tells you the total and the \
                 `offset` to continue from. Lines longer than {MAX_LINE_CHARS} characters are cut. Binary files \
                 cannot be read. To list a directory, use the shell tool.",
                MAX_OUTPUT_BYTES / 1024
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
    // rejected and the total line count is known. A line arrives in pieces of
    // the reader's buffer, so even a single line of megabytes is never held
    // in memory as a whole.
    let mut reader = BufReader::new(file);
    let mut total_lines: u64 = 0;
    let mut shown_lines: u64 = 0;
    let mut output_full = false;
    let mut output = String::new();
    loop {
        let mut line = LineBuffer::default();
        let mut read_any = false;
        loop {
            let buffer = reader
                .fill_buf()
                .await
                .map_err(|error| io_error(path_arg, &error))?;
            if buffer.is_empty() {
                break;
            }
            read_any = true;
            let newline = buffer.iter().position(|&byte| byte == b'\n');
            let piece = &buffer[..newline.unwrap_or(buffer.len())];
            line.push(piece).map_err(|NotText| binary_error(path_arg))?;
            let used = newline.map_or(buffer.len(), |index| index + 1);
            reader.consume(used);
            if newline.is_some() {
                break;
            }
        }
        if !read_any {
            break;
        }
        total_lines += 1;
        let (kept, total_chars) = line.finish().map_err(|NotText| binary_error(path_arg))?;

        if total_lines >= offset && shown_lines < limit && !output_full {
            let entry = format!("{total_lines}\t{}\n", cut_long_line(kept, total_chars));
            // The first line always fits: a cut line is far below the limit.
            if shown_lines > 0 && output.len() + entry.len() > MAX_OUTPUT_BYTES {
                output_full = true;
            } else {
                output.push_str(&entry);
                shown_lines += 1;
            }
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
        if output_full {
            output.push_str(&format!(
                " The output stopped early because one call returns at most {} KB.",
                MAX_OUTPUT_BYTES / 1024
            ));
        }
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

/// Marks a line whose text was cut to [`MAX_LINE_CHARS`] characters.
fn cut_long_line(kept: String, total_chars: usize) -> String {
    if total_chars <= MAX_LINE_CHARS {
        return kept;
    }
    format!("{kept} [... line cut: {total_chars} characters in total]")
}

/// The line's bytes are not UTF-8 text without NUL bytes.
struct NotText;

/// One line, fed in pieces as the reader's buffer fills. It keeps only the
/// first [`MAX_LINE_CHARS`] characters; the rest is checked and counted, then
/// dropped, so memory stays bounded however long the line is.
#[derive(Default)]
struct LineBuffer {
    kept: String,
    /// Characters seen so far, including any not kept.
    chars: usize,
    /// The start of a multi-byte character split between two pieces (at most
    /// three bytes once a piece has been processed).
    pending: Vec<u8>,
    ends_with_cr: bool,
}

impl LineBuffer {
    fn push(&mut self, piece: &[u8]) -> Result<(), NotText> {
        if piece.is_empty() {
            return Ok(());
        }
        self.pending.extend_from_slice(piece);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(text) => text.len(),
            // Only an unfinished character at the very end may wait for the
            // next piece; anything else is not UTF-8.
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err(NotText),
        };
        let text = std::str::from_utf8(&self.pending[..valid]).map_err(|_| NotText)?;
        // A NUL byte is valid UTF-8 but practically never appears in text, so
        // it is the usual sign of a binary file.
        if text.contains('\0') {
            return Err(NotText);
        }
        if !text.is_empty() {
            let room = MAX_LINE_CHARS.saturating_sub(self.chars);
            if room > 0 {
                let end = text.char_indices().nth(room).map_or(text.len(), |(i, _)| i);
                self.kept.push_str(&text[..end]);
            }
            self.chars += text.chars().count();
            self.ends_with_cr = text.ends_with('\r');
        }
        self.pending.drain(..valid);
        Ok(())
    }

    /// The kept text and the line's full length in characters, both without
    /// the line ending.
    fn finish(mut self) -> Result<(String, usize), NotText> {
        if !self.pending.is_empty() {
            return Err(NotText);
        }
        if self.ends_with_cr {
            // A short line kept its `\r`; a cut one only counted it.
            if self.chars <= MAX_LINE_CHARS {
                self.kept.pop();
            }
            self.chars -= 1;
        }
        Ok((self.kept, self.chars))
    }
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
    async fn output_over_the_size_limit_stops_at_a_whole_line_and_says_where_to_continue() {
        let dir = tempfile::tempdir().unwrap();
        // Multi-byte lines: a cut inside a character would show as a broken
        // line or a wrong count.
        let text: String = (1..=600)
            .map(|n| format!("{n} {}\n", "€".repeat(500)))
            .collect();
        std::fs::write(dir.path().join("wide.txt"), &text).unwrap();
        let first = read(&dir, json!({ "path": "wide.txt" })).await;
        assert!(!first.is_error);
        assert!(first.content.contains("at most 256 KB"));
        let (body, note) = first.content.split_once("\n\n[").unwrap();
        assert!(body.len() <= MAX_OUTPUT_BYTES);
        let shown = body.lines().count();
        assert!(shown > 1 && shown < 600);
        for (index, line) in body.lines().enumerate() {
            let n = index + 1;
            assert_eq!(line, format!("{n}\t{n} {}", "€".repeat(500)));
        }
        assert!(note.contains(&format!("Showing lines 1-{shown} of 600")));
        let next = shown + 1;
        assert!(note.contains(&format!("offset={next}.")));

        let second = read(&dir, json!({ "path": "wide.txt", "offset": next })).await;
        assert!(
            second
                .content
                .starts_with(&format!("{next}\t{next} {}\n", "€".repeat(500)))
        );
    }

    #[tokio::test]
    async fn a_huge_single_line_gives_bounded_output() {
        let dir = tempfile::tempdir().unwrap();
        // A three-byte character never lines up with the reader's buffer, so
        // characters are split between pieces throughout the line.
        let chars = 3 * 1024 * 1024;
        let mut text = "€".repeat(chars);
        text.push_str("\r\nafter\n");
        std::fs::write(dir.path().join("huge.txt"), text).unwrap();
        let output = read(&dir, json!({ "path": "huge.txt" })).await;
        assert!(!output.is_error, "{}", output.content);
        let first = output.content.lines().next().unwrap();
        assert_eq!(
            first,
            format!(
                "1\t{} [... line cut: {chars} characters in total]",
                "€".repeat(MAX_LINE_CHARS)
            )
        );
        assert!(output.content.ends_with("\n2\tafter\n"));
        assert!(output.content.len() < 10_000);
    }

    #[tokio::test]
    async fn a_line_of_exactly_the_limit_before_crlf_is_not_cut() {
        let dir = tempfile::tempdir().unwrap();
        let line = "é".repeat(MAX_LINE_CHARS);
        std::fs::write(dir.path().join("a.txt"), format!("{line}\r\n{line}\r")).unwrap();
        let output = read(&dir, json!({ "path": "a.txt" })).await;
        assert_eq!(output.content, format!("1\t{line}\n2\t{line}\n"));
    }

    #[tokio::test]
    async fn non_text_far_into_a_long_line_is_still_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut invalid = "a".repeat(100_000).into_bytes();
        invalid.push(0xFF);
        invalid.extend_from_slice(b"tail\n");
        std::fs::write(dir.path().join("invalid.txt"), invalid).unwrap();
        let mut nul = "a".repeat(100_000).into_bytes();
        nul.push(0);
        std::fs::write(dir.path().join("zero-byte.txt"), nul).unwrap();
        // The file ends in the middle of a three-byte character.
        let mut unfinished = "€".repeat(10_000).into_bytes();
        unfinished.extend_from_slice(&"€".as_bytes()[..2]);
        std::fs::write(dir.path().join("unfinished.txt"), unfinished).unwrap();
        for name in ["invalid.txt", "zero-byte.txt", "unfinished.txt"] {
            let output = read(&dir, json!({ "path": name })).await;
            assert!(output.is_error, "{name}");
            assert!(output.content.contains("binary"), "{name}");
        }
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

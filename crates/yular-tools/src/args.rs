//! Helpers shared by the built-in tools: reading arguments out of the JSON the
//! model sent, resolving paths, and building one-line summaries.
//!
//! Every validation helper returns `Result<_, ToolOutput>` so a tool can use
//! `?` and hand a ready-made error message straight back to the model.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::{ToolContext, ToolOutput};

/// The arguments of a tool call, which must be a JSON object.
pub(crate) type Arguments = Map<String, Value>;

/// Checks that the arguments are a JSON object (models occasionally send a
/// bare string or `null`).
pub(crate) fn as_object(input: &Value) -> Result<&Arguments, ToolOutput> {
    input.as_object().ok_or_else(|| {
        ToolOutput::error(format!(
            "The arguments must be a JSON object, but got {}.",
            describe_type(input)
        ))
    })
}

/// Reads a required string argument.
pub(crate) fn required_string<'a>(args: &'a Arguments, name: &str) -> Result<&'a str, ToolOutput> {
    match args.get(name) {
        None | Some(Value::Null) => Err(ToolOutput::error(format!(
            "Missing required argument `{name}`."
        ))),
        Some(Value::String(text)) => Ok(text),
        Some(other) => Err(wrong_type(name, "a string", other)),
    }
}

/// Reads a required string argument that must not be empty, such as a path.
pub(crate) fn required_non_empty_string<'a>(
    args: &'a Arguments,
    name: &str,
) -> Result<&'a str, ToolOutput> {
    let text = required_string(args, name)?;
    if text.is_empty() {
        return Err(ToolOutput::error(format!(
            "Argument `{name}` must not be empty."
        )));
    }
    Ok(text)
}

/// Reads an optional whole-number argument that must be 1 or more. `null` is
/// treated the same as leaving the argument out.
pub(crate) fn optional_positive_integer(
    args: &Arguments,
    name: &str,
) -> Result<Option<u64>, ToolOutput> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64() {
            Some(number) if number >= 1 => Ok(Some(number)),
            _ => Err(wrong_type(name, "a whole number of at least 1", value)),
        },
    }
}

/// Reads an optional boolean argument. `null` is treated the same as leaving
/// the argument out.
pub(crate) fn optional_bool(args: &Arguments, name: &str) -> Result<Option<bool>, ToolOutput> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(other) => Err(wrong_type(name, "true or false", other)),
    }
}

fn wrong_type(name: &str, expected: &str, got: &Value) -> ToolOutput {
    ToolOutput::error(format!(
        "Argument `{name}` must be {expected}, but got {}.",
        describe_type(got)
    ))
}

/// Names a JSON value for error messages, showing small numbers as they are
/// so the model sees exactly what it sent (for example "the number -3").
fn describe_type(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => format!("the boolean {flag}"),
        Value::Number(number) => format!("the number {number}"),
        Value::String(_) => "a string".to_string(),
        Value::Array(_) => "an array".to_string(),
        Value::Object(_) => "an object".to_string(),
    }
}

/// Resolves a path argument: relative paths are taken relative to the
/// session's working directory, absolute paths are used as they are.
/// (`Path::join` already does exactly that: joining an absolute path replaces
/// the base.)
pub(crate) fn resolve_path(ctx: &ToolContext, path: &str) -> PathBuf {
    ctx.cwd.join(path)
}

/// Turns arbitrary text into something safe to show on one line: only the
/// first line is kept, and it is cut to `max_chars` characters. An ellipsis
/// marks that something was left out. Counting characters (not bytes) means
/// we never cut a multi-byte character in half, which would panic.
pub(crate) fn one_line(text: &str, max_chars: usize) -> String {
    let first_line = text.lines().next().unwrap_or("");
    let mut shortened: String = first_line.chars().take(max_chars).collect();
    let was_cut = shortened.len() < first_line.len() || first_line.len() < text.trim_end().len();
    if was_cut {
        shortened.push('…');
    }
    shortened
}

/// Reads a string field for a summary, falling back to `?` when it is missing
/// or not a string, because summaries must work even for malformed calls.
pub(crate) fn summary_field(input: &Value, name: &str) -> String {
    match input.get(name).and_then(Value::as_str) {
        Some(text) => one_line(text, 200),
        None => "?".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_non_object_arguments() {
        let error = as_object(&json!("just a string")).unwrap_err();
        assert!(error.is_error);
        assert!(error.content.contains("JSON object"));
    }

    #[test]
    fn required_string_names_the_argument() {
        let args = json!({ "path": 5 });
        let args = args.as_object().unwrap();
        let missing = required_string(args, "content").unwrap_err();
        assert!(missing.content.contains("`content`"));
        let wrong = required_string(args, "path").unwrap_err();
        assert!(wrong.content.contains("`path`"));
        assert!(wrong.content.contains("the number 5"));
    }

    #[test]
    fn optional_integer_rejects_zero_negative_and_fractions() {
        for bad in [json!(0), json!(-3), json!(1.5), json!("10")] {
            let args = json!({ "limit": bad });
            let error = optional_positive_integer(args.as_object().unwrap(), "limit").unwrap_err();
            assert!(error.content.contains("`limit`"), "{}", error.content);
        }
        let args = json!({ "limit": null });
        assert_eq!(
            optional_positive_integer(args.as_object().unwrap(), "limit").unwrap(),
            None
        );
    }

    #[test]
    fn one_line_keeps_the_first_line_and_never_splits_characters() {
        assert_eq!(one_line("cargo test", 100), "cargo test");
        assert_eq!(one_line("first\nsecond", 100), "first…");
        assert_eq!(one_line("ééééé", 3), "ééé…");
        assert_eq!(one_line("", 10), "");
        assert_eq!(one_line("trailing newline\n", 100), "trailing newline");
    }
}

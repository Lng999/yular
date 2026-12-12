//! An MCP tool as a yular [`Tool`].

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use yular_protocol::ToolSpec;
use yular_tools::{Access, Tool, ToolContext, ToolOutput};

use crate::client::RequestError;
use crate::server::{McpServer, RemoteTool};
use crate::text::{shorten_middle, single_line, truncate_chars};

/// Results longer than this many characters are shortened in the middle,
/// the same budget the `shell` tool uses.
pub(crate) const MAX_OUTPUT_CHARS: usize = 30_000;

/// How much of the beginning of a shortened result is kept. Unlike a build
/// log, a tool result usually matters most at its start (the first search
/// hits, the top of a document), so the beginning gets the larger share.
const KEPT_HEAD_CHARS: usize = 20_000;

/// The longest description passed on to the model, in characters.
const MAX_DESCRIPTION_CHARS: usize = 2_000;

/// How much of the arguments a summary shows, in characters.
const MAX_SUMMARY_ARGS_CHARS: usize = 120;

/// One tool of one MCP server.
///
/// The server's description of the tool, including its annotations, comes
/// from a program yular does not control, so it is treated as untrusted:
/// [`Tool::access`] is always [`Access::Unknown`], which makes the user
/// approve every call unless a permission rule names the tool, and
/// `readOnlyHint` only feeds [`Tool::is_read_only`], never a permission
/// decision.
pub(crate) struct McpTool {
    server: McpServer,
    remote: RemoteTool,
    spec: ToolSpec,
}

impl McpTool {
    pub(crate) fn new(server: McpServer, remote: RemoteTool, name: String) -> Self {
        let spec = ToolSpec {
            name,
            description: description(server.name(), &remote),
            input_schema: input_schema(&remote.input_schema),
        };
        Self {
            server,
            remote,
            spec,
        }
    }

    fn describe_failure(&self, error: RequestError) -> String {
        let server = self.server.name();
        let tool = single_line(&self.remote.name);
        match error {
            RequestError::Rpc(rpc) => {
                let mut text = format!(
                    "The MCP server `{server}` rejected the call to `{tool}`: {} (JSON-RPC error {}).",
                    rpc.message, rpc.code
                );
                if let Some(data) = rpc.data {
                    text.push_str(&format!(
                        "\nDetails: {}",
                        truncate_chars(&data.to_string(), 1_000)
                    ));
                }
                text
            }
            RequestError::TimedOut(timeout) => format!(
                "The MCP tool `{tool}` of the server `{server}` did not answer within {} s, so \
                 yular stopped waiting and asked the server to cancel the call. The server is \
                 still running; the call may be retried, perhaps with a smaller request.",
                timeout.as_secs_f64()
            ),
            RequestError::Cancelled => ToolOutput::cancelled().content,
            RequestError::Closed(reason) => {
                let mut text =
                    format!("The MCP server `{server}` is not running any more ({reason}");
                if let Some(exit) = self.server.exit_description() {
                    text.push_str(&format!("; {exit}"));
                }
                text.push_str(&format!("), so `{tool}` could not be called."));
                let diagnostics = self.server.diagnostics();
                if !diagnostics.is_empty() {
                    text.push_str("\nThe last lines it wrote to stderr:\n");
                    text.push_str(&diagnostics.join("\n"));
                }
                text
            }
            RequestError::TooLarge(bytes) => format!(
                "The MCP server `{server}` answered the call to `{tool}` with a message of \
                 {bytes} bytes, more than yular accepts, so the result was dropped."
            ),
            RequestError::Malformed(what) => {
                format!("The MCP server `{server}` answered the call to `{tool}` with {what}.")
            }
        }
    }
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    /// Whether the server says the tool only reads (`readOnlyHint`). The
    /// hint is not verified and may be wrong or malicious.
    fn is_read_only(&self) -> bool {
        self.remote.read_only_hint
    }

    fn summarize(&self, input: &Value) -> String {
        let mut summary = format!(
            "{}: {}",
            self.server.name(),
            truncate_chars(&single_line(&self.remote.name), 80)
        );
        let arguments = match input {
            Value::Object(map) if map.is_empty() => None,
            Value::Null => None,
            other => Some(other.to_string()),
        };
        if let Some(arguments) = arguments {
            summary.push(' ');
            summary.push_str(&truncate_chars(
                &single_line(&arguments),
                MAX_SUMMARY_ARGS_CHARS,
            ));
        }
        summary
    }

    /// Always [`Access::Unknown`]: what an MCP tool touches cannot be known
    /// from its arguments.
    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Unknown
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> ToolOutput {
        if ctx.cancel.is_cancelled() {
            return ToolOutput::cancelled();
        }
        let arguments = match input {
            Value::Object(_) => input,
            Value::Null => Value::Object(Map::new()),
            _ => {
                return ToolOutput::error("The arguments of an MCP tool must be a JSON object.");
            }
        };
        match self
            .server
            .call_tool(&self.remote.name, arguments, &ctx.cancel)
            .await
        {
            Ok(result) => format_result(&result),
            Err(RequestError::Cancelled) => ToolOutput::cancelled(),
            Err(error) => ToolOutput::error(self.describe_failure(error)),
        }
    }
}

/// The description shown to the model: which server the tool comes from,
/// then the server's own description, cut to a reasonable length.
fn description(server: &str, remote: &RemoteTool) -> String {
    let own = remote
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or(remote.title.as_deref())
        .unwrap_or("(The server gave no description.)");
    format!(
        "[MCP server `{server}`, tool `{}`] {}",
        truncate_chars(&single_line(&remote.name), 100),
        truncate_chars(own, MAX_DESCRIPTION_CHARS)
    )
}

/// The server's input schema if it is an object schema; an object without a
/// `type` is taken to be one. Anything else is replaced by a schema for an
/// empty object, because providers reject tools without an object schema.
fn input_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => match map.get("type") {
            Some(kind) if kind == "object" => schema.clone(),
            None => {
                let mut map = map.clone();
                map.insert("type".to_string(), json!("object"));
                Value::Object(map)
            }
            Some(_) => empty_schema(),
        },
        _ => empty_schema(),
    }
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// Turns a `tools/call` result into the text the model sees.
///
/// Text blocks are passed on as they are, joined by newlines. Other blocks
/// are named in a short placeholder, because a tool result reaches the model
/// as text only. `structuredContent` is shown as JSON when the result has no
/// text of its own; servers are asked to repeat it as text, and then the text
/// is enough.
pub(crate) fn format_result(result: &Value) -> ToolOutput {
    let Some(object) = result.as_object() else {
        return ToolOutput::error("The MCP server's result is malformed (not a JSON object).");
    };
    let is_error = object.get("isError") == Some(&Value::Bool(true));
    let mut parts: Vec<String> = Vec::new();
    let mut has_text = false;
    for block in object
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (part, is_text) = describe_block(block);
        has_text |= is_text;
        parts.push(part);
    }
    if !has_text {
        if let Some(structured) = object.get("structuredContent") {
            parts.push(serde_json::to_string_pretty(structured).unwrap_or_default());
        }
    }
    let mut text = parts.join("\n");
    if text.trim().is_empty() {
        text = "(no output)".to_string();
    }
    let text = shorten_middle(&text, MAX_OUTPUT_CHARS, KEPT_HEAD_CHARS);
    if is_error {
        ToolOutput::error(text)
    } else {
        ToolOutput::ok(text)
    }
}

/// One content block as text, and whether it carried text of its own.
fn describe_block(block: &Value) -> (String, bool) {
    let field = |name: &str| block.get(name).and_then(Value::as_str);
    let mime = |value: Option<&str>| {
        value
            .map(|m| format!(" ({})", single_line(m)))
            .unwrap_or_default()
    };
    match field("type") {
        Some("text") => (field("text").unwrap_or_default().to_string(), true),
        Some(kind @ ("image" | "audio")) => (
            format!(
                "[{kind}{} omitted: only text is passed on to the model]",
                mime(field("mimeType"))
            ),
            false,
        ),
        Some("resource_link") => {
            let mut text = format!(
                "[resource link: {} <{}>",
                single_line(field("name").unwrap_or("unnamed")),
                single_line(field("uri").unwrap_or("?"))
            );
            if let Some(description) = field("description") {
                text.push_str(&format!(" - {}", single_line(description)));
            }
            text.push(']');
            (text, false)
        }
        Some("resource") => {
            let resource = block.get("resource");
            let uri = resource
                .and_then(|r| r.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            match resource.and_then(|r| r.get("text")).and_then(Value::as_str) {
                Some(text) => (format!("[resource <{}>]\n{text}", single_line(uri)), true),
                None => (
                    format!(
                        "[binary resource <{}>{} omitted: only text is passed on to the model]",
                        single_line(uri),
                        mime(
                            resource
                                .and_then(|r| r.get("mimeType"))
                                .and_then(Value::as_str)
                        )
                    ),
                    false,
                ),
            }
        }
        Some(other) => (
            format!(
                "[{} content omitted]",
                truncate_chars(&single_line(other), 40)
            ),
            false,
        ),
        None => ("[unrecognized content omitted]".to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_blocks_are_joined_and_is_error_is_kept() {
        let output = format_result(&json!({
            "content": [{ "type": "text", "text": "one" }, { "type": "text", "text": "two" }],
            "isError": true
        }));
        assert_eq!(output, ToolOutput::error("one\ntwo"));
    }

    #[test]
    fn other_blocks_become_short_placeholders() {
        let output = format_result(&json!({ "content": [
            { "type": "image", "data": "AAAA", "mimeType": "image/png" },
            { "type": "audio", "data": "AAAA", "mimeType": "audio/wav" },
            { "type": "resource_link", "uri": "file:///a.rs", "name": "a.rs", "description": "main" },
            { "type": "resource", "resource": { "uri": "file:///b.txt", "text": "inside" } },
            { "type": "resource", "resource": { "uri": "file:///c.bin", "blob": "AAAA", "mimeType": "application/zip" } },
            { "type": "hologram" },
            42
        ]}));
        assert!(!output.is_error);
        let lines: Vec<&str> = output.content.lines().collect();
        assert_eq!(
            lines,
            [
                "[image (image/png) omitted: only text is passed on to the model]",
                "[audio (audio/wav) omitted: only text is passed on to the model]",
                "[resource link: a.rs <file:///a.rs> - main]",
                "[resource <file:///b.txt>]",
                "inside",
                "[binary resource <file:///c.bin> (application/zip) omitted: only text is passed on to the model]",
                "[hologram content omitted]",
                "[unrecognized content omitted]",
            ]
        );
        assert!(!output.content.contains("AAAA"));
    }

    #[test]
    fn structured_content_is_shown_only_without_text() {
        let structured = json!({ "temperature": 22.5 });
        let alone = format_result(&json!({ "content": [], "structuredContent": structured }));
        assert!(
            alone.content.contains("\"temperature\": 22.5"),
            "{}",
            alone.content
        );
        let with_text = format_result(&json!({
            "content": [{ "type": "text", "text": "22.5 degrees" }],
            "structuredContent": structured
        }));
        assert_eq!(with_text.content, "22.5 degrees");
    }

    #[test]
    fn empty_and_malformed_results_are_explained() {
        assert_eq!(
            format_result(&json!({ "content": [] })),
            ToolOutput::ok("(no output)")
        );
        assert_eq!(format_result(&json!({})), ToolOutput::ok("(no output)"));
        assert!(format_result(&json!([1])).is_error);
    }

    #[test]
    fn long_results_are_shortened_and_say_so() {
        let text = format!("{}{}", "a".repeat(40_000), "z".repeat(10));
        let output = format_result(&json!({ "content": [{ "type": "text", "text": text }] }));
        assert!(output.content.starts_with(&"a".repeat(KEPT_HEAD_CHARS)));
        assert!(output.content.ends_with("zzzzzzzzzz"));
        assert!(output.content.contains("characters omitted"));
        assert!(output.content.chars().count() < MAX_OUTPUT_CHARS + 200);
    }

    #[test]
    fn unusable_schemas_are_replaced_by_an_empty_object_schema() {
        let good = json!({ "type": "object", "properties": { "q": { "type": "string" } } });
        assert_eq!(input_schema(&good), good);
        assert_eq!(
            input_schema(&json!({ "properties": {} })),
            json!({ "type": "object", "properties": {} })
        );
        for bad in [
            Value::Null,
            json!("x"),
            json!([]),
            json!({ "type": "string" }),
        ] {
            assert_eq!(input_schema(&bad), empty_schema(), "{bad}");
        }
    }

    #[test]
    fn descriptions_name_the_server_and_are_cut_to_length() {
        let mut remote = RemoteTool {
            name: "search".to_string(),
            title: None,
            description: Some("x".repeat(5_000)),
            input_schema: Value::Null,
            read_only_hint: false,
        };
        let text = description("docs", &remote);
        assert!(text.starts_with("[MCP server `docs`, tool `search`] xxx"));
        assert!(text.chars().count() < MAX_DESCRIPTION_CHARS + 100);
        assert!(text.ends_with('…'));
        remote.description = None;
        assert!(description("docs", &remote).ends_with("(The server gave no description.)"));
        remote.title = Some("Search docs".to_string());
        assert!(description("docs", &remote).ends_with("Search docs"));
    }
}

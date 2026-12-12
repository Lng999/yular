//! The transcript: what is printed into the scrollback, once.
//!
//! The state machine records what happened as [`Entry`] values, which know
//! nothing about the width. They are turned into lines only when a frame is
//! rendered, at that frame's width and in the language of that moment.

use serde_json::Value;
use yular_protocol::{ContentBlock, Message, Role, ToolStatus};

use super::diff;
use super::{ACCENT, BOLD, DANGER, MUTED, SUCCESS, WARNING, para, prefixed};
use crate::i18n::{Language, Text};
use crate::markdown;
use crate::slash::COMMANDS;
use crate::style::{Color, Line, Span, Style, display_width, truncate};

/// The marker in front of a reply and of a tool call.
pub(crate) const BULLET: &str = "● ";
/// The marker in front of a tool's result.
const RESULT: &str = "  ⎿ ";
/// The indent under a result marker.
const UNDER_RESULT: &str = "    ";
/// Output lines shown for a successful tool call.
const OUTPUT_LINES: usize = 4;
/// Output lines shown for a shell command: its last ones.
const SHELL_TAIL: usize = 6;
/// Lines of a written file previewed.
const WRITE_PREVIEW: usize = 8;
/// Rows of a diff shown in the transcript.
const DIFF_ROWS: usize = 24;

/// How a note looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    /// Secondary information.
    Muted,
    /// Something went well.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Danger,
}

impl Tone {
    fn style(self) -> Style {
        match self {
            Tone::Muted => MUTED,
            Tone::Success => SUCCESS,
            Tone::Warning => WARNING,
            Tone::Danger => DANGER,
        }
    }
}

/// The opening banner's data, captured when it was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Banner {
    pub version: String,
    /// `model · credential`, or `None` without a session.
    pub session: Option<String>,
    pub cwd: String,
    /// Without a session: whether signing in is the way to get one. When it
    /// is not (no session matched, say), the banner does not send the user
    /// to `/login` alone.
    pub sign_in_needed: bool,
}

/// A finished tool call.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolEntry {
    /// The tool's name, if the call was announced.
    pub name: Option<String>,
    /// The one-line summary, or the id for an unknown call.
    pub summary: String,
    pub input: Value,
    pub status: ToolStatus,
    pub content: String,
}

/// One thing printed into the scrollback.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Entry {
    /// The opening banner.
    Banner(Banner),
    /// What the user sent.
    User(String),
    /// A finished piece of a reply: complete Markdown blocks. `first` marks
    /// the reply's first piece, which carries the bullet; later pieces are
    /// separated from the one before by a blank line.
    Reply { text: String, first: bool },
    /// A finished tool call.
    Tool(ToolEntry),
    /// A line of information under whatever came before.
    Note { text: String, tone: Tone },
    /// The list of commands and keys.
    Help,
    /// A rule across the width, between sessions.
    Divider,
    /// The tail of a resumed session's history; `earlier` messages before it
    /// are not shown.
    History {
        messages: Vec<Message>,
        earlier: usize,
    },
}

impl Entry {
    /// Whether a blank line separates this entry from what came before.
    pub(crate) fn gap_before(&self) -> bool {
        match self {
            Entry::Note { .. } => false,
            Entry::Reply { first, .. } => *first,
            _ => true,
        }
    }

    /// The entry's lines at `width`, each at most `width` wide.
    pub(crate) fn lines(&self, language: Language, width: usize) -> Vec<Line> {
        let lines = match self {
            Entry::Banner(banner) => super::banner(banner, language, width),
            Entry::User(text) => user(text, width),
            Entry::Reply { text, first } => reply(text, *first, width),
            Entry::Tool(tool) => tool_lines(tool, language, width),
            Entry::Note { text, tone } => para(text, tone.style(), width, "  ", "  "),
            Entry::Help => help(language, width),
            Entry::Divider => vec![Line::styled("─".repeat(width), MUTED)],
            Entry::History { messages, earlier } => history(messages, *earlier, language, width),
        };
        lines
            .into_iter()
            .map(|line| {
                if line.width() > width {
                    truncate(&line, width)
                } else {
                    line
                }
            })
            .collect()
    }
}

/// A user message: `> ` in front of the first line.
pub(crate) fn user(text: &str, width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let first = if index == 0 { "> " } else { "  " };
        let row = Line::plain(line);
        out.extend(prefixed(
            &row,
            width,
            Line::styled(first, ACCENT.bold()),
            Line::plain("  "),
        ));
    }
    if out.is_empty() {
        out.push(Line::styled(">", ACCENT.bold()));
    }
    out
}

/// A piece of a reply: Markdown, indented under the bullet.
pub(crate) fn reply(text: &str, first: bool, width: usize) -> Vec<Line> {
    if width < 4 {
        return markdown::render(text, width);
    }
    let lines = markdown::render(text, width - 2);
    let mut out = Vec::with_capacity(lines.len() + 1);
    if !first {
        out.push(Line::new());
    }
    for (index, line) in lines.into_iter().enumerate() {
        let mut row = if index == 0 && first {
            Line::styled(BULLET, ACCENT)
        } else {
            Line::plain("  ")
        };
        row.append(line);
        out.push(row);
    }
    out
}

/// The name, path or command that best identifies a call, for when no
/// summary was given (saved history).
fn label(name: &str, input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    match (name, field("path"), field("command")) {
        ("shell", _, Some(command)) => {
            format!("shell: {}", command.lines().next().unwrap_or_default())
        }
        (_, Some(path), _) => format!("{name} {path}"),
        _ => name.to_owned(),
    }
}

/// A finished tool call: its summary, then what it did.
pub(crate) fn tool_lines(tool: &ToolEntry, language: Language, width: usize) -> Vec<Line> {
    let dot = match tool.status {
        ToolStatus::Ok => SUCCESS,
        ToolStatus::Error => DANGER,
        _ => MUTED,
    };
    let summary = if tool.summary.is_empty() {
        tool.name.clone().unwrap_or_default()
    } else {
        tool.summary.clone()
    };
    let mut out = prefixed(
        &Line::styled(summary, BOLD),
        width,
        Line::styled(BULLET, dot),
        Line::plain("  "),
    );
    out.extend(tool_body(tool, language, width));
    out
}

/// What a tool call did, under its summary.
fn tool_body(tool: &ToolEntry, language: Language, width: usize) -> Vec<Line> {
    let note = |text: Text, style: Style| vec![result_line(language.text(text), style, width)];
    match tool.status {
        ToolStatus::Denied => return note(Text::ToolDenied, MUTED),
        ToolStatus::NotRun => return note(Text::ToolNotRun, MUTED),
        ToolStatus::Cancelled => return note(Text::ToolCancelled, MUTED),
        ToolStatus::Error => {
            let first = tool
                .content
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            return vec![result_line(first, DANGER, width)];
        }
        ToolStatus::Ok => {}
    }
    let field = |key: &str| tool.input.get(key).and_then(Value::as_str);
    match tool.name.as_deref() {
        Some("edit") => {
            if let (Some(old), Some(new)) = (field("old_string"), field("new_string")) {
                return edit_preview(field("path").unwrap_or_default(), old, new, language, width);
            }
        }
        Some("write") => {
            if let Some(content) = field("content") {
                return write_preview(content, language, width, WRITE_PREVIEW);
            }
        }
        Some("shell") => return output(&tool.content, language, width, SHELL_TAIL, true),
        _ => {}
    }
    output(&tool.content, language, width, OUTPUT_LINES, false)
}

/// One line behind the result marker, cut to the width.
fn result_line(text: &str, style: Style, width: usize) -> Line {
    truncate(&Line::plain(RESULT).with(text, style), width)
}

/// Tool output: its first lines, or with `tail` its last ones, muted, with a
/// count of the rest.
fn output(content: &str, language: Language, width: usize, max: usize, tail: bool) -> Vec<Line> {
    let lines: Vec<&str> = content.trim_end().lines().collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        return vec![result_line(language.text(Text::ToolNoOutput), MUTED, width)];
    }
    let hidden = lines.len().saturating_sub(max);
    let more = language.fill(Text::MoreLines, &[("count", &hidden.to_string())]);
    let shown: &[&str] = if tail {
        &lines[hidden..]
    } else {
        &lines[..lines.len() - hidden]
    };
    let mut rows: Vec<String> = shown.iter().map(|line| (*line).to_owned()).collect();
    if hidden > 0 {
        if tail {
            rows.insert(0, more);
        } else {
            rows.push(more);
        }
    }
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let marker = if index == 0 { RESULT } else { UNDER_RESULT };
            truncate(&Line::plain(marker).with(row, MUTED), width)
        })
        .collect()
}

/// An edit's diff under a `path: +a −r` line.
pub(crate) fn edit_preview(
    path: &str,
    old: &str,
    new: &str,
    language: Language,
    width: usize,
) -> Vec<Line> {
    diff_block(path, old, new, language, width, DIFF_ROWS)
}

/// The diff of an edit with at most `rows` rows, under its summary line.
pub(crate) fn diff_block(
    path: &str,
    old: &str,
    new: &str,
    language: Language,
    width: usize,
    rows: usize,
) -> Vec<Line> {
    let lines = diff::diff(old, new);
    let (added, removed) = diff::counts(&lines);
    let summary = language.fill(
        Text::DiffSummary,
        &[
            ("path", path),
            ("added", &added.to_string()),
            ("removed", &removed.to_string()),
        ],
    );
    let mut out = vec![result_line(&summary, MUTED, width)];
    out.extend(diff::render(&lines, UNDER_RESULT, width, rows, |hidden| {
        language.fill(Text::MoreLines, &[("count", &hidden.to_string())])
    }));
    out
}

/// The first lines of a file being written, as added lines.
pub(crate) fn write_preview(
    content: &str,
    language: Language,
    width: usize,
    max: usize,
) -> Vec<Line> {
    let lines: Vec<&str> = content.lines().collect();
    let hidden = lines.len().saturating_sub(max);
    let mut out: Vec<Line> = lines[..lines.len() - hidden]
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let marker = if index == 0 { RESULT } else { UNDER_RESULT };
            truncate(
                &Line::plain(marker).with(format!("+ {line}"), SUCCESS),
                width,
            )
        })
        .collect();
    if hidden > 0 || out.is_empty() {
        let text = if out.is_empty() {
            language.text(Text::ToolNoOutput).to_owned()
        } else {
            language.fill(Text::MoreLines, &[("count", &hidden.to_string())])
        };
        let marker = if out.is_empty() { RESULT } else { UNDER_RESULT };
        out.push(truncate(&Line::plain(marker).with(text, MUTED), width));
    }
    out
}

/// The list of commands and keys.
fn help(language: Language, width: usize) -> Vec<Line> {
    let mut out = vec![Line::styled(language.text(Text::HelpCommands), BOLD)];
    let column = COMMANDS
        .iter()
        .map(|spec| display_width(&spec.usage()))
        .max()
        .unwrap_or(0);
    for spec in COMMANDS {
        let usage = spec.usage();
        let about = language.text(spec.about);
        let mut aliases = String::new();
        if !spec.aliases.is_empty() {
            let names: Vec<String> = spec.aliases.iter().map(|a| format!("/{a}")).collect();
            aliases = format!(" ({})", names.join(", "));
        }
        let pad = " ".repeat(column.saturating_sub(display_width(&usage)) + 2);
        let row = Line::plain("  ")
            .with(&usage, Style::new().fg(Color::Info))
            .with(pad, Style::new())
            .with(about, Style::new())
            .with(aliases, MUTED);
        let indent = " ".repeat((column + 4).min(width / 2));
        out.extend(prefixed(&row, width, Line::new(), Line::plain(indent)));
    }
    out.push(Line::new());
    out.push(Line::styled(language.text(Text::HelpKeys), BOLD));
    for key in [
        Text::KeyEnter,
        Text::KeyNewline,
        Text::KeyHistory,
        Text::KeyEditing,
        Text::KeyTab,
        Text::KeyEsc,
        Text::KeyCtrlC,
        Text::KeyCtrlD,
        Text::KeyCtrlL,
    ] {
        out.extend(para(language.text(key), Style::new(), width, "  ", "    "));
    }
    out
}

/// A resumed session's messages, plainly.
fn history(messages: &[Message], earlier: usize, language: Language, width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    if earlier > 0 {
        let text = language.fill(Text::EarlierMessages, &[("count", &earlier.to_string())]);
        out.extend(para(&text, MUTED, width, "", ""));
    }
    for message in messages {
        for block in &message.content {
            let lines = match (message.role, block) {
                (Role::User, ContentBlock::Text { text, .. }) => user(text, width),
                (Role::Assistant, ContentBlock::Text { text, .. }) => reply(text, true, width),
                (_, ContentBlock::ToolUse(tool_use)) => prefixed(
                    &Line::styled(label(&tool_use.name, &tool_use.input), BOLD),
                    width,
                    Line::styled(BULLET, MUTED),
                    Line::plain("  "),
                ),
                (_, ContentBlock::ToolResult(result)) => {
                    let first = result
                        .content
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .unwrap_or_default();
                    let style = if result.is_error() { DANGER } else { MUTED };
                    vec![result_line(first, style, width)]
                }
                _ => continue,
            };
            let is_result = matches!(block, ContentBlock::ToolResult(_));
            if !out.is_empty() && !is_result {
                out.push(Line::new());
            }
            out.extend(lines);
        }
    }
    out
}

/// The live line of a running tool call: a pulsing bullet and its summary.
pub(crate) fn running_tool(summary: &str, pulse: bool, width: usize) -> Vec<Line> {
    let dot = if pulse {
        ACCENT
    } else {
        Style::new().fg(Color::Muted)
    };
    prefixed(
        &Line::plain(summary),
        width,
        Line::from(Span::styled(BULLET, dot)),
        Line::plain("  "),
    )
}

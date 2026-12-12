//! The view: turning the state machine's data into lines.
//!
//! Every function here is pure and takes the width it must keep to; none
//! returns a line wider than that. [`transcript`] renders what goes into the
//! scrollback; the rest of this module draws the pieces of the live area: the
//! input box, dialogs and pickers in a frame, the slash menu, the status line
//! with its spinner, and the status bar.

pub(crate) mod diff;
pub(crate) mod transcript;

use std::time::Duration;

use crate::editor::Editor;
use crate::i18n::{Language, Text};
use crate::mascot;
use crate::slash::CommandSpec;
use crate::style::{Color, Line, Span, Style, fit, spread, truncate, wrap_indented};

pub(crate) const ACCENT: Style = Style::new().fg(Color::Accent);
pub(crate) const BOLD: Style = Style::new().bold();
pub(crate) const MUTED: Style = Style::new().fg(Color::Muted);
pub(crate) const SUCCESS: Style = Style::new().fg(Color::Success);
pub(crate) const WARNING: Style = Style::new().fg(Color::Warning);
pub(crate) const DANGER: Style = Style::new().fg(Color::Danger);
const INFO: Style = Style::new().fg(Color::Info);
const SELECTED: Style = Style::new().fg(Color::Accent).bold();

/// The spinner's frames, one per [`SPINNER_STEP`].
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// How long each spinner frame shows; also how often the live area needs
/// redrawing while something is animated.
pub(crate) const SPINNER_STEP: Duration = Duration::from_millis(100);
/// The narrowest width at which things are drawn in a frame.
const BOX_MIN_WIDTH: usize = 8;
/// The marker of the selected row in menus and pickers.
const POINTER: &str = "❯ ";

/// Wraps text, one logical line at a time, with `first` in front of the very
/// first row and `rest` in front of every other.
pub(crate) fn para(text: &str, style: Style, width: usize, first: &str, rest: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut lines = text.lines().peekable();
    if lines.peek().is_none() {
        return vec![Line::new()];
    }
    for (index, line) in lines.enumerate() {
        let lead = if index == 0 { first } else { rest };
        out.extend(wrap_indented(
            &Line::styled(line, style),
            width,
            &Line::plain(lead),
            &Line::plain(rest),
        ));
    }
    out
}

/// Wraps one line with styled prefixes: `first` on the first row, `rest` on
/// the others.
pub(crate) fn prefixed(line: &Line, width: usize, first: Line, rest: Line) -> Vec<Line> {
    wrap_indented(line, width, &first, &rest)
}

/// A count of tokens, short: `999`, `12.3k`, `4.5M`.
pub(crate) fn tokens(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..999_950 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

/// An elapsed time: `12s`, `3m 4s`.
pub(crate) fn elapsed(duration: Duration, language: Language) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        language.fill(Text::Seconds, &[("s", &seconds.to_string())])
    } else {
        language.fill(
            Text::MinutesSeconds,
            &[
                ("m", &(seconds / 60).to_string()),
                ("s", &(seconds % 60).to_string()),
            ],
        )
    }
}

/// How long ago something happened, given both times in milliseconds since
/// the epoch.
pub(crate) fn ago(then_ms: i64, now_ms: i64, language: Language) -> String {
    let minutes = now_ms.saturating_sub(then_ms).max(0) / 60_000;
    let (key, n) = match minutes {
        0 => return language.text(Text::AgoJustNow).to_owned(),
        1..60 => (Text::AgoMinutes, minutes),
        60..1440 => (Text::AgoHours, minutes / 60),
        _ => (Text::AgoDays, minutes / 1440),
    };
    language.fill(key, &[("n", &n.to_string())])
}

/// The spinner frame for a time since the animation started.
pub(crate) fn spinner(since: Duration) -> &'static str {
    let step = since.as_millis() / SPINNER_STEP.as_millis();
    SPINNER[(step % SPINNER.len() as u128) as usize]
}

/// The opening banner: the mascot beside the version, the session, the
/// directory and a hint, in a frame. Narrow terminals get the text alone.
pub(crate) fn banner(banner: &transcript::Banner, language: Language, width: usize) -> Vec<Line> {
    let title = language.fill(Text::BannerTitle, &[("version", &banner.version)]);
    let mut text = vec![Line::new(), Line::styled(title, ACCENT.bold())];
    text.push(match &banner.session {
        Some(session) => Line::plain(session),
        None if banner.sign_in_needed => Line::styled(language.text(Text::NotSignedIn), WARNING),
        None => Line::styled(language.text(Text::NoSessionOpen), WARNING),
    });
    text.push(Line::styled(&banner.cwd, MUTED));
    text.push(Line::styled(language.text(Text::BannerHint), MUTED));
    let text_width = text.iter().map(Line::width).max().unwrap_or(0);
    let gap = 2;
    let with_mascot = mascot::WIDTH + gap + text_width + 4;
    if width >= mascot::WIDTH + gap + 4 + 12 {
        let box_width = with_mascot.min(width);
        let mascot = mascot::lines(false);
        let rows = mascot
            .into_iter()
            .zip(text)
            .map(|(mut row, text)| {
                row.push(Span::plain(" ".repeat(gap)));
                row.append(text);
                row
            })
            .collect();
        boxed(rows, box_width, MUTED)
    } else if width >= BOX_MIN_WIDTH {
        boxed(text.into_iter().skip(1).collect(), width, MUTED)
    } else {
        text.into_iter()
            .skip(1)
            .map(|line| truncate(&line, width))
            .collect()
    }
}

/// Puts lines in a rounded frame exactly `width` wide; each line is cut or
/// padded to the inside width. Below [`BOX_MIN_WIDTH`] there is no frame,
/// only the lines, cut to the width.
pub(crate) fn boxed(content: Vec<Line>, width: usize, border: Style) -> Vec<Line> {
    if width < BOX_MIN_WIDTH {
        return content.iter().map(|line| truncate(line, width)).collect();
    }
    let inner = width - 4;
    let rule = "─".repeat(width - 2);
    let mut out = Vec::with_capacity(content.len() + 2);
    out.push(Line::styled(format!("╭{rule}╮"), border));
    for line in content {
        let mut row = Line::styled("│ ", border);
        row.append(fit(&line, inner));
        row.push(Span::styled(" │", border));
        out.push(row);
    }
    out.push(Line::styled(format!("╰{rule}╯"), border));
    out
}

/// Whether boxes are drawn with a frame at this width.
pub(crate) fn framed(width: usize) -> bool {
    width >= BOX_MIN_WIDTH
}

/// The width the editor lays its text out at inside the input box.
pub(crate) fn editor_width(width: usize) -> usize {
    if width >= BOX_MIN_WIDTH {
        width - 6
    } else if width >= 3 {
        width - 2
    } else {
        width
    }
}

/// The input box: the prompt and the editor's rows, at most `max_rows` of
/// them (scrolled to keep the cursor in view), in a frame when there is room.
/// Returns the lines and the cursor's row and column within them.
pub(crate) fn input_box(
    editor: &Editor,
    width: usize,
    max_rows: usize,
    border: Style,
    prompt: &str,
) -> (Vec<Line>, Option<(usize, usize)>) {
    let inner = editor_width(width);
    if width == 0 {
        return (Vec::new(), None);
    }
    let layout = editor.layout(inner);
    let max_rows = max_rows.max(1);
    let start = (layout.cursor_row + 1).saturating_sub(max_rows);
    let end = (start + max_rows).min(layout.lines.len());
    let prompt_width = if width >= 3 { 2 } else { 0 };
    let rows: Vec<Line> = layout.lines[start..end]
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let lead = match (prompt_width, start + index) {
                (0, _) => "",
                (_, 0) => prompt,
                _ => "  ",
            };
            let mut row = Line::styled(lead, ACCENT.bold());
            row.push(Span::plain(text));
            row
        })
        .collect();
    let cursor_row = layout.cursor_row - start;
    if width >= BOX_MIN_WIDTH {
        let col = 2 + prompt_width + layout.cursor_col;
        (boxed(rows, width, border), Some((cursor_row + 1, col)))
    } else {
        let col = (prompt_width + layout.cursor_col).min(width.saturating_sub(1));
        let rows = rows.iter().map(|row| truncate(row, width)).collect();
        (rows, Some((cursor_row, col)))
    }
}

/// The line above the input box while something runs: a spinner, what is
/// happening, details in brackets, and how to stop it.
pub(crate) fn status_line(
    spin: &str,
    label: &str,
    details: &[String],
    width: usize,
    color: Style,
) -> Line {
    let mut line = Line::styled(format!("{spin} "), ACCENT).with(label, color);
    if !details.is_empty() {
        line.push(Span::styled(format!(" ({})", details.join(" · ")), MUTED));
    }
    truncate(&line, width)
}

/// The data the status bar shows.
pub(crate) struct Bar {
    /// Model, credential and directory, or "no session" and the directory.
    pub left: Vec<String>,
    /// Session tokens in and out.
    pub tokens: Option<(u64, u64)>,
    /// The last step's context size.
    pub context: Option<u64>,
    /// Tool calls run without asking.
    pub auto_approve: bool,
    pub language: Language,
}

/// The status bar: the session on the left, counters on the right. When
/// space runs short the right side drops its least important parts first
/// (context, then tokens, then the language), and the left side is cut.
pub(crate) fn status_bar(bar: &Bar, width: usize) -> Line {
    let language = bar.language;
    // In order of importance; the last is dropped first.
    let mut right: Vec<(String, Style)> = Vec::new();
    if bar.auto_approve {
        right.push((language.text(Text::BarAutoApprove).to_owned(), WARNING));
    }
    right.push((language.code().to_ascii_uppercase(), MUTED));
    if let Some((input, output)) = bar.tokens {
        right.push((format!("↑{} ↓{}", tokens(input), tokens(output)), MUTED));
    }
    if let Some(context) = bar.context {
        right.push((
            language.fill(Text::BarContext, &[("tokens", &tokens(context))]),
            MUTED,
        ));
    }
    let left = Line::styled(bar.left.join(" · "), MUTED);
    let min_left = left.width().min(24);
    loop {
        let mut line = Line::new();
        for (index, (text, style)) in right.iter().enumerate() {
            if index > 0 {
                line.push(Span::styled(" · ", MUTED));
            }
            line.push(Span::styled(text, *style));
        }
        let room = width.saturating_sub(line.width() + 1);
        if right.is_empty() || room >= min_left {
            if right.is_empty() {
                return fit(&left, width);
            }
            return spread(&truncate(&left, room), &line, width);
        }
        right.pop();
    }
}

/// The slash menu: the matching commands with their arguments and what they
/// do, the selected one marked. At most `max` rows, scrolled to keep the
/// selection in view.
pub(crate) fn menu(
    matches: &[&CommandSpec],
    selected: usize,
    language: Language,
    width: usize,
    max: usize,
) -> Vec<Line> {
    if matches.is_empty() {
        return vec![truncate(
            &Line::styled(format!("  {}", language.text(Text::MenuNoMatch)), MUTED),
            width,
        )];
    }
    let column = matches
        .iter()
        .map(|spec| spec.usage().chars().count())
        .max()
        .unwrap_or(0);
    let max = max.max(1);
    let start = (selected + 1).saturating_sub(max);
    matches
        .iter()
        .enumerate()
        .skip(start)
        .take(max)
        .map(|(index, spec)| {
            let chosen = index == selected;
            let usage = spec.usage();
            let pad = " ".repeat(column - usage.chars().count() + 2);
            let (pointer, style) = if chosen {
                (POINTER, SELECTED)
            } else {
                ("  ", INFO)
            };
            let line = Line::styled(pointer, SELECTED)
                .with(format!("{usage}{pad}"), style)
                .with(language.text(spec.about), MUTED);
            truncate(&line, width)
        })
        .collect()
}

/// A list to choose from, as the rows inside a dialog: the selected row
/// marked, numbered, at most `max` rows scrolled to keep the selection in
/// view.
pub(crate) fn choices(items: &[(String, String)], selected: usize, max: usize) -> Vec<Line> {
    let max = max.max(1);
    let start = (selected + 1).saturating_sub(max);
    items
        .iter()
        .enumerate()
        .skip(start)
        .take(max)
        .map(|(index, (label, detail))| {
            let chosen = index == selected;
            let pointer = if chosen { POINTER } else { "  " };
            let style = if chosen { SELECTED } else { Style::new() };
            let mut line =
                Line::styled(pointer, SELECTED).with(format!("{}. {label}", index + 1), style);
            if !detail.is_empty() {
                line.push(Span::styled(format!("  {detail}"), MUTED));
            }
            line
        })
        .collect()
}

/// A hint below the input box.
pub(crate) fn hint(text: &str, width: usize) -> Line {
    truncate(&Line::styled(format!("  {text}"), MUTED), width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_are_short() {
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(12_345), "12.3k");
        assert_eq!(tokens(999_999), "1.0M");
        assert_eq!(tokens(4_500_000), "4.5M");
    }

    #[test]
    fn elapsed_times_and_ages_read_naturally_in_both_languages() {
        assert_eq!(elapsed(Duration::from_secs(12), Language::En), "12s");
        assert_eq!(elapsed(Duration::from_secs(184), Language::Tr), "3 dk 4 sn");
        assert_eq!(ago(0, 30_000, Language::En), "just now");
        assert_eq!(ago(0, 7_200_000, Language::Tr), "2 sa önce");
        assert_eq!(ago(0, 3 * 86_400_000, Language::En), "3d ago");
    }

    #[test]
    fn a_frame_is_exactly_as_wide_as_asked() {
        for width in 0..30 {
            for line in boxed(vec![Line::plain("some text that is long")], width, MUTED) {
                assert!(line.width() <= width);
                if width >= BOX_MIN_WIDTH {
                    assert_eq!(line.width(), width);
                }
            }
        }
    }

    #[test]
    fn the_status_bar_drops_details_before_cutting_the_session() {
        let bar = Bar {
            left: vec!["model-x".into(), "API key".into(), "~/p".into()],
            tokens: Some((12_300, 4_500)),
            context: Some(45_200),
            auto_approve: true,
            language: Language::En,
        };
        let wide = status_bar(&bar, 100).text();
        assert!(wide.starts_with("model-x · API key · ~/p"));
        assert!(wide.ends_with("auto-approve · EN · ↑12.3k ↓4.5k · ctx 45.2k"));
        let narrow = status_bar(&bar, 50).text();
        assert!(!narrow.contains("ctx"));
        assert!(narrow.contains("auto-approve"));
        for width in 0..100 {
            assert!(status_bar(&bar, width).width() <= width);
        }
    }
}

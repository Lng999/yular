//! Styled text: colours, spans and lines, display width, wrapping and
//! truncation.
//!
//! Everything here is pure. A [`Line`] knows how many terminal columns it
//! takes and can turn itself into ANSI text, but nothing in this module writes
//! to a terminal. The interface relies on two promises: a line's width is the
//! number of columns the terminal uses for it, and the wrapping and truncation
//! helpers never return a line wider than the width they were given.
//!
//! Text that enters a [`Span`] through its constructors is cleaned first (see
//! [`sanitize`]). Model output may contain escape sequences, carriage returns
//! or bells that would corrupt the screen, so control characters are replaced
//! with visible symbols and tabs are expanded to spaces.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Columns between tab stops when tabs are expanded to spaces.
pub const TAB_WIDTH: usize = 4;

/// The marker that ends truncated text, and stands in for a character too
/// wide to fit at all. It is one column wide.
pub const ELLIPSIS: &str = "…";

/// A foreground colour.
///
/// The named colours are roles, not hues: the interface says "this is muted"
/// and [`Color::foreground_sgr`] decides what that looks like. Keeping that
/// decision in one function is what makes a theme possible later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    /// The terminal's own foreground colour.
    #[default]
    Default,
    /// yular's brand colour, a warm orange.
    Accent,
    /// Secondary text: hints, URLs, borders.
    Muted,
    /// Something went well.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed or is dangerous.
    Danger,
    /// Neutral highlights, such as code.
    Info,
    /// A colour from the 256-colour palette, by index.
    Ansi(u8),
    /// A 24-bit colour, for terminals that support it.
    Rgb(u8, u8, u8),
}

impl Color {
    /// The SGR parameters that select this colour as the foreground, or `None`
    /// for [`Color::Default`], which needs none after a reset.
    ///
    /// This is the only place that maps the palette to terminal colours. The
    /// roles use the 256-colour palette or the basic 16 colours, which almost
    /// every terminal supports; 24-bit colour is left to [`Color::Rgb`].
    pub fn foreground_sgr(self) -> Option<String> {
        let code = match self {
            Color::Default => return None,
            Color::Accent => "38;5;208".to_owned(),
            Color::Muted => "38;5;245".to_owned(),
            Color::Success => "32".to_owned(),
            Color::Warning => "33".to_owned(),
            Color::Danger => "31".to_owned(),
            Color::Info => "36".to_owned(),
            Color::Ansi(index) => format!("38;5;{index}"),
            Color::Rgb(r, g, b) => format!("38;2;{r};{g};{b}"),
        };
        Some(code)
    }
}

/// How a piece of text looks: a foreground colour and text attributes.
///
/// The builder methods return a changed copy, so styles read naturally:
/// `Style::new().fg(Color::Accent).bold()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    /// The foreground colour.
    pub fg: Color,
    /// Bold, or bright on some terminals.
    pub bold: bool,
    /// Dim, or faint.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
    /// Struck through.
    pub strikethrough: bool,
    /// Foreground and background swapped.
    pub reverse: bool,
}

impl Style {
    /// The plain style: default colour, no attributes.
    pub const fn new() -> Self {
        Style {
            fg: Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikethrough: false,
            reverse: false,
        }
    }

    /// This style with the foreground colour `color`.
    pub const fn fg(mut self, color: Color) -> Self {
        self.fg = color;
        self
    }

    /// This style, bold.
    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// This style, dim.
    pub const fn dim(mut self) -> Self {
        self.dim = true;
        self
    }

    /// This style, italic.
    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    /// This style, underlined.
    pub const fn underline(mut self) -> Self {
        self.underline = true;
        self
    }

    /// This style, struck through.
    pub const fn strikethrough(mut self) -> Self {
        self.strikethrough = true;
        self
    }

    /// This style, reversed.
    pub const fn reverse(mut self) -> Self {
        self.reverse = true;
        self
    }

    /// This style with `over` laid on top: attributes from either are kept,
    /// and `over`'s colour wins unless it is [`Color::Default`].
    ///
    /// Nested markup uses this, so bold text inside a link stays a link.
    pub const fn patch(self, over: Style) -> Self {
        Style {
            fg: match over.fg {
                Color::Default => self.fg,
                color => color,
            },
            bold: self.bold || over.bold,
            dim: self.dim || over.dim,
            italic: self.italic || over.italic,
            underline: self.underline || over.underline,
            strikethrough: self.strikethrough || over.strikethrough,
            reverse: self.reverse || over.reverse,
        }
    }

    /// Whether this is the plain style, which needs no escape sequence.
    pub fn is_plain(&self) -> bool {
        *self == Style::new()
    }

    /// Appends the escape sequence that switches from any style to this one.
    /// It starts with a reset, so nothing from an earlier style leaks in.
    fn write_sgr(&self, out: &mut String) {
        out.push_str("\x1b[0");
        if let Some(color) = self.fg.foreground_sgr() {
            out.push(';');
            out.push_str(&color);
        }
        let attributes = [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.reverse, "7"),
            (self.strikethrough, "9"),
        ];
        for (on, code) in attributes {
            if on {
                out.push(';');
                out.push_str(code);
            }
        }
        out.push('m');
    }
}

/// A run of text in one style.
///
/// The constructors clean the text with [`sanitize`]. The fields are public
/// for convenience; text put there directly is not cleaned, but
/// [`Line::to_ansi`] still drops any control character it finds, so the
/// terminal is safe either way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    /// The text, which should hold no control characters or newlines.
    pub text: String,
    /// How the text looks.
    pub style: Style,
}

impl Span {
    /// Unstyled text.
    pub fn plain(text: impl AsRef<str>) -> Self {
        Span::styled(text, Style::new())
    }

    /// Text in `style`.
    pub fn styled(text: impl AsRef<str>, style: Style) -> Self {
        Span {
            text: sanitize(text.as_ref()),
            style,
        }
    }

    /// The number of terminal columns the text takes.
    pub fn width(&self) -> usize {
        display_width(&self.text)
    }
}

impl From<&str> for Span {
    fn from(text: &str) -> Self {
        Span::plain(text)
    }
}

impl From<String> for Span {
    fn from(text: String) -> Self {
        Span::plain(text)
    }
}

/// One row of styled text: the spans side by side, with no newline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// The spans, left to right.
    pub spans: Vec<Span>,
}

impl Line {
    /// An empty line.
    pub const fn new() -> Self {
        Line { spans: Vec::new() }
    }

    /// A line of unstyled text.
    pub fn plain(text: impl AsRef<str>) -> Self {
        Line::styled(text, Style::new())
    }

    /// A line of text in one style.
    pub fn styled(text: impl AsRef<str>, style: Style) -> Self {
        let mut line = Line::new();
        line.push(Span::styled(text, style));
        line
    }

    /// This line with `text` in `style` added at the end; for building lines
    /// in one expression.
    pub fn with(mut self, text: impl AsRef<str>, style: Style) -> Self {
        self.push(Span::styled(text, style));
        self
    }

    /// Adds a span at the end. Empty spans are skipped.
    pub fn push(&mut self, span: Span) {
        if !span.text.is_empty() {
            self.spans.push(span);
        }
    }

    /// Adds all of `other`'s spans at the end.
    pub fn append(&mut self, other: Line) {
        for span in other.spans {
            self.push(span);
        }
    }

    /// The number of terminal columns the line takes.
    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    /// Whether the line holds no text at all.
    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|span| span.text.is_empty())
    }

    /// The text without styling.
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    /// The line as text for the terminal.
    ///
    /// With `colors` off there is no escape sequence at all, which is what
    /// `NO_COLOR` asks for and what tests compare against. With `colors` on,
    /// every style change starts with a reset and a styled line ends with a
    /// reset, so a line never leaks its style into the next. Control
    /// characters are dropped in both cases.
    pub fn to_ansi(&self, colors: bool) -> String {
        let mut out = String::new();
        let mut current = Style::new();
        for span in &self.spans {
            if colors && span.style != current {
                span.style.write_sgr(&mut out);
                current = span.style;
            }
            out.extend(span.text.chars().filter(|c| !c.is_control()));
        }
        if colors && !current.is_plain() {
            out.push_str("\x1b[0m");
        }
        out
    }
}

impl From<&str> for Line {
    fn from(text: &str) -> Self {
        Line::plain(text)
    }
}

impl From<String> for Line {
    fn from(text: String) -> Self {
        Line::plain(text)
    }
}

impl From<Span> for Line {
    fn from(span: Span) -> Self {
        let mut line = Line::new();
        line.push(span);
        line
    }
}

impl From<Vec<Span>> for Line {
    fn from(spans: Vec<Span>) -> Self {
        let mut line = Line::new();
        for span in spans {
            line.push(span);
        }
        line
    }
}

/// Makes text safe to show: control characters become visible and tabs
/// become spaces.
///
/// A control character can move the cursor, ring the bell or start an escape
/// sequence, so none may reach the terminal. C0 controls and DEL become their
/// Unicode "control picture" (ESC shows as `␛`, a newline as `␊`), which shows
/// the user that something was there; C1 controls become `�`. A tab advances
/// to the next multiple of [`TAB_WIDTH`] columns, counted from the start of
/// `text`.
pub fn sanitize(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let spaces = TAB_WIDTH - column % TAB_WIDTH;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else if grapheme.chars().any(char::is_control) {
            for c in grapheme.chars() {
                let shown = visible_control(c);
                out.push(shown);
                column += shown.width().unwrap_or(0);
            }
        } else {
            out.push_str(grapheme);
            column += grapheme_width(grapheme);
        }
    }
    out
}

/// The visible stand-in for a control character; other characters are
/// returned unchanged.
fn visible_control(c: char) -> char {
    match u32::from(c) {
        code @ 0x00..=0x1f => char::from_u32(0x2400 + code).unwrap_or('\u{fffd}'),
        0x7f => '\u{2421}',
        _ if c.is_control() => '\u{fffd}',
        _ => c,
    }
}

/// The number of terminal columns `text` takes.
///
/// Text is measured one grapheme (user-perceived character) at a time, so a
/// letter with combining accents counts once, and emoji sequences such as
/// flags, skin tones and families count as one wide character. Wide CJK
/// characters take two columns. Control characters take none: they are never
/// printed as they are (see [`sanitize`]).
pub fn display_width(text: &str) -> usize {
    text.graphemes(true).map(grapheme_width).sum()
}

/// The number of terminal columns one grapheme takes; see [`display_width`].
pub fn grapheme_width(grapheme: &str) -> usize {
    if grapheme.chars().any(char::is_control) {
        grapheme
            .chars()
            .filter(|c| !c.is_control())
            .map(|c| c.width().unwrap_or(0))
            .sum()
    } else {
        grapheme.width()
    }
}

/// Wraps a line to `width` columns at word boundaries, keeping its styles.
///
/// Spaces where the line breaks are dropped; spaces at the very start are
/// kept, so indentation survives. A word longer than a whole row is broken
/// between characters, filling the current row first. A wide character is
/// never split: it moves to the next row, and one that cannot fit even on an
/// empty row (a two-column character at width 1) is shown as [`ELLIPSIS`].
///
/// The result always has at least one line, even for an empty line or a
/// width of 0 (where the one line is empty), and no line is wider than
/// `width`.
pub fn wrap(line: &Line, width: usize) -> Vec<Line> {
    wrap_prefixed(line, width, &Line::new(), &Line::new(), false)
}

/// Like [`wrap`], with a hanging indent: `first` goes in front of the first
/// row and `rest` in front of every other row.
///
/// For a list item, `first` is the bullet (`"• "`) and `rest` is as many
/// spaces, so wrapped text lines up after the bullet. A prefix that would
/// leave no room for text is left out on the rows it belongs to.
pub fn wrap_indented(line: &Line, width: usize, first: &Line, rest: &Line) -> Vec<Line> {
    wrap_prefixed(line, width, first, rest, false)
}

/// Wraps a line to `width` columns between characters, ignoring word
/// boundaries and keeping every space.
///
/// This suits code and other preformatted text, where moving words around
/// would change the meaning of the spacing. The same guarantees as [`wrap`]
/// hold: at least one line, none wider than `width`.
pub fn wrap_hard(line: &Line, width: usize) -> Vec<Line> {
    wrap_prefixed(line, width, &Line::new(), &Line::new(), true)
}

/// The engine behind the wrapping functions: word wrapping, or character
/// wrapping when `hard` is set, with a prefix on the first and later rows.
pub(crate) fn wrap_prefixed(
    line: &Line,
    width: usize,
    first: &Line,
    rest: &Line,
    hard: bool,
) -> Vec<Line> {
    if width == 0 {
        return vec![Line::new()];
    }
    let none = Line::new();
    let first = if first.width() < width { first } else { &none };
    let rest = if rest.width() < width { rest } else { &none };
    let mut rows = Rows::new(width - first.width(), width - rest.width());
    let glyphs = glyphs(line);
    if hard {
        for glyph in glyphs {
            rows.place(glyph);
        }
    } else {
        wrap_words(&glyphs, &mut rows);
    }
    rows.rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let mut out = if index == 0 {
                first.clone()
            } else {
                rest.clone()
            };
            for glyph in row {
                push_glyph(&mut out, glyph.text, glyph.style);
            }
            out
        })
        .collect()
}

/// Greedy word wrapping of `glyphs` into `rows`.
fn wrap_words<'a>(glyphs: &[Glyph<'a>], rows: &mut Rows<'a>) {
    let mut pending: &[Glyph<'a>] = &[];
    let mut start = 0;
    while start < glyphs.len() {
        let space = is_break_space(glyphs[start].text);
        let mut end = start + 1;
        while end < glyphs.len() && is_break_space(glyphs[end].text) == space {
            end += 1;
        }
        let run = &glyphs[start..end];
        start = end;
        if space {
            pending = run;
            continue;
        }
        let word = total_width(run);
        let gap = total_width(pending);
        let limit = rows.limit();
        if rows.width + gap + word <= limit {
            rows.extend(pending);
            rows.extend(run);
        } else if rows.width > 0 && word <= rows.rest_limit {
            rows.new_row();
            rows.extend(run);
        } else if rows.width == 0 && word <= limit {
            rows.extend(run);
        } else {
            // Longer than a whole row: break it, starting on this row.
            if rows.width > 0 {
                if rows.width + gap < limit {
                    rows.extend(pending);
                } else {
                    rows.new_row();
                }
            }
            for glyph in run {
                rows.place(*glyph);
            }
        }
        pending = &[];
    }
}

/// Cuts a line down to `width` columns, ending it with [`ELLIPSIS`] if
/// anything was cut. A line that fits is returned unchanged.
pub fn truncate(line: &Line, width: usize) -> Line {
    if line.width() <= width {
        return line.clone();
    }
    let mut out = Line::new();
    if width == 0 {
        return out;
    }
    let budget = width - 1;
    let mut used = 0;
    let mut ellipsis_style = Style::new();
    for glyph in glyphs(line) {
        if used + glyph.width > budget {
            ellipsis_style = glyph.style;
            break;
        }
        push_glyph(&mut out, glyph.text, glyph.style);
        used += glyph.width;
    }
    push_glyph(&mut out, ELLIPSIS, ellipsis_style);
    out
}

/// A line exactly `width` columns wide: truncated if longer, padded with
/// spaces on the right if shorter.
pub fn fit(line: &Line, width: usize) -> Line {
    let mut out = truncate(line, width);
    let pad = width.saturating_sub(out.width());
    out.push(Span::plain(" ".repeat(pad)));
    out
}

/// A line exactly `width` columns wide with the text against the right
/// edge: truncated if longer, padded with spaces on the left if shorter.
pub fn align_right(line: &Line, width: usize) -> Line {
    let text = truncate(line, width);
    let mut out = Line::plain(" ".repeat(width.saturating_sub(text.width())));
    out.append(text);
    out
}

/// A line exactly `width` columns wide with `left` at the left edge and
/// `right` at the right edge, as in a status bar.
///
/// `left` wins when space is short: `right` is shown only if it fits whole
/// with at least one space between the two; otherwise the result is `left`
/// alone, fitted to `width`.
pub fn spread(left: &Line, right: &Line, width: usize) -> Line {
    let left_width = left.width();
    let right_width = right.width();
    let gap = usize::from(left_width > 0);
    if right_width > 0 && left_width + gap + right_width <= width {
        let mut out = left.clone();
        out.push(Span::plain(" ".repeat(width - left_width - right_width)));
        out.append(right.clone());
        out
    } else {
        fit(left, width)
    }
}

/// One grapheme of a line, with its style and width.
#[derive(Clone, Copy, Debug)]
struct Glyph<'a> {
    text: &'a str,
    style: Style,
    width: usize,
}

/// The graphemes of a line, in order.
fn glyphs(line: &Line) -> Vec<Glyph<'_>> {
    line.spans
        .iter()
        .flat_map(|span| {
            span.text.graphemes(true).map(move |text| Glyph {
                text,
                style: span.style,
                width: grapheme_width(text),
            })
        })
        .collect()
}

fn total_width(glyphs: &[Glyph<'_>]) -> usize {
    glyphs.iter().map(|glyph| glyph.width).sum()
}

/// Whether a grapheme is a space a line may break at. No-break spaces are
/// whitespace but must keep their neighbours together.
fn is_break_space(grapheme: &str) -> bool {
    grapheme
        .chars()
        .all(|c| c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}'))
}

/// Adds text to the end of a line, merging it into the last span when the
/// style matches. The text is taken as already clean.
fn push_glyph(line: &mut Line, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    match line.spans.last_mut() {
        Some(last) if last.style == style => last.text.push_str(text),
        _ => line.spans.push(Span {
            text: text.to_owned(),
            style,
        }),
    }
}

/// Rows being filled while wrapping. The first row may have a different
/// width limit from the rest, because of a hanging indent.
struct Rows<'a> {
    rows: Vec<Vec<Glyph<'a>>>,
    /// The width of the last row so far.
    width: usize,
    first_limit: usize,
    rest_limit: usize,
}

impl<'a> Rows<'a> {
    /// Both limits must be at least 1.
    fn new(first_limit: usize, rest_limit: usize) -> Self {
        Rows {
            rows: vec![Vec::new()],
            width: 0,
            first_limit,
            rest_limit,
        }
    }

    /// The width limit of the last row.
    fn limit(&self) -> usize {
        if self.rows.len() == 1 {
            self.first_limit
        } else {
            self.rest_limit
        }
    }

    fn new_row(&mut self) {
        self.rows.push(Vec::new());
        self.width = 0;
    }

    /// Adds glyphs to the last row without checking the limit; the caller
    /// has made sure they fit.
    fn extend(&mut self, glyphs: &[Glyph<'a>]) {
        for glyph in glyphs {
            self.push(*glyph);
        }
    }

    fn push(&mut self, glyph: Glyph<'a>) {
        if let Some(row) = self.rows.last_mut() {
            row.push(glyph);
        }
        self.width += glyph.width;
    }

    /// Adds one glyph, starting a new row first if it does not fit. A glyph
    /// too wide for any row becomes an ellipsis.
    fn place(&mut self, glyph: Glyph<'a>) {
        if self.width + glyph.width > self.limit() && self.width > 0 {
            self.new_row();
        }
        if glyph.width > self.limit() {
            self.push(Glyph {
                text: ELLIPSIS,
                style: glyph.style,
                width: 1,
            });
        } else {
            self.push(glyph);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(Line::text).collect()
    }

    #[test]
    fn ascii_and_turkish_letters_are_one_column_each() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("ğüşıöç"), 6);
        assert_eq!(display_width("ĞÜŞİÖÇ"), 6);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn cjk_characters_and_emoji_are_two_columns() {
        assert_eq!(display_width("日本語"), 6);
        assert_eq!(display_width("한국"), 4);
        assert_eq!(display_width("😀"), 2);
        assert_eq!(display_width("👍🏽"), 2);
        assert_eq!(display_width("👨‍👩‍👧"), 2);
        assert_eq!(display_width("🇹🇷"), 2);
    }

    #[test]
    fn combining_marks_add_no_width() {
        assert_eq!(display_width("e\u{301}"), 1);
        assert_eq!(display_width("s\u{327}i\u{307}"), 2);
    }

    #[test]
    fn control_characters_have_no_width() {
        assert_eq!(display_width("\x1b[31m"), 4);
        assert_eq!(display_width("\x07"), 0);
        assert_eq!(display_width("a\rb"), 2);
        assert_eq!(display_width("\u{9b}"), 0);
    }

    #[test]
    fn sanitize_makes_control_characters_visible() {
        assert_eq!(sanitize("a\x1b[2Jb"), "a\u{241b}[2Jb");
        assert_eq!(sanitize("bell\x07"), "bell\u{2407}");
        assert_eq!(sanitize("one\r\ntwo"), "one\u{240d}\u{240a}two");
        assert_eq!(sanitize("del\x7f"), "del\u{2421}");
        assert_eq!(sanitize("csi\u{9b}"), "csi\u{fffd}");
        assert_eq!(sanitize("plain ğ 日本"), "plain ğ 日本");
    }

    #[test]
    fn sanitize_expands_tabs_to_the_next_stop() {
        assert_eq!(sanitize("\tx"), "    x");
        assert_eq!(sanitize("ab\tc"), "ab  c");
        assert_eq!(sanitize("abcd\te"), "abcd    e");
        assert_eq!(sanitize("日\tx"), "日  x");
    }

    #[test]
    fn span_constructors_sanitize_their_text() {
        let span = Span::plain("x\x1by");
        assert_eq!(span.text, "x\u{241b}y");
        assert_eq!(span.width(), 3);
        assert!(!Line::from("a\x07").text().contains('\x07'));
    }

    #[test]
    fn without_colors_there_are_no_escape_sequences() {
        let line =
            Line::styled("warn", Style::new().fg(Color::Warning).bold()).with(" me", Style::new());
        assert_eq!(line.to_ansi(false), "warn me");
    }

    #[test]
    fn with_colors_a_styled_line_resets_at_the_end() {
        let line = Line::plain("a").with("b", Style::new().fg(Color::Accent).bold());
        assert_eq!(line.to_ansi(true), "a\x1b[0;38;5;208;1mb\x1b[0m");
        let back = Line::styled("x", Style::new().italic()).with("y", Style::new());
        assert_eq!(back.to_ansi(true), "\x1b[0;3mx\x1b[0my");
        assert_eq!(Line::plain("plain").to_ansi(true), "plain");
    }

    #[test]
    fn to_ansi_drops_controls_put_in_a_span_directly() {
        let line = Line {
            spans: vec![Span {
                text: "a\x1b[2Jb\r".to_owned(),
                style: Style::new(),
            }],
        };
        assert_eq!(line.to_ansi(true), "a[2Jb");
        assert_eq!(line.width(), display_width(&line.to_ansi(false)));
    }

    #[test]
    fn every_color_role_has_one_sgr_code() {
        assert_eq!(Color::Default.foreground_sgr(), None);
        assert_eq!(Color::Accent.foreground_sgr().as_deref(), Some("38;5;208"));
        assert_eq!(Color::Ansi(42).foreground_sgr().as_deref(), Some("38;5;42"));
        assert_eq!(
            Color::Rgb(1, 2, 3).foreground_sgr().as_deref(),
            Some("38;2;1;2;3")
        );
    }

    #[test]
    fn patch_keeps_attributes_and_prefers_the_new_color() {
        let base = Style::new().fg(Color::Info).bold();
        assert_eq!(base.patch(Style::new().italic()), base.italic());
        assert_eq!(base.patch(Style::new().fg(Color::Danger)).fg, Color::Danger);
    }

    #[test]
    fn wrap_breaks_at_spaces() {
        let lines = wrap(&Line::plain("the quick brown fox jumps"), 10);
        assert_eq!(texts(&lines), ["the quick", "brown fox", "jumps"]);
    }

    #[test]
    fn wrap_keeps_styles_across_rows() {
        let line = Line::plain("aaa ").with("bbb ccc", Style::new().bold());
        let lines = wrap(&line, 7);
        assert_eq!(texts(&lines), ["aaa bbb", "ccc"]);
        assert_eq!(lines[0].spans[1].style, Style::new().bold());
        assert_eq!(lines[1].spans[0].style, Style::new().bold());
    }

    #[test]
    fn wrap_breaks_a_word_longer_than_the_row() {
        let lines = wrap(&Line::plain("ab abcdefghij"), 5);
        assert_eq!(texts(&lines), ["ab ab", "cdefg", "hij"]);
    }

    #[test]
    fn wrap_never_splits_a_wide_character() {
        let lines = wrap(&Line::plain("日本語"), 3);
        assert_eq!(texts(&lines), ["日", "本", "語"]);
        let lines = wrap(&Line::plain("a日本"), 4);
        assert_eq!(texts(&lines), ["a日", "本"]);
    }

    #[test]
    fn a_character_too_wide_for_any_row_becomes_an_ellipsis() {
        let lines = wrap(&Line::plain("日x"), 1);
        assert_eq!(texts(&lines), [ELLIPSIS, "x"]);
    }

    #[test]
    fn wrap_at_width_zero_returns_one_empty_line() {
        assert_eq!(wrap(&Line::plain("text"), 0), vec![Line::new()]);
        assert_eq!(wrap_hard(&Line::plain("text"), 0), vec![Line::new()]);
    }

    #[test]
    fn wrap_of_an_empty_line_is_one_empty_line() {
        assert_eq!(wrap(&Line::new(), 10), vec![Line::new()]);
        assert_eq!(texts(&wrap(&Line::plain("   "), 10)), [""]);
    }

    #[test]
    fn wrap_keeps_leading_spaces() {
        let lines = wrap(&Line::plain("  indented text"), 20);
        assert_eq!(texts(&lines), ["  indented text"]);
    }

    #[test]
    fn wrap_does_not_break_at_a_no_break_space() {
        let lines = wrap(&Line::plain("a 10\u{a0}km"), 5);
        assert_eq!(texts(&lines), ["a", "10\u{a0}km"]);
    }

    #[test]
    fn wrap_indented_hangs_rows_under_the_first() {
        let lines = wrap_indented(
            &Line::plain("one two three four"),
            10,
            &Line::plain("• "),
            &Line::plain("  "),
        );
        assert_eq!(texts(&lines), ["• one two", "  three", "  four"]);
    }

    #[test]
    fn a_prefix_without_room_for_text_is_left_out() {
        let lines = wrap_indented(
            &Line::plain("ab"),
            2,
            &Line::plain("> "),
            &Line::plain("> "),
        );
        assert_eq!(texts(&lines), ["ab"]);
    }

    #[test]
    fn wrap_hard_keeps_every_space() {
        let lines = wrap_hard(&Line::plain("  a  b  c"), 4);
        assert_eq!(texts(&lines), ["  a ", " b  ", "c"]);
    }

    #[test]
    fn no_wrapped_row_is_wider_than_the_width() {
        let line = Line::plain("Merhaba dünya, 日本語のテキスト 👨‍👩‍👧 e\u{301}te ")
            .with("supercalifragilistic", Style::new().bold())
            .with(" ığüşöç ÇĞİÖŞÜ 😀😀 x", Style::new());
        for width in 0..=60 {
            for hard in [false, true] {
                for row in wrap_prefixed(&line, width, &Line::plain("• "), &Line::plain("  "), hard)
                {
                    assert!(row.width() <= width, "width {width}: {:?}", row.text());
                }
            }
        }
    }

    #[test]
    fn wrapping_loses_no_text() {
        let text = "alpha beta gamma delta epsilon";
        let joined: String = texts(&wrap(&Line::plain(text), 7)).join(" ");
        assert_eq!(joined, text);
        let joined: String = texts(&wrap_hard(&Line::plain(text), 7)).concat();
        assert_eq!(joined, text);
    }

    #[test]
    fn truncate_leaves_a_fitting_line_alone() {
        let line = Line::plain("short");
        assert_eq!(truncate(&line, 5), line);
    }

    #[test]
    fn truncate_ends_with_an_ellipsis() {
        let line = Line::plain("abc").with("defgh", Style::new().bold());
        let cut = truncate(&line, 5);
        assert_eq!(cut.text(), "abcd…");
        assert_eq!(cut.width(), 5);
        assert_eq!(cut.spans.last().map(|s| s.style), Some(Style::new().bold()));
    }

    #[test]
    fn truncate_does_not_split_a_wide_character() {
        assert_eq!(truncate(&Line::plain("日本語"), 4).text(), "日…");
        assert_eq!(truncate(&Line::plain("日本語"), 1).text(), "…");
        assert_eq!(truncate(&Line::plain("日本語"), 0).text(), "");
    }

    #[test]
    fn fit_pads_or_cuts_to_the_exact_width() {
        assert_eq!(fit(&Line::plain("ab"), 4).text(), "ab  ");
        assert_eq!(fit(&Line::plain("abcdef"), 4).text(), "abc…");
        assert_eq!(fit(&Line::plain("ğü"), 3).width(), 3);
    }

    #[test]
    fn align_right_pads_on_the_left() {
        assert_eq!(align_right(&Line::plain("ab"), 5).text(), "   ab");
        assert_eq!(align_right(&Line::plain("abcdef"), 3).text(), "ab…");
    }

    #[test]
    fn spread_puts_parts_at_both_edges() {
        let bar = spread(&Line::plain("left"), &Line::plain("right"), 12);
        assert_eq!(bar.text(), "left   right");
        assert_eq!(spread(&Line::new(), &Line::plain("r"), 3).text(), "  r");
    }

    #[test]
    fn spread_drops_the_right_part_when_space_is_short() {
        let bar = spread(&Line::plain("left"), &Line::plain("right"), 9);
        assert_eq!(bar.text(), "left     ");
        let bar = spread(&Line::plain("a long left part"), &Line::plain("r"), 6);
        assert_eq!(bar.text(), "a lon…");
    }
}

//! Markdown to styled lines.
//!
//! [`render`] turns the Markdown a model writes into [`Line`]s for a given
//! width: paragraphs and headings wrapped at words, lists with hanging
//! indents, block quotes behind a bar, code blocks indented and in the code
//! colour, and tables as a grid when they fit.
//!
//! A reply arrives a little at a time, so the text is often cut off: a code
//! fence not yet closed, a `**` without its partner, half a list. The parser
//! (pulldown-cmark, a CommonMark parser) treats such text the way it would
//! treat a finished document that ended there: an open fence is a code block
//! running to the end, a lone `**` is literal text. Rendering never panics,
//! and a block followed by a blank line renders the same however much text
//! comes after it, so finished blocks can be printed for good while the rest
//! is still arriving. (Markdown does not allow more than that: a line of
//! `---` under a paragraph turns it into a heading, and a blank line inside a
//! list changes how the whole list is spaced.)

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::style::{Color, Line, Span, Style, display_width, truncate, wrap_prefixed};

/// The bullet for each level of nesting, repeating after the last.
const BULLETS: [&str; 3] = ["•", "◦", "▪"];
/// The bar in front of quoted text.
const QUOTE_BAR: &str = "│ ";
/// The indent in front of every line of a code block.
const CODE_INDENT: &str = "  ";
/// The character a horizontal rule is drawn with.
const RULE: &str = "─";
/// Between table columns, and where the header rule crosses a column gap.
const COLUMN_GAP: &str = " │ ";
const RULE_CROSSING: &str = "─┼─";

const MUTED: Style = Style::new().fg(Color::Muted);
const CODE: Style = Style::new().fg(Color::Info);
const MARKER: Style = Style::new().fg(Color::Accent);
const LINK: Style = Style::new().fg(Color::Info).underline();
const BOLD: Style = Style::new().bold();

/// Renders Markdown as lines at most `width` columns wide.
///
/// Code blocks are not word-wrapped: a line longer than the width is broken
/// between characters, every space kept, and continues on the next line at
/// the same indent. Nothing is cut off. A table that does not fit as a grid
/// is shown as one `header: value` line per cell instead, one record after
/// another.
///
/// At width 0 the result is empty.
pub fn render(text: &str, width: usize) -> Vec<Line> {
    render_unchecked(text, width)
        .into_iter()
        .map(|line| {
            // The renderer keeps to the width by construction and the tests
            // check that it does; this only guards the terminal if it ever
            // slips.
            if line.width() > width {
                truncate(&line, width)
            } else {
                line
            }
        })
        .collect()
}

/// [`render`] without the final width guard, so tests see the renderer's own
/// output.
fn render_unchecked(text: &str, width: usize) -> Vec<Line> {
    if width == 0 {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut renderer = Renderer::new(width);
    for event in Parser::new_ext(text, options) {
        renderer.event(event);
    }
    renderer.finish()
}

/// A block that holds other blocks and puts something in front of each of
/// their lines.
enum Container {
    Quote,
    /// A list item: its marker goes in front of the first line, and as many
    /// spaces in front of the others.
    Item {
        marker: String,
        used: bool,
    },
}

/// A code block or HTML block being collected.
struct Preformatted {
    text: String,
    label: Option<String>,
    style: Style,
}

/// A table being collected.
struct Table {
    alignments: Vec<Alignment>,
    header: Vec<Line>,
    rows: Vec<Vec<Line>>,
    row: Vec<Line>,
}

struct Renderer {
    width: usize,
    out: Vec<Line>,
    containers: Vec<Container>,
    /// The open lists, innermost last: the next number of an ordered list,
    /// or `None` for a bullet list.
    lists: Vec<Option<u64>>,
    /// Inline text of the current paragraph, heading, list item or table
    /// cell.
    inline: Line,
    /// The style the current block starts from (a heading's).
    base: Style,
    /// Styles of the open inline markup, innermost last.
    styles: Vec<Style>,
    /// Open links: the target and where the link text starts in `inline`.
    links: Vec<(String, usize)>,
    preformatted: Option<Preformatted>,
    table: Option<Table>,
    /// A block has ended, so the next block starts after a blank line.
    blank_pending: bool,
}

impl Renderer {
    fn new(width: usize) -> Self {
        Renderer {
            width,
            out: Vec::new(),
            containers: Vec::new(),
            lists: Vec::new(),
            inline: Line::new(),
            base: Style::new(),
            styles: Vec::new(),
            links: Vec::new(),
            preformatted: None,
            table: None,
            blank_pending: false,
        }
    }

    fn finish(mut self) -> Vec<Line> {
        self.flush_inline();
        if let Some(block) = self.preformatted.take() {
            self.preformatted(block);
        }
        self.out
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) | Event::Html(text) => self.text(&text),
            Event::InlineMath(text) | Event::DisplayMath(text) => self.text(&text),
            Event::Code(code) => self.push_inline(&code, self.style().patch(CODE)),
            Event::InlineHtml(html) => self.push_inline(&html, self.style().patch(MUTED)),
            Event::FootnoteReference(name) => self.push_inline(&format!("[^{name}]"), MUTED),
            Event::SoftBreak => self.push_inline(" ", self.style()),
            Event::HardBreak if self.table.is_some() => self.push_inline(" ", self.style()),
            Event::HardBreak => self.flush_inline(),
            Event::Rule => self.rule(),
            Event::TaskListMarker(done) => {
                self.push_inline(if done { "[x] " } else { "[ ] " }, MUTED);
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.open_block(),
            Tag::Heading { level, .. } => {
                self.open_block();
                self.base = heading_style(level);
            }
            Tag::BlockQuote(_) => {
                self.open_block();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.open_block();
                let label = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().map(str::to_owned)
                    }
                    CodeBlockKind::Indented => None,
                };
                self.preformatted = Some(Preformatted {
                    text: String::new(),
                    label,
                    style: CODE,
                });
            }
            Tag::HtmlBlock => {
                self.open_block();
                self.preformatted = Some(Preformatted {
                    text: String::new(),
                    label: None,
                    style: MUTED,
                });
            }
            Tag::List(start) => {
                self.open_block();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush_inline();
                let marker = self.next_marker();
                self.containers.push(Container::Item {
                    marker,
                    used: false,
                });
            }
            Tag::Table(alignments) => {
                self.open_block();
                self.table = Some(Table {
                    alignments,
                    header: Vec::new(),
                    rows: Vec::new(),
                    row: Vec::new(),
                });
            }
            Tag::TableCell => self.inline = Line::new(),
            Tag::Emphasis => self.styles.push(Style::new().italic()),
            Tag::Strong => self.styles.push(BOLD),
            Tag::Strikethrough => self.styles.push(Style::new().strikethrough()),
            Tag::Link { dest_url, .. } => {
                self.links
                    .push((dest_url.to_string(), self.inline.spans.len()));
                self.styles.push(LINK);
            }
            Tag::Image { dest_url, .. } => {
                self.links
                    .push((dest_url.to_string(), self.inline.spans.len()));
                self.styles.push(Style::new().italic());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline();
                self.blank_pending = true;
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.base = Style::new();
                self.blank_pending = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.containers.pop();
                self.blank_pending = true;
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                if let Some(block) = self.preformatted.take() {
                    self.preformatted(block);
                }
                self.blank_pending = true;
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.lists.pop();
                self.blank_pending = true;
            }
            TagEnd::Item => {
                self.flush_inline();
                if let Some(Container::Item { used: false, .. }) = self.containers.last() {
                    // An empty item, as while a list is being typed: show
                    // its marker anyway.
                    self.emit(&Line::new(), false);
                }
                self.containers.pop();
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(table);
                }
                self.blank_pending = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, start)) = self.links.pop() {
                    self.link_target(&url, start);
                }
            }
            _ => {}
        }
    }

    /// The style for inline text at this point.
    fn style(&self) -> Style {
        self.styles
            .iter()
            .fold(self.base, |style, over| style.patch(*over))
    }

    fn text(&mut self, text: &str) {
        match &mut self.preformatted {
            Some(block) => block.text.push_str(text),
            None => self.push_inline(text, self.style()),
        }
    }

    fn push_inline(&mut self, text: &str, style: Style) {
        self.inline.push(Span::styled(text, style));
    }

    /// After a link's text: its target, muted, unless the text already says
    /// it.
    fn link_target(&mut self, url: &str, start: usize) {
        let spans = self.inline.spans.get(start..).unwrap_or_default();
        let text: String = spans.iter().map(|span| span.text.as_str()).collect();
        let shown = text == url || url.strip_prefix("mailto:") == Some(text.as_str());
        if !url.is_empty() && !shown {
            self.push_inline(&format!(" ({url})"), MUTED);
        }
    }

    /// Starts a block: finishes inline text before it and puts a blank line
    /// after the block before.
    fn open_block(&mut self) {
        self.flush_inline();
        if self.blank_pending && !self.out.is_empty() {
            let bars = self.bars();
            let blank = wrap_prefixed(&Line::new(), self.width, &bars, &bars, false);
            self.out.extend(blank);
        }
        self.blank_pending = false;
    }

    /// Wraps and emits the inline text collected so far.
    fn flush_inline(&mut self) {
        if self.table.is_some() || self.inline.is_empty() {
            return;
        }
        let line = std::mem::take(&mut self.inline);
        self.emit(&line, false);
    }

    /// Emits one line of content, wrapped, behind the containers' prefixes.
    fn emit(&mut self, line: &Line, hard: bool) {
        let (first, rest) = self.prefixes();
        let wrapped = wrap_prefixed(line, self.width, &first, &rest, hard);
        self.out.extend(wrapped);
        self.blank_pending = false;
    }

    /// The prefixes for the next line of content and for the lines after it.
    /// An item's marker is used once, on the first line of the item.
    fn prefixes(&mut self) -> (Line, Line) {
        let mut first = Line::new();
        let mut rest = Line::new();
        for container in &mut self.containers {
            match container {
                Container::Quote => {
                    first.push(Span::styled(QUOTE_BAR, MUTED));
                    rest.push(Span::styled(QUOTE_BAR, MUTED));
                }
                Container::Item { marker, used } => {
                    let indent = " ".repeat(display_width(marker));
                    if *used {
                        first.push(Span::plain(&indent));
                    } else {
                        first.push(Span::styled(marker.as_str(), MARKER));
                        *used = true;
                    }
                    rest.push(Span::plain(indent));
                }
            }
        }
        (first, rest)
    }

    /// The prefix of a blank line: quote bars only, no trailing spaces.
    fn bars(&self) -> Line {
        let mut line = Line::new();
        for container in &self.containers {
            match container {
                Container::Quote => line.push(Span::styled(QUOTE_BAR, MUTED)),
                Container::Item { marker, .. } => {
                    line.push(Span::plain(" ".repeat(display_width(marker))));
                }
            }
        }
        trim_end(&mut line);
        line
    }

    fn next_marker(&mut self) -> String {
        let depth = self.lists.len().saturating_sub(1);
        match self.lists.last_mut() {
            Some(Some(number)) => {
                let marker = format!("{number}. ");
                *number = number.saturating_add(1);
                marker
            }
            _ => format!("{} ", BULLETS[depth % BULLETS.len()]),
        }
    }

    fn rule(&mut self) {
        self.open_block();
        let (first, _) = self.prefixes();
        let mut line = if first.width() < self.width {
            first
        } else {
            Line::new()
        };
        let length = self.width - line.width();
        line.push(Span::styled(RULE.repeat(length), MUTED));
        self.out.push(line);
        self.blank_pending = true;
    }

    /// Emits a code or HTML block: the language label, then each line broken
    /// between characters if it is too long.
    fn preformatted(&mut self, block: Preformatted) {
        let (first, rest) = self.prefixes();
        let mut first = first.with(CODE_INDENT, Style::new());
        let rest = rest.with(CODE_INDENT, Style::new());
        if let Some(label) = &block.label {
            let line = Line::styled(label, MUTED.italic());
            self.out
                .extend(wrap_prefixed(&line, self.width, &first, &rest, true));
            first = rest.clone();
        }
        if !block.text.is_empty() {
            let body = block.text.strip_suffix('\n').unwrap_or(&block.text);
            for code in body.split('\n') {
                let code = code.strip_suffix('\r').unwrap_or(code);
                let line = Line::styled(code, block.style);
                self.out
                    .extend(wrap_prefixed(&line, self.width, &first, &rest, true));
                first = rest.clone();
            }
        }
        self.blank_pending = false;
    }

    fn table(&mut self, table: Table) {
        let (first, rest) = self.prefixes();
        let columns = table
            .rows
            .iter()
            .map(Vec::len)
            .chain([table.header.len()])
            .max()
            .unwrap_or(0);
        if columns == 0 {
            return;
        }
        let mut widths = vec![1; columns];
        for row in table.rows.iter().chain([&table.header]) {
            for (column, cell) in row.iter().enumerate() {
                if let Some(width) = widths.get_mut(column) {
                    *width = (*width).max(cell.width());
                }
            }
        }
        let grid_width = widths.iter().sum::<usize>() + display_width(COLUMN_GAP) * (columns - 1);
        let prefix_width = first.width().max(rest.width());
        if prefix_width + grid_width <= self.width {
            self.grid(&table, &widths, first, rest);
        } else {
            self.records(&table, first, rest);
        }
        self.blank_pending = false;
    }

    /// A table as a grid: header, rule, rows, columns aligned.
    fn grid(&mut self, table: &Table, widths: &[usize], first: Line, rest: Line) {
        let mut lines = vec![grid_row(&table.header, widths, &table.alignments, BOLD)];
        let rule: Vec<String> = widths.iter().map(|width| RULE.repeat(*width)).collect();
        lines.push(Line::styled(rule.join(RULE_CROSSING), MUTED));
        for row in &table.rows {
            lines.push(grid_row(row, widths, &table.alignments, Style::new()));
        }
        for (index, line) in lines.into_iter().enumerate() {
            let mut out = if index == 0 {
                first.clone()
            } else {
                rest.clone()
            };
            out.append(line);
            trim_end(&mut out);
            self.out.push(out);
        }
    }

    /// A table too wide for a grid: each row as `header: value` lines, with a
    /// blank line between rows.
    fn records(&mut self, table: &Table, first: Line, rest: Line) {
        let mut first = first;
        let bars = self.bars();
        if table.rows.is_empty() {
            // Only the header has arrived so far.
            let mut line = Line::new();
            for (column, cell) in table.header.iter().enumerate() {
                if column > 0 {
                    line.push(Span::styled(COLUMN_GAP, MUTED));
                }
                line.append(restyle(cell, BOLD));
            }
            self.out
                .extend(wrap_prefixed(&line, self.width, &first, &rest, false));
            return;
        }
        for (index, row) in table.rows.iter().enumerate() {
            if index > 0 {
                self.out
                    .extend(wrap_prefixed(&Line::new(), self.width, &bars, &bars, false));
            }
            for (column, cell) in row.iter().enumerate() {
                let mut line = Line::new();
                if let Some(header) = table.header.get(column).filter(|h| !h.is_empty()) {
                    line.append(restyle(header, BOLD));
                    line.push(Span::styled(": ", MUTED));
                }
                line.append(cell.clone());
                self.out
                    .extend(wrap_prefixed(&line, self.width, &first, &rest, false));
                first = rest.clone();
            }
        }
    }
}

fn heading_style(level: HeadingLevel) -> Style {
    match level {
        HeadingLevel::H1 => Style::new().fg(Color::Accent).bold(),
        HeadingLevel::H2 => BOLD,
        _ => BOLD.italic(),
    }
}

/// One table row padded to the column widths, cells styled with `over`.
fn grid_row(cells: &[Line], widths: &[usize], alignments: &[Alignment], over: Style) -> Line {
    let mut line = Line::new();
    for (column, width) in widths.iter().enumerate() {
        if column > 0 {
            line.push(Span::styled(COLUMN_GAP, MUTED));
        }
        let cell = cells
            .get(column)
            .map(|cell| restyle(cell, over))
            .unwrap_or_default();
        let pad = width.saturating_sub(cell.width());
        let (left, right) = match alignments.get(column) {
            Some(Alignment::Right) => (pad, 0),
            Some(Alignment::Center) => (pad / 2, pad - pad / 2),
            _ => (0, pad),
        };
        line.push(Span::plain(" ".repeat(left)));
        line.append(cell);
        line.push(Span::plain(" ".repeat(right)));
    }
    line
}

/// A copy of `line` with `over` laid on every span's style.
fn restyle(line: &Line, over: Style) -> Line {
    let mut out = line.clone();
    for span in &mut out.spans {
        span.style = span.style.patch(over);
    }
    out
}

/// Removes trailing spaces from a line.
fn trim_end(line: &mut Line) {
    while let Some(last) = line.spans.last_mut() {
        let kept = last.text.trim_end_matches(' ').len();
        last.text.truncate(kept);
        if !last.text.is_empty() {
            break;
        }
        line.spans.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(Line::text).collect()
    }

    fn shown(text: &str, width: usize) -> Vec<String> {
        texts(&render(text, width))
    }

    /// The style of the first span whose text contains `needle`.
    fn style_of(lines: &[Line], needle: &str) -> Option<Style> {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.text.contains(needle))
            .map(|span| span.style)
    }

    #[test]
    fn paragraphs_wrap_and_are_separated_by_one_blank_line() {
        assert_eq!(shown("one two three", 7), ["one two", "three"]);
        assert_eq!(shown("a\n\nb", 10), ["a", "", "b"]);
        assert_eq!(shown("soft\nbreak", 20), ["soft break"]);
        assert_eq!(shown("hard  \nbreak", 20), ["hard", "break"]);
    }

    #[test]
    fn headings_are_styled_without_their_markers() {
        let lines = render("# Title\n\ntext\n\n## Sub\n\n### Small", 20);
        assert_eq!(texts(&lines), ["Title", "", "text", "", "Sub", "", "Small"]);
        assert_eq!(
            style_of(&lines, "Title"),
            Some(Style::new().fg(Color::Accent).bold())
        );
        assert_eq!(style_of(&lines, "Sub"), Some(BOLD));
        assert_eq!(style_of(&lines, "Small"), Some(BOLD.italic()));
    }

    #[test]
    fn inline_markup_becomes_styles() {
        let lines = render("**b** *i* `c` ~~s~~ ***bi***", 40);
        assert_eq!(texts(&lines), ["b i c s bi"]);
        assert_eq!(style_of(&lines, "b"), Some(BOLD));
        assert_eq!(style_of(&lines, "i"), Some(Style::new().italic()));
        assert_eq!(style_of(&lines, "c"), Some(CODE));
        assert_eq!(style_of(&lines, "s"), Some(Style::new().strikethrough()));
        assert_eq!(style_of(&lines, "bi"), Some(BOLD.italic()));
    }

    #[test]
    fn code_blocks_show_the_language_and_keep_their_spacing() {
        let lines = render("```rust\nfn main() {\n\tlet x  =  1;\n}\n```", 40);
        assert_eq!(
            texts(&lines),
            ["  rust", "  fn main() {", "      let x  =  1;", "  }"]
        );
        assert_eq!(style_of(&lines, "fn main"), Some(CODE));
        assert_eq!(style_of(&lines, "rust"), Some(MUTED.italic()));
    }

    #[test]
    fn long_code_lines_break_between_characters() {
        assert_eq!(
            shown("```\nabcdefghij klmnop\n```", 10),
            ["  abcdefgh", "  ij klmno", "  p"]
        );
    }

    #[test]
    fn indented_code_has_no_label() {
        assert_eq!(
            shown("text\n\n    code here", 20),
            ["text", "", "  code here"]
        );
    }

    #[test]
    fn bullet_lists_nest_with_their_own_bullets() {
        assert_eq!(
            shown("- one\n- two\n  - nested\n    - deeper\n- three", 40),
            ["• one", "• two", "  ◦ nested", "    ▪ deeper", "• three"]
        );
    }

    #[test]
    fn ordered_lists_count_from_their_start() {
        assert_eq!(shown("3. a\n4. b\n5. c", 20), ["3. a", "4. b", "5. c"]);
    }

    #[test]
    fn list_items_wrap_with_a_hanging_indent() {
        assert_eq!(
            shown("- one two three four", 10),
            ["• one two", "  three", "  four"]
        );
        assert_eq!(
            shown("10. one two three", 10),
            ["10. one", "    two", "    three"]
        );
    }

    #[test]
    fn loose_lists_keep_blank_lines_between_items() {
        assert_eq!(shown("- a\n\n- b", 10), ["• a", "", "• b"]);
    }

    #[test]
    fn a_paragraph_after_a_list_is_separated() {
        assert_eq!(shown("- a\n- b\n\nafter", 10), ["• a", "• b", "", "after"]);
    }

    #[test]
    fn task_list_items_show_their_state() {
        assert_eq!(
            shown("- [x] done\n- [ ] todo", 20),
            ["• [x] done", "• [ ] todo"]
        );
    }

    #[test]
    fn block_quotes_have_a_bar_on_every_line() {
        assert_eq!(shown("> one two three", 9), ["│ one two", "│ three"]);
        assert_eq!(shown("> a\n>\n> b", 10), ["│ a", "│", "│ b"]);
        assert_eq!(shown("> - x\n> - y", 10), ["│ • x", "│ • y"]);
    }

    #[test]
    fn rules_span_the_width() {
        assert_eq!(shown("a\n\n---\n\nb", 5), ["a", "", "─────", "", "b"]);
        assert_eq!(shown("> ***", 4), ["│ ──"]);
    }

    #[test]
    fn links_show_their_target_muted() {
        let lines = render("see [docs](https://x.y) now", 40);
        assert_eq!(texts(&lines), ["see docs (https://x.y) now"]);
        assert_eq!(style_of(&lines, "docs"), Some(LINK));
        assert_eq!(style_of(&lines, "(https"), Some(MUTED));
        assert_eq!(shown("<https://x.y>", 40), ["https://x.y"]);
        assert_eq!(shown("<me@x.y>", 40), ["me@x.y"]);
    }

    #[test]
    fn tables_that_fit_are_drawn_as_a_grid() {
        let lines = render("| a | bb |\n|---|---:|\n| 1 | 2 |\n| ğüş | 3 |", 40);
        assert_eq!(
            texts(&lines),
            ["a   │ bb", "────┼───", "1   │  2", "ğüş │  3"]
        );
        assert_eq!(style_of(&lines, "a"), Some(BOLD));
    }

    #[test]
    fn tables_too_wide_become_records() {
        let text = "| name | value |\n|---|---|\n| x | a long value here |\n| y | z |";
        assert_eq!(
            shown(text, 15),
            [
                "name: x",
                "value: a long",
                "value here",
                "",
                "name: y",
                "value: z"
            ]
        );
    }

    #[test]
    fn a_table_with_only_its_header_still_renders() {
        assert_eq!(shown("| a | b |\n|---|---|", 20), ["a │ b", "──┼──"]);
        assert_eq!(shown("| alpha | beta |\n|---|---|", 8), ["alpha │", "beta"]);
    }

    #[test]
    fn control_characters_in_the_text_never_reach_the_terminal() {
        let lines = render("bad \x1b[2J text\x07\n\n```\n\x1b]0;title\x07\n```", 40);
        for line in &lines {
            assert!(!line.to_ansi(false).chars().any(char::is_control));
        }
    }

    #[test]
    fn width_zero_and_empty_text_render_nothing() {
        assert!(render("text", 0).is_empty());
        assert!(render("", 40).is_empty());
    }

    #[test]
    fn unfinished_markup_renders_sensibly() {
        assert_eq!(shown("**bold", 20), ["**bold"]);
        assert_eq!(shown("some `code", 20), ["some `code"]);
        assert_eq!(
            shown("text\n\n```py\nprint(1)", 20),
            ["text", "", "  py", "  print(1)"]
        );
        assert_eq!(shown("```", 20), Vec::<String>::new());
        assert_eq!(shown("- one\n- ", 20), ["• one", "• "]);
        assert_eq!(shown("[link](http://exa", 40), ["[link](http://exa"]);
    }

    #[test]
    fn a_finished_block_renders_the_same_whatever_follows() {
        let full = "# Title\n\nFirst paragraph with **bold**.\n\n```rust\nlet x = 1;\n```\n\n- a\n- b\n\nLast words here.";
        let complete = render(full, 30);
        for (index, _) in full.match_indices("\n\n") {
            let prefix = &full[..index + 2];
            let partial = render(prefix, 30);
            assert!(
                complete.starts_with(&partial),
                "prefix {prefix:?} gave {:?}",
                texts(&partial)
            );
        }
    }

    #[test]
    fn every_prefix_of_a_reply_renders_without_panicking() {
        let reply = "## Plan\n\n1. Read `main.rs`\n2. Fix **the bug** in\n   ```rust\n   fn x() {}\n   ```\n> note: *careful*\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        for (index, _) in reply.char_indices() {
            for line in render_unchecked(&reply[..index], 24) {
                assert!(line.width() <= 24);
            }
        }
    }

    #[test]
    fn no_line_is_ever_wider_than_the_width() {
        let samples = [
            "# A heading that is fairly long, with `code` and **bold** words\n\nPlain paragraph text that goes on and on, with a link to [the docs](https://example.com/a/very/long/path/that/never/ends) and an image ![alt text](img.png).",
            "- item one with words\n- item two\n  - nested item with some text\n    1. ordered deep item\n    2. another one here\n- [x] task done\n\n> quoted text\n> > nested quote with words\n> - list in a quote",
            "```python\ndef very_long_function_name(argument_one, argument_two):\n\treturn argument_one + argument_two  # trailing comment\n```\n\n---\n\nAfter the rule.",
            "| Column | Another column | Third |\n|:---|:---:|---:|\n| short | a much longer cell value | 3 |\n| 日本語 | 👨‍👩‍👧 emoji | ğüşıöç |",
            "Türkçe metin: ğüşıöç ĞÜŞİÖÇ, 日本語のテキストもある 👍🏽 e\u{301}\u{301} and a verylongwordwithoutanyspacesatallthatmustbebroken.\n\n<div>html block</div>",
            "1. one\n\n   para in item\n\n   ```\n   code in item\n   ```\n2. two\n\n> ```\n> quoted code\n> ```",
        ];
        for sample in samples {
            for width in 1..=120 {
                for line in render_unchecked(sample, width) {
                    assert!(
                        line.width() <= width,
                        "width {width}: {:?} in {sample:?}",
                        line.text()
                    );
                }
            }
        }
    }
}

//! Painting frames inline: committed lines into the scrollback, the live area
//! redrawn at the bottom.

use std::fmt::Write as _;
use std::io::{self, Write};

use unicode_segmentation::UnicodeSegmentation;

use crate::frame::Frame;
use crate::style::{self, Line, Span};

/// Begins a synchronized update: the terminal shows nothing of what follows
/// until [`SYNC_END`], so a repaint never flickers. Terminals that do not know
/// the mode ignore it.
const SYNC_BEGIN: &str = "\x1b[?2026h";
/// Ends a synchronized update.
const SYNC_END: &str = "\x1b[?2026l";
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
/// Erases from the cursor to the end of the screen.
const ERASE_BELOW: &str = "\x1b[J";
/// Moves the cursor to the top-left corner and erases the visible screen.
const CLEAR_SCREEN: &str = "\x1b[H\x1b[2J";
/// Resets all text attributes.
const RESET_STYLE: &str = "\x1b[0m";

/// Paints [`Frame`]s inline, in the terminal's normal screen.
///
/// The painter owns the rows from the top of the live area down. A frame's
/// `commit` lines are printed there once and then scroll away with the rest
/// of the terminal's output; its `live` lines are drawn below them and erased
/// again by the next frame. Each paint is sent with a single write inside a
/// synchronized update, with the cursor hidden while it draws.
///
/// The painter only knows where the live area is by counting rows, so nothing
/// else may write to the terminal while it paints; to let something else
/// write, [`clear`](Self::clear) first and paint again afterwards.
///
/// # Lines
///
/// A line wider than the width it is painted at is cut down with
/// [`style::truncate`]; the terminal is never left to wrap a line itself,
/// which would throw the row count off. Trailing spaces that would show
/// nothing are not written, since the row is blank already.
///
/// A line that fills the row exactly needs care: after its last column some
/// terminals move the cursor to the next row at once and others wait for the
/// next character (the "pending wrap"), so a newline after it would leave an
/// empty row on some of them (the Windows console among them). Such a line is
/// written without its first character, which leaves the cursor short of the
/// last column; then the row is shifted right with "insert characters"
/// (`CSI n @`) and the first character is written into the gap. The cursor
/// never reaches the last column, so every terminal agrees on where it is.
///
/// # Height
///
/// At most `height - 1` live lines are drawn, the bottom ones: rows that
/// scroll off the top of the screen could never be erased again. If the
/// cursor's row is among the lines cut off, the cursor is hidden.
///
/// # Resizing
///
/// When the width changes, the terminal may have rewrapped the live area
/// already: Windows Terminal, the Windows console, VTE, kitty, iTerm2 and
/// Alacritty reflow their contents, xterm cuts it. The painter assumes
/// reflow: it works out how many rows the old live lines take at the new
/// width (the rows we wrote are never soft-wrapped, so each old line reflows
/// on its own), climbs that far from the cursor and erases everything below.
/// On a terminal that cuts instead of reflowing this climbs too far when the
/// width shrinks: no stale rows are left, but committed rows just above the
/// live area are erased from the screen. Should a terminal reflow
/// differently and leave something behind, [`refresh`](Self::refresh) clears
/// the whole visible screen.
///
/// A change of height alone needs nothing special: the live area is at the
/// bottom and the terminal keeps the cursor's row on screen. If a shrinking
/// screen pushed the top of the live area into the scrollback, that part
/// stays there.
pub struct Painter<W: Write> {
    out: W,
    colors: bool,
    /// The live lines on screen now, as written: cut to the width and with
    /// the invisible trailing spaces dropped.
    shown: Vec<Line>,
    /// Where the cursor is now: the row within the live area and the column.
    at: (usize, usize),
    /// The width and height of the last paint, or `None` if nothing has been
    /// painted since the painter was made or cleared.
    size: Option<(u16, u16)>,
    /// The last frame's live lines and cursor (with nothing to commit), to
    /// skip an unchanged repaint.
    last: Option<Frame>,
}

impl<W: Write> Painter<W> {
    /// A painter that writes to `out` (stdout in real use), in colour if
    /// `colors` is set. It starts at the cursor's current position, which
    /// should be the start of an empty row.
    pub fn new(out: W, colors: bool) -> Self {
        Painter {
            out,
            colors,
            shown: Vec::new(),
            at: (0, 0),
            size: None,
            last: None,
        }
    }

    /// Paints `frame` on a terminal of `width` columns and `height` rows.
    ///
    /// The previous live area is erased, `frame.commit` is printed into the
    /// scrollback in order (any number of lines, even more than fit on the
    /// screen), and `frame.live` is drawn below it. The cursor goes to
    /// `frame.cursor` and is shown, or is hidden if that is `None`. A frame
    /// with nothing to commit and the same live area, cursor and size as the
    /// last one is not painted again.
    pub fn paint(&mut self, frame: &Frame, width: u16, height: u16) -> io::Result<()> {
        let unchanged = frame.commit.is_empty()
            && self.size == Some((width, height))
            && self
                .last
                .as_ref()
                .is_some_and(|last| last.live == frame.live && last.cursor == frame.cursor);
        if unchanged {
            return Ok(());
        }
        self.draw(frame, width, height, false)
    }

    /// Clears the whole visible screen and paints `frame` from its top-left
    /// corner, as Ctrl+L does in a shell.
    ///
    /// Committed lines that were still on the screen leave it; whether they
    /// stay in the scrollback depends on the terminal (most keep them).
    pub fn refresh(&mut self, frame: &Frame, width: u16, height: u16) -> io::Result<()> {
        self.draw(frame, width, height, true)
    }

    /// Erases the live area and leaves the cursor, visible, at the start of
    /// the row where the area began.
    ///
    /// Use it before something else writes to the terminal, such as a
    /// suspended interface's sign-in prompt. The next [`paint`](Self::paint)
    /// starts a new live area wherever the cursor is then; that should be the
    /// start of an empty row.
    pub fn clear(&mut self) -> io::Result<()> {
        let mut buf = String::new();
        buf.push_str(SYNC_BEGIN);
        self.climb_to_top(&mut buf, None);
        buf.push_str(ERASE_BELOW);
        buf.push_str(RESET_STYLE);
        buf.push_str(SHOW_CURSOR);
        buf.push_str(SYNC_END);
        self.send(&buf)?;
        self.shown.clear();
        self.at = (0, 0);
        self.size = None;
        self.last = None;
        Ok(())
    }

    /// Ends painting: erases the live area and leaves the cursor visible at
    /// the start of an empty row, with all text attributes reset.
    ///
    /// The live area holds the interface itself (the input box, the status
    /// bar), which has no place in the scrollback once the program ends. To
    /// keep anything, commit it with a last [`paint`](Self::paint) first.
    pub fn finish(&mut self) -> io::Result<()> {
        self.clear()
    }

    /// Whether lines are painted in colour.
    pub fn colors(&self) -> bool {
        self.colors
    }

    /// The writer the painter paints to.
    pub fn get_ref(&self) -> &W {
        &self.out
    }

    /// The writer the painter paints to, mutably. Writing to it directly
    /// throws the painter's row count off; tests use it to collect output.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }

    /// The writer, giving up the painter.
    pub fn into_inner(self) -> W {
        self.out
    }

    /// Erases the old live area and paints `frame`, after clearing the
    /// visible screen first if `clear_screen` is set.
    fn draw(
        &mut self,
        frame: &Frame,
        width: u16,
        height: u16,
        clear_screen: bool,
    ) -> io::Result<()> {
        let columns = usize::from(width.max(1));
        let rows = usize::from(height.max(1));
        let mut buf = String::new();
        buf.push_str(SYNC_BEGIN);
        buf.push_str(HIDE_CURSOR);
        if clear_screen {
            buf.push_str(CLEAR_SCREEN);
        } else {
            self.climb_to_top(&mut buf, Some(width));
            buf.push_str(ERASE_BELOW);
        }

        for line in &frame.commit {
            write_line(&mut buf, line, columns, self.colors);
            buf.push_str("\r\n");
        }

        let limit = rows.saturating_sub(1).max(1);
        let skip = frame.live.len().saturating_sub(limit);
        let mut shown = Vec::with_capacity(frame.live.len() - skip);
        for (index, line) in frame.live[skip..].iter().enumerate() {
            if index > 0 {
                buf.push_str("\r\n");
            }
            shown.push(write_line(&mut buf, line, columns, self.colors));
        }

        let last_row = shown.len().saturating_sub(1);
        let cursor = frame.cursor.and_then(|(row, column)| {
            let row = row.checked_sub(skip)?;
            (row <= last_row).then(|| (row, column.min(columns - 1)))
        });
        let (row, column) = cursor.unwrap_or((last_row, 0));
        buf.push('\r');
        if last_row > row {
            let _ = write!(buf, "\x1b[{}A", last_row - row);
        }
        if column > 0 {
            let _ = write!(buf, "\x1b[{}G", column + 1);
        }
        if cursor.is_some() {
            buf.push_str(SHOW_CURSOR);
        }
        buf.push_str(SYNC_END);
        self.send(&buf)?;

        self.shown = shown;
        self.at = (row, column);
        self.size = Some((width, height));
        self.last = Some(Frame {
            commit: Vec::new(),
            live: frame.live.clone(),
            cursor: frame.cursor,
        });
        Ok(())
    }

    /// Appends the moves that take the cursor to the first column of the live
    /// area's top row, given the terminal's width now.
    fn climb_to_top(&self, buf: &mut String, width: Option<u16>) {
        let up = match (self.size, width) {
            (Some((old, _)), Some(new)) if old != new => {
                rows_above_after_reflow(&self.shown, self.at, usize::from(new.max(1)))
            }
            _ => self.at.0,
        };
        buf.push('\r');
        if up > 0 {
            let _ = write!(buf, "\x1b[{up}A");
        }
    }

    /// Writes `buf` in one go and flushes it.
    fn send(&mut self, buf: &str) -> io::Result<()> {
        self.out.write_all(buf.as_bytes())?;
        self.out.flush()
    }
}

/// Appends one line, starting at the first column of an empty row, and
/// returns the line as written. The cursor ends on the same row, short of the
/// last column; see "Lines" on [`Painter`].
fn write_line(buf: &mut String, line: &Line, width: usize, colors: bool) -> Line {
    let mut line = if line.width() > width {
        style::truncate(line, width)
    } else {
        line.clone()
    };
    trim_invisible_end(&mut line, colors);
    if line.width() < width {
        buf.push_str(&line.to_ansi(colors));
        return line;
    }
    let (head, rest) = split_head(&line);
    if rest.is_empty() {
        // One character fills the whole row (a wide one, two columns wide):
        // there is nothing to shift it with, so it is cut instead.
        let mut cut = style::truncate(&line, width - 1);
        trim_invisible_end(&mut cut, colors);
        buf.push_str(&cut.to_ansi(colors));
        return cut;
    }
    buf.push_str(&rest.to_ansi(colors));
    let _ = write!(buf, "\r\x1b[{}@", head.width());
    buf.push_str(&head.to_ansi(colors));
    line
}

/// Drops trailing spaces that show nothing. Without colours no space shows;
/// with colours, a space shows if it is reversed, underlined or struck
/// through.
fn trim_invisible_end(line: &mut Line, colors: bool) {
    while let Some(span) = line.spans.last_mut() {
        let shows =
            colors && (span.style.reverse || span.style.underline || span.style.strikethrough);
        if shows {
            return;
        }
        let kept = span.text.trim_end_matches(' ').len();
        if kept > 0 {
            span.text.truncate(kept);
            return;
        }
        line.spans.pop();
    }
}

/// Splits a line after its first character that takes up room (along with
/// any zero-width marks before it): `(head, rest)`.
fn split_head(line: &Line) -> (Line, Line) {
    let mut head = Line::new();
    let mut rest = Line::new();
    for span in &line.spans {
        if head.width() > 0 {
            rest.push(span.clone());
            continue;
        }
        let mut split = span.text.len();
        let mut width = 0;
        for (index, grapheme) in span.text.grapheme_indices(true) {
            if width > 0 {
                split = index;
                break;
            }
            width += style::grapheme_width(grapheme);
        }
        let (first, second) = span.text.split_at(split);
        head.push(Span {
            text: first.to_owned(),
            style: span.style,
        });
        rest.push(Span {
            text: second.to_owned(),
            style: span.style,
        });
    }
    (head, rest)
}

/// How many rows lie between the top of the live area and the cursor once
/// the terminal has rewrapped the `shown` lines to `width` columns, with the
/// cursor at `at` before the rewrap.
fn rows_above_after_reflow(shown: &[Line], at: (usize, usize), width: usize) -> usize {
    let (row, column) = at;
    let above: usize = shown
        .iter()
        .take(row)
        .map(|line| reflowed_rows(line, width))
        .sum();
    let empty = Line::new();
    let line = shown.get(row).unwrap_or(&empty);
    above + reflowed_cell(line, column, width).0
}

/// The display widths of a line's characters, in order. Zero-width marks
/// belong to the character before them and are left out.
fn cell_widths(line: &Line) -> Vec<usize> {
    line.spans
        .iter()
        .flat_map(|span| span.text.graphemes(true))
        .map(style::grapheme_width)
        .filter(|&width| width > 0)
        .collect()
}

/// Places characters of the given widths on rows of `width` columns, as a
/// terminal rewraps a line: a character that does not fit goes to the next
/// row whole. Returns the `(row, column)` of each.
fn place(widths: impl IntoIterator<Item = usize>, width: usize) -> Vec<(usize, usize)> {
    let mut row = 0;
    let mut column = 0;
    widths
        .into_iter()
        .map(|cell| {
            if column > 0 && column + cell > width {
                row += 1;
                column = 0;
            }
            let at = (row, column);
            column += cell;
            at
        })
        .collect()
}

/// How many rows a line takes once rewrapped to `width` columns; at least
/// one.
fn reflowed_rows(line: &Line, width: usize) -> usize {
    place(cell_widths(line), width)
        .last()
        .map_or(1, |&(row, _)| row + 1)
}

/// Where the cell at `column` of a line goes once the line is rewrapped to
/// `width` columns: `(row, column)` within the rewrapped line. Past the end
/// of the text the row continues with blank cells.
fn reflowed_cell(line: &Line, column: usize, width: usize) -> (usize, usize) {
    let mut widths = Vec::new();
    let mut offset = 0;
    for cell in cell_widths(line) {
        if offset >= column {
            break;
        }
        widths.push(cell);
        offset += cell;
    }
    while offset < column {
        widths.push(1);
        offset += 1;
    }
    // The cell the cursor is on, as one more blank cell.
    widths.push(1);
    *place(widths, width).last().unwrap_or(&(0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{Color, Style};
    use crate::term::vt::Vt;

    /// A painter wired to a virtual terminal.
    struct Rig {
        painter: Painter<Vec<u8>>,
        vt: Vt,
    }

    impl Rig {
        fn new(width: u16, height: u16) -> Self {
            Rig::on(Vt::new(width, height))
        }

        fn on(vt: Vt) -> Self {
            Rig {
                painter: Painter::new(Vec::new(), false),
                vt,
            }
        }

        fn colored(mut self) -> Self {
            self.painter = Painter::new(Vec::new(), true);
            self
        }

        fn flush(&mut self) -> String {
            let bytes = std::mem::take(self.painter.get_mut());
            self.vt.feed(&bytes);
            String::from_utf8(bytes).expect("the painter writes UTF-8")
        }

        fn paint(&mut self, frame: &Frame) -> String {
            let (width, height) = self.vt.size();
            self.painter.paint(frame, width, height).expect("paint");
            self.flush()
        }

        fn refresh(&mut self, frame: &Frame) -> String {
            let (width, height) = self.vt.size();
            self.painter.refresh(frame, width, height).expect("refresh");
            self.flush()
        }

        fn clear(&mut self) -> String {
            self.painter.clear().expect("clear");
            self.flush()
        }

        fn finish(&mut self) -> String {
            self.painter.finish().expect("finish");
            self.flush()
        }
    }

    fn lines(texts: &[&str]) -> Vec<Line> {
        texts.iter().copied().map(Line::plain).collect()
    }

    fn frame(commit: &[&str], live: &[&str], cursor: Option<(usize, usize)>) -> Frame {
        Frame {
            commit: lines(commit),
            live: lines(live),
            cursor,
        }
    }

    fn numbered(prefix: &str, count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("{prefix}{n}")).collect()
    }

    fn strs(owned: &[String]) -> Vec<&str> {
        owned.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_live_area_that_grows_shrinks_and_empties_leaves_nothing_behind() {
        let mut rig = Rig::new(20, 10);
        rig.paint(&frame(&[], &["a"], None));
        assert_eq!(rig.vt.screen(), ["a"]);
        rig.paint(&frame(&[], &["a", "bb", "ccc", "dddd"], None));
        assert_eq!(rig.vt.screen(), ["a", "bb", "ccc", "dddd"]);
        rig.paint(&frame(&[], &["x"], None));
        assert_eq!(rig.vt.screen(), ["x"]);
        rig.paint(&frame(&[], &[], None));
        assert!(rig.vt.screen().is_empty());
        assert!(rig.vt.scrollback().is_empty());
    }

    #[test]
    fn committed_lines_stay_above_the_live_area_in_order() {
        let mut rig = Rig::new(20, 10);
        rig.paint(&frame(&[], &["thinking", "> "], Some((1, 2))));
        rig.paint(&frame(&["one", "two"], &["> "], Some((0, 2))));
        rig.paint(&frame(
            &["three"],
            &["working", "more", "> hi"],
            Some((2, 4)),
        ));
        assert_eq!(
            rig.vt.screen(),
            ["one", "two", "three", "working", "more", "> hi"]
        );
        rig.paint(&frame(&[], &[], None));
        assert_eq!(rig.vt.screen(), ["one", "two", "three"]);
    }

    #[test]
    fn more_committed_lines_than_the_screen_holds_scroll_into_the_history() {
        let mut rig = Rig::new(20, 5);
        rig.paint(&frame(&[], &["live 1", "live 2"], None));
        let commit = numbered("line ", 12);
        rig.paint(&frame(&strs(&commit), &["live 3", "live 4"], None));
        let mut all = rig.vt.scrollback();
        all.extend(rig.vt.screen());
        let mut expected = commit.clone();
        expected.extend(["live 3".to_owned(), "live 4".to_owned()]);
        assert_eq!(all, expected);
        assert_eq!(
            rig.vt.screen(),
            ["line 10", "line 11", "line 12", "live 3", "live 4"]
        );
    }

    #[test]
    fn painting_at_the_bottom_of_a_full_screen_scrolls_without_leftovers() {
        let mut vt = Vt::new(20, 6);
        vt.feed(b"old 1\r\nold 2\r\nold 3\r\nold 4\r\nold 5\r\nold 6");
        vt.feed(b"\r\n");
        let mut rig = Rig::on(vt);
        rig.paint(&frame(&[], &["a", "b", "c"], Some((2, 1))));
        assert_eq!(rig.vt.screen(), ["old 4", "old 5", "old 6", "a", "b", "c"]);
        rig.paint(&frame(&["done"], &["b", "c", "d", "e"], Some((3, 1))));
        assert_eq!(rig.vt.screen(), ["old 6", "done", "b", "c", "d", "e"]);
        rig.paint(&frame(&[], &["z"], Some((0, 1))));
        assert_eq!(rig.vt.screen(), ["old 6", "done", "z"]);
        let history = rig.vt.scrollback();
        assert_eq!(history, ["old 1", "old 2", "old 3", "old 4", "old 5"]);
        assert_eq!(rig.vt.cursor(), (2, 1));
    }

    #[test]
    fn painting_from_the_top_of_the_screen_starts_at_the_first_row() {
        let mut rig = Rig::new(20, 6);
        rig.paint(&frame(&["first"], &["live"], Some((0, 4))));
        assert_eq!(rig.vt.screen(), ["first", "live"]);
        assert_eq!(rig.vt.cursor(), (1, 4));
        assert!(rig.vt.scrollback().is_empty());
    }

    #[test]
    fn a_live_area_taller_than_the_screen_keeps_its_bottom_lines() {
        let mut rig = Rig::new(20, 5);
        let live = numbered("row ", 8);
        rig.paint(&Frame {
            commit: Vec::new(),
            live: lines(&strs(&live)),
            cursor: Some((7, 3)),
        });
        assert_eq!(rig.vt.screen(), ["row 5", "row 6", "row 7", "row 8"]);
        assert_eq!(rig.vt.cursor(), (3, 3));
        assert!(rig.vt.cursor_visible());
        assert!(rig.vt.scrollback().is_empty());

        rig.paint(&Frame {
            commit: Vec::new(),
            live: lines(&strs(&live)),
            cursor: Some((5, 0)),
        });
        assert_eq!(rig.vt.cursor(), (1, 0));

        // The cursor's row was cut off: it is hidden.
        rig.paint(&Frame {
            commit: Vec::new(),
            live: lines(&strs(&live)),
            cursor: Some((1, 0)),
        });
        assert!(!rig.vt.cursor_visible());

        rig.paint(&frame(&[], &["short"], None));
        assert_eq!(rig.vt.screen(), ["short"]);
        assert!(rig.vt.scrollback().is_empty());
    }

    #[test]
    fn full_width_lines_take_one_row_on_any_terminal() {
        for delayed in [true, false] {
            let vt = if delayed {
                Vt::new(10, 8)
            } else {
                Vt::with_immediate_wrap(10, 8)
            };
            let mut rig = Rig::on(vt);
            rig.paint(&frame(
                &["0123456789"],
                &["abcdefghij", "klmnopqrst"],
                Some((1, 3)),
            ));
            assert_eq!(
                rig.vt.screen(),
                ["0123456789", "abcdefghij", "klmnopqrst"],
                "delayed wrap: {delayed}"
            );
            assert_eq!(rig.vt.cursor(), (2, 3));
            rig.paint(&frame(&["ABCDEFGHIJ"], &["short"], Some((0, 9))));
            assert_eq!(rig.vt.screen(), ["0123456789", "ABCDEFGHIJ", "short"]);
            assert_eq!(rig.vt.cursor(), (2, 9));
        }
    }

    #[test]
    fn full_width_lines_at_the_bottom_of_the_screen_do_not_scroll_an_extra_row() {
        for delayed in [true, false] {
            let vt = if delayed {
                Vt::new(6, 4)
            } else {
                Vt::with_immediate_wrap(6, 4)
            };
            let mut rig = Rig::on(vt);
            let commit = ["aaaaaa", "bbbbbb", "cccccc", "dddddd", "eeeeee"];
            rig.paint(&frame(&commit, &["ffffff", "gggggg"], Some((1, 5))));
            assert_eq!(rig.vt.screen(), ["dddddd", "eeeeee", "ffffff", "gggggg"]);
            assert_eq!(rig.vt.scrollback(), ["aaaaaa", "bbbbbb", "cccccc"]);
            rig.paint(&frame(&[], &["h"], None));
            assert_eq!(rig.vt.screen(), ["dddddd", "eeeeee", "h"]);
        }
    }

    #[test]
    fn wide_characters_are_counted_by_their_columns() {
        let mut rig = Rig::new(10, 6);
        rig.paint(&frame(&["日本語です"], &["😀 smile", "漢字"], Some((1, 4))));
        assert_eq!(rig.vt.screen(), ["日本語です", "😀 smile", "漢字"]);
        assert_eq!(rig.vt.cursor(), (2, 4));
        rig.paint(&frame(&[], &["x"], None));
        assert_eq!(rig.vt.screen(), ["日本語です", "x"]);
    }

    #[test]
    fn a_line_wider_than_the_screen_is_cut_not_wrapped() {
        let mut rig = Rig::new(8, 6);
        rig.paint(&frame(
            &["this commit line is long"],
            &["live line that is long", "日本語日本語"],
            None,
        ));
        assert_eq!(rig.vt.screen(), ["this co…", "live li…", "日本語…"]);
        rig.paint(&frame(&[], &[], None));
        assert_eq!(rig.vt.screen(), ["this co…"]);
    }

    #[test]
    fn a_wide_character_filling_a_tiny_row_is_cut() {
        let mut rig = Rig::new(2, 4);
        rig.paint(&frame(&[], &["漢", "ab"], None));
        assert_eq!(rig.vt.screen(), ["…", "ab"]);
    }

    #[test]
    fn the_cursor_is_placed_and_shown_or_hidden() {
        let mut rig = Rig::new(20, 6);
        rig.paint(&frame(&[], &["status", "> hello", "help"], Some((1, 7))));
        assert_eq!(rig.vt.cursor(), (1, 7));
        assert!(rig.vt.cursor_visible());
        rig.paint(&frame(&[], &["status", "> hello", "help"], None));
        assert!(!rig.vt.cursor_visible());
        rig.paint(&frame(&[], &["status", "> hello", "help"], Some((0, 0))));
        assert_eq!(rig.vt.cursor(), (0, 0));
        assert!(rig.vt.cursor_visible());
        // A column past the edge stays on the last column.
        rig.paint(&frame(&[], &["status", "> hello", "help"], Some((2, 50))));
        assert_eq!(rig.vt.cursor(), (2, 19));
        assert_eq!(rig.vt.screen(), ["status", "> hello", "help"]);
    }

    #[test]
    fn every_paint_is_one_synchronized_update() {
        let mut rig = Rig::new(20, 6);
        let out = rig.paint(&frame(&["a"], &["b"], Some((0, 1))));
        assert!(out.starts_with(SYNC_BEGIN));
        assert!(out.ends_with(SYNC_END));
        assert_eq!(out.matches(SYNC_BEGIN).count(), 1);
    }

    #[test]
    fn an_unchanged_frame_is_not_painted_again() {
        let mut rig = Rig::new(20, 6);
        let same = frame(&[], &["a", "b"], Some((1, 1)));
        rig.paint(&same);
        assert_eq!(rig.paint(&same), "");
        assert_eq!(rig.vt.screen(), ["a", "b"]);
        assert_ne!(rig.paint(&frame(&["c"], &["a", "b"], Some((1, 1)))), "");
    }

    #[test]
    fn without_colors_no_style_sequence_is_written() {
        let mut rig = Rig::new(20, 6);
        let styled = Frame {
            commit: vec![Line::styled("done", Style::new().fg(Color::Success).bold())],
            live: vec![
                Line::styled("muted", Style::new().fg(Color::Muted)),
                Line::styled("reverse", Style::new().reverse()),
            ],
            cursor: Some((1, 2)),
        };
        let out = rig.paint(&styled);
        assert!(!has_sgr(&out), "{out:?}");
        assert_eq!(rig.vt.sgr_count(), 0);
        assert_eq!(rig.vt.screen(), ["done", "muted", "reverse"]);
    }

    #[test]
    fn with_colors_lines_carry_their_styles() {
        let mut rig = Rig::new(20, 6).colored();
        let out = rig.paint(&Frame {
            commit: Vec::new(),
            live: vec![Line::styled("muted", Style::new().fg(Color::Muted))],
            cursor: None,
        });
        assert!(has_sgr(&out));
        assert_eq!(rig.vt.screen(), ["muted"]);
    }

    #[test]
    fn invisible_trailing_spaces_are_not_written_but_visible_ones_are() {
        let mut rig = Rig::new(10, 6).colored();
        let padded = Line::plain("bar").with("       ", Style::new());
        let reversed = Line::plain("sel").with("       ", Style::new().reverse());
        rig.paint(&Frame {
            commit: Vec::new(),
            live: vec![padded, reversed],
            cursor: None,
        });
        assert_eq!(rig.vt.written_width(0), 3);
        assert_eq!(rig.vt.written_width(1), 10);
    }

    #[test]
    fn clearing_erases_the_live_area_and_leaves_the_cursor_where_it_began() {
        let mut rig = Rig::new(20, 6);
        rig.paint(&frame(
            &["kept"],
            &["live 1", "live 2", "> x"],
            Some((2, 3)),
        ));
        rig.clear();
        assert_eq!(rig.vt.screen(), ["kept"]);
        assert_eq!(rig.vt.cursor(), (1, 0));
        assert!(rig.vt.cursor_visible());
        // Something else writes, ending on a fresh row; painting resumes there.
        rig.vt.feed(b"signed in\r\n");
        rig.paint(&frame(&[], &["> x"], Some((0, 3))));
        assert_eq!(rig.vt.screen(), ["kept", "signed in", "> x"]);
    }

    #[test]
    fn finishing_erases_the_live_area_and_leaves_a_clean_visible_row() {
        let mut rig = Rig::new(20, 6).colored();
        rig.paint(&frame(&["bye"], &["status", "> "], None));
        let out = rig.finish();
        assert!(out.contains(RESET_STYLE));
        assert_eq!(rig.vt.screen(), ["bye"]);
        assert_eq!(rig.vt.cursor(), (1, 0));
        assert!(rig.vt.cursor_visible());
    }

    #[test]
    fn refreshing_clears_the_screen_and_draws_from_the_top() {
        let mut vt = Vt::new(20, 6);
        vt.feed(b"garbage 1\r\ngarbage 2\r\n");
        let mut rig = Rig::on(vt);
        rig.paint(&frame(&["kept"], &["live", "> a"], Some((1, 3))));
        rig.vt.feed(b"\x1b[Hnoise");
        rig.refresh(&frame(&[], &["live", "> a"], Some((1, 3))));
        assert_eq!(rig.vt.screen(), ["live", "> a"]);
        assert_eq!(rig.vt.cursor(), (1, 3));
        rig.paint(&frame(&[], &["x"], None));
        assert_eq!(rig.vt.screen(), ["x"]);
    }

    #[test]
    fn narrowing_a_reflowing_terminal_leaves_nothing_behind() {
        let mut rig = Rig::new(20, 12);
        rig.paint(&frame(
            &["committed"],
            &[
                "a live line of 18c",
                "short",
                "> input text",
                "status bar here",
            ],
            Some((2, 12)),
        ));
        rig.vt.resize(8, 12, true);
        rig.paint(&frame(&[], &["now 8", "> input", "status"], Some((1, 7))));
        assert_eq!(
            rig.vt.screen(),
            ["committe", "d", "now 8", "> input", "status"]
        );
        assert_eq!(rig.vt.cursor(), (3, 7));
    }

    #[test]
    fn narrowing_with_the_cursor_inside_a_long_line_leaves_nothing_behind() {
        let mut rig = Rig::new(30, 12);
        rig.paint(&frame(
            &["top"],
            &[
                "日本語の長い行がここにある",
                "> long input line here",
                "status",
            ],
            Some((1, 20)),
        ));
        rig.vt.resize(7, 12, true);
        rig.paint(&frame(&[], &["x", "y"], Some((1, 1))));
        assert_eq!(rig.vt.screen(), ["top", "x", "y"]);
    }

    #[test]
    fn widening_a_reflowing_terminal_leaves_nothing_behind() {
        let mut rig = Rig::new(10, 8);
        rig.paint(&frame(
            &["kept"],
            &["abcdefghij", "> abc", "status"],
            Some((1, 5)),
        ));
        rig.vt.resize(30, 8, true);
        rig.paint(&frame(&[], &["wider live area", "> abc"], Some((1, 5))));
        assert_eq!(rig.vt.screen(), ["kept", "wider live area", "> abc"]);
        assert_eq!(rig.vt.cursor(), (2, 5));
    }

    #[test]
    fn narrowing_a_terminal_that_cuts_lines_leaves_no_stale_rows() {
        let mut rig = Rig::new(20, 12);
        rig.paint(&frame(
            &["c1", "c2", "c3", "c4"],
            &["a live line of 18c", "> input text here", "status"],
            Some((1, 17)),
        ));
        rig.vt.resize(8, 12, false);
        rig.paint(&frame(&[], &["new", "> in"], Some((1, 4))));
        let screen = rig.vt.screen();
        assert!(
            screen.ends_with(&["new".to_owned(), "> in".to_owned()]),
            "{screen:?}"
        );
        for row in &screen {
            assert!(
                row.starts_with('c') || row == "new" || row == "> in",
                "{screen:?}"
            );
        }
    }

    #[test]
    fn after_several_resizes_only_the_last_width_matters() {
        let mut rig = Rig::new(20, 12);
        rig.paint(&frame(
            &["kept"],
            &["a live line of 18c", "> x"],
            Some((1, 3)),
        ));
        rig.vt.resize(8, 12, true);
        rig.vt.resize(12, 12, true);
        rig.paint(&frame(&[], &["new"], None));
        assert_eq!(rig.vt.screen(), ["kept", "new"]);
    }

    #[test]
    fn the_reflow_estimate_matches_simple_cases() {
        let shown = lines(&["0123456789", "ab", "> cursor"]);
        // At width 4: 3 rows, 1 row, then the cursor's column 6 is on row 1.
        assert_eq!(rows_above_after_reflow(&shown, (2, 6), 4), 5);
        // Wider than every line: nothing moves.
        assert_eq!(rows_above_after_reflow(&shown, (2, 6), 40), 2);
        // A wide character that does not fit moves to the next row whole.
        assert_eq!(reflowed_rows(&Line::plain("a漢"), 2), 2);
        assert_eq!(reflowed_cell(&Line::plain("ab"), 2, 2), (1, 0));
    }

    fn has_sgr(out: &str) -> bool {
        let mut rest = out;
        while let Some(start) = rest.find("\x1b[") {
            let tail = &rest[start + 2..];
            let end = tail
                .find(|c: char| c.is_ascii_alphabetic() || c == '@')
                .expect("complete sequence");
            if tail[end..].starts_with('m') {
                return true;
            }
            rest = &tail[end + 1..];
        }
        false
    }
}

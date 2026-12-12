//! The input box: a multi-line text editor that knows nothing about the
//! terminal.
//!
//! [`Editor`] holds the text, the cursor and the history of submitted
//! inputs, and offers one method per editing action. Mapping keys to those
//! actions is the job of the layer above, and so is drawing: [`Editor::layout`]
//! turns the text into the rows to draw at a given width and says where the
//! cursor goes.
//!
//! The cursor is a byte offset into the text that always sits between two
//! graphemes (user-perceived characters), so no action can cut an accented
//! letter or an emoji in half.
//!
//! Up and down move by *visual* rows, the rows the user sees after soft
//! wrapping, so they work inside one long wrapped line too. That is why they
//! take the width. Home and end, and the kill commands, work on *logical*
//! lines, the text between newlines.

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::style::{ELLIPSIS, TAB_WIDTH, grapheme_width};

/// The most inputs the history keeps; the oldest are forgotten first.
pub const HISTORY_LIMIT: usize = 1000;

/// The state of the input box.
#[derive(Clone, Debug, Default)]
pub struct Editor {
    text: String,
    /// Byte offset into `text`, always on a grapheme boundary.
    cursor: usize,
    /// The column up and down aim for, kept while moving vertically so that
    /// passing a short row does not lose the column.
    preferred_col: Option<usize>,
    history: Vec<String>,
    /// The history entry being shown, while the user browses the history.
    browsing: Option<usize>,
    /// What the user was typing before browsing the history; restored when
    /// they come back down past the newest entry.
    draft: String,
}

/// The input box laid out at one width.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The visual rows, top to bottom. None is wider than the width, and
    /// there is always at least one.
    pub lines: Vec<String>,
    /// The row the cursor is on, an index into `lines`.
    pub cursor_row: usize,
    /// The display column of the cursor, always less than the width (for a
    /// width of at least 1).
    ///
    /// When the cursor is at the end of a row that is exactly full, it is
    /// shown at the start of the next row; if that row does not exist, an
    /// empty row is added for it. The layout can therefore be one row taller
    /// while the cursor sits there.
    pub cursor_col: usize,
}

/// One visual row: a byte range of the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    start: usize,
    end: usize,
    /// Whether this is the last row of its logical line. Only then may the
    /// cursor sit at `end`; otherwise `end` belongs to the next row.
    last: bool,
}

/// The rows at one width and where the cursor is among them.
struct Visual {
    rows: Vec<Row>,
    row: usize,
    col: usize,
    /// The cursor's column before moving it off a full row; what vertical
    /// movement aims for.
    natural_col: usize,
}

impl Editor {
    /// An empty editor with no history.
    pub fn new() -> Self {
        Editor::default()
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The cursor, as a byte offset into [`Editor::text`].
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Whether there is no text.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replaces the text and puts the cursor at its end. The text is cleaned
    /// as in [`Editor::insert_str`]. The history is not touched.
    pub fn set_text(&mut self, text: &str) {
        self.text = clean_input(text);
        self.cursor = self.text.len();
        self.preferred_col = None;
    }

    /// Inserts one character at the cursor. A carriage return counts as a
    /// newline, a tab as spaces, and other control characters are ignored.
    pub fn insert_char(&mut self, c: char) {
        let mut buffer = [0; 4];
        self.insert_str(c.encode_utf8(&mut buffer));
    }

    /// Inserts text at the cursor and moves the cursor after it, as for a
    /// paste.
    ///
    /// Line endings are normalised (`\r\n` and `\r` become `\n`), each tab
    /// becomes [`TAB_WIDTH`] spaces, and every other control character is
    /// dropped, so escape sequences in pasted text cannot reach the terminal.
    pub fn insert_str(&mut self, text: &str) {
        let clean = clean_input(text);
        if clean.is_empty() {
            return;
        }
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        // Inserted text can join with what follows into one grapheme (a
        // letter typed before a combining accent), so step past it.
        if !self.is_boundary(self.cursor) {
            self.cursor = self.next_boundary(self.cursor);
        }
        self.preferred_col = None;
    }

    /// Inserts a line break at the cursor.
    pub fn newline(&mut self) {
        self.insert_str("\n");
    }

    /// Deletes the grapheme before the cursor.
    pub fn backspace(&mut self) {
        let start = self.prev_boundary(self.cursor);
        self.delete_range(start, self.cursor);
    }

    /// Deletes the grapheme after the cursor.
    pub fn delete(&mut self) {
        let end = self.next_boundary(self.cursor);
        self.delete_range(self.cursor, end);
    }

    /// Deletes from the start of the word before the cursor to the cursor
    /// (Ctrl-W). Words are as for [`Editor::move_word_left`]; at the start of
    /// a line this joins it to the line above.
    pub fn delete_word_before(&mut self) {
        let start = self.word_left_of(self.cursor);
        self.delete_range(start, self.cursor);
    }

    /// Deletes from the start of the logical line to the cursor (Ctrl-U).
    /// At the start of a line, deletes the line break before it instead, so
    /// pressing it again keeps deleting upwards.
    pub fn kill_to_line_start(&mut self) {
        let start = line_start(&self.text, self.cursor);
        if start == self.cursor {
            self.backspace();
        } else {
            self.delete_range(start, self.cursor);
        }
    }

    /// Deletes from the cursor to the end of the logical line (Ctrl-K). At
    /// the end of a line, deletes the line break after it instead.
    pub fn kill_to_line_end(&mut self) {
        let end = line_end(&self.text, self.cursor);
        if end == self.cursor {
            self.delete();
        } else {
            self.delete_range(self.cursor, end);
        }
    }

    /// Empties the box and stops browsing the history. The history itself is
    /// kept.
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.preferred_col = None;
        self.browsing = None;
        self.draft.clear();
    }

    /// Moves the cursor one grapheme left.
    pub fn move_left(&mut self) {
        self.cursor = self.prev_boundary(self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor one grapheme right.
    pub fn move_right(&mut self) {
        self.cursor = self.next_boundary(self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor to the start of the word before it.
    ///
    /// A word is a run of letters, digits and underscores, or a run of other
    /// symbols; whitespace, including line breaks, only separates words. So
    /// from the end of `foo.bar` the cursor stops before `bar`, then before
    /// `.`, then before `foo`.
    pub fn move_word_left(&mut self) {
        self.cursor = self.word_left_of(self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor to the end of the word after it; words are as for
    /// [`Editor::move_word_left`].
    pub fn move_word_right(&mut self) {
        self.cursor = self.word_right_of(self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor to the start of the logical line.
    pub fn move_home(&mut self) {
        self.cursor = line_start(&self.text, self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor to the end of the logical line.
    pub fn move_end(&mut self) {
        self.cursor = line_end(&self.text, self.cursor);
        self.preferred_col = None;
    }

    /// Moves the cursor up one visual row at `width`, aiming for the same
    /// column. Returns `false`, without moving, on the top row.
    pub fn move_up(&mut self, width: usize) -> bool {
        if width == 0 {
            return false;
        }
        let visual = self.visual(width);
        if visual.row == 0 {
            return false;
        }
        let want = self.preferred_col.unwrap_or(visual.natural_col);
        self.cursor = self.position_in_row(visual.rows[visual.row - 1], want, width);
        self.preferred_col = Some(want);
        true
    }

    /// Moves the cursor down one visual row at `width`, aiming for the same
    /// column. Returns `false`, without moving, on the bottom row.
    pub fn move_down(&mut self, width: usize) -> bool {
        if width == 0 {
            return false;
        }
        let visual = self.visual(width);
        if visual.row + 1 >= visual.rows.len() {
            return false;
        }
        let want = self.preferred_col.unwrap_or(visual.natural_col);
        self.cursor = self.position_in_row(visual.rows[visual.row + 1], want, width);
        self.preferred_col = Some(want);
        true
    }

    /// The Up key: moves up a visual row, or on the top row shows the
    /// previous history entry.
    pub fn up(&mut self, width: usize) {
        if !self.move_up(width) {
            self.history_previous();
        }
    }

    /// The Down key: moves down a visual row, or on the bottom row shows the
    /// next history entry, and after the newest one the draft again.
    pub fn down(&mut self, width: usize) {
        if !self.move_down(width) {
            self.history_next();
        }
    }

    /// Shows the history entry before the one shown, with the cursor at its
    /// end. The first step back saves the current text as the draft. Returns
    /// `false` if there is nothing older.
    pub fn history_previous(&mut self) -> bool {
        let index = match self.browsing {
            Some(0) => return false,
            Some(index) => index - 1,
            None if self.history.is_empty() => return false,
            None => {
                self.draft = std::mem::take(&mut self.text);
                self.history.len() - 1
            }
        };
        self.show_history(index);
        true
    }

    /// Shows the history entry after the one shown, or the draft after the
    /// newest entry. Returns `false` if the history is not being browsed.
    pub fn history_next(&mut self) -> bool {
        match self.browsing {
            None => false,
            Some(index) if index + 1 < self.history.len() => {
                self.show_history(index + 1);
                true
            }
            Some(_) => {
                self.browsing = None;
                let draft = std::mem::take(&mut self.draft);
                self.load(draft);
                true
            }
        }
    }

    /// Takes the text out for sending: returns it and empties the box.
    ///
    /// Text that is not blank joins the history, unless it repeats the newest
    /// entry. Browsing stops and the draft is dropped. The text is returned as
    /// typed, blank or not; whether to send it is the caller's choice.
    pub fn submit(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        self.clear();
        if !text.trim().is_empty() && self.history.last() != Some(&text) {
            self.history.push(text.clone());
            if self.history.len() > HISTORY_LIMIT {
                let excess = self.history.len() - HISTORY_LIMIT;
                self.history.drain(..excess);
            }
        }
        text
    }

    /// The submitted inputs, oldest first.
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Replaces the history, for example with one loaded from disk. Blank
    /// entries are skipped and only the newest [`HISTORY_LIMIT`] are kept.
    pub fn set_history(&mut self, entries: Vec<String>) {
        let mut entries: Vec<String> = entries
            .into_iter()
            .filter(|entry| !entry.trim().is_empty())
            .collect();
        if entries.len() > HISTORY_LIMIT {
            entries.drain(..entries.len() - HISTORY_LIMIT);
        }
        self.history = entries;
        self.browsing = None;
    }

    /// Lays the text out in rows at most `width` columns wide.
    ///
    /// Logical lines are soft-wrapped at spaces; a word longer than the row is
    /// broken between graphemes. A space where a row breaks stays at the end
    /// of that row if it fits; if the row is already full it starts the next
    /// one. A grapheme wider than `width` (a wide character at width 1) is
    /// shown as [`ELLIPSIS`]. At width 0 there is nothing to show: the
    /// layout is one empty row with the cursor at its start.
    pub fn layout(&self, width: usize) -> Layout {
        if width == 0 {
            return Layout {
                lines: vec![String::new()],
                cursor_row: 0,
                cursor_col: 0,
            };
        }
        let visual = self.visual(width);
        let lines = visual
            .rows
            .iter()
            .map(|row| {
                self.text[row.start..row.end]
                    .graphemes(true)
                    .map(|grapheme| cell(grapheme, width).0)
                    .collect()
            })
            .collect();
        Layout {
            lines,
            cursor_row: visual.row,
            cursor_col: visual.col,
        }
    }

    // --- Helpers -------------------------------------------------------------

    fn load(&mut self, text: String) {
        self.text = text;
        self.cursor = self.text.len();
        self.preferred_col = None;
    }

    fn show_history(&mut self, index: usize) {
        self.browsing = Some(index);
        let entry = self.history.get(index).cloned().unwrap_or_default();
        self.load(entry);
    }

    fn delete_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.text.drain(start..end);
            self.cursor = start;
        }
        self.preferred_col = None;
    }

    fn is_boundary(&self, at: usize) -> bool {
        GraphemeCursor::new(at, self.text.len(), true)
            .is_boundary(&self.text, 0)
            .unwrap_or(true)
    }

    fn next_boundary(&self, at: usize) -> usize {
        GraphemeCursor::new(at, self.text.len(), true)
            .next_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(self.text.len())
    }

    fn prev_boundary(&self, at: usize) -> usize {
        GraphemeCursor::new(at, self.text.len(), true)
            .prev_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    fn word_left_of(&self, at: usize) -> usize {
        let mut graphemes = self.text[..at].grapheme_indices(true).rev().peekable();
        let mut position = at;
        while let Some((index, _)) = graphemes.next_if(|(_, g)| class(g) == Class::Space) {
            position = index;
        }
        if let Some(&(_, first)) = graphemes.peek() {
            let kind = class(first);
            while let Some((index, _)) = graphemes.next_if(|(_, g)| class(g) == kind) {
                position = index;
            }
        }
        position
    }

    fn word_right_of(&self, at: usize) -> usize {
        let mut graphemes = self.text[at..].grapheme_indices(true).peekable();
        let mut position = at;
        while let Some((index, g)) = graphemes.next_if(|(_, g)| class(g) == Class::Space) {
            position = at + index + g.len();
        }
        if let Some(&(_, first)) = graphemes.peek() {
            let kind = class(first);
            while let Some((index, g)) = graphemes.next_if(|(_, g)| class(g) == kind) {
                position = at + index + g.len();
            }
        }
        position
    }

    /// Splits the text into visual rows at `width` (at least 1).
    fn rows(&self, width: usize) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in self.text.split('\n') {
            let line_end = line_start + line.len();
            let mut row_start = line_start;
            let mut row_width = 0;
            // Where the row may break: just after its last space.
            let mut last_break: Option<usize> = None;
            let mut width_after_break = 0;
            for (index, grapheme) in line.grapheme_indices(true) {
                let at = line_start + index;
                let grapheme_cols = cell(grapheme, width).1;
                let space = class(grapheme) == Class::Space;
                if row_width + grapheme_cols > width && at > row_start {
                    if let (false, Some(point)) = (space, last_break) {
                        rows.push(Row {
                            start: row_start,
                            end: point,
                            last: false,
                        });
                        row_start = point;
                        row_width = width_after_break;
                    }
                    last_break = None;
                    if row_width + grapheme_cols > width && at > row_start {
                        rows.push(Row {
                            start: row_start,
                            end: at,
                            last: false,
                        });
                        row_start = at;
                        row_width = 0;
                    }
                }
                row_width += grapheme_cols;
                if space {
                    last_break = Some(at + grapheme.len());
                    width_after_break = 0;
                } else {
                    width_after_break += grapheme_cols;
                }
            }
            rows.push(Row {
                start: row_start,
                end: line_end,
                last: true,
            });
            line_start = line_end + 1;
        }
        rows
    }

    /// The rows at `width` (at least 1) and the cursor among them.
    fn visual(&self, width: usize) -> Visual {
        let mut rows = self.rows(width);
        let row = rows
            .iter()
            .position(|row| {
                (row.start <= self.cursor && self.cursor < row.end)
                    || (row.last && row.end == self.cursor)
            })
            .unwrap_or(0);
        let start = rows.get(row).map_or(0, |found| found.start);
        let natural_col = self.text[start..self.cursor.max(start)]
            .graphemes(true)
            .map(|grapheme| cell(grapheme, width).1)
            .sum();
        let mut visual = Visual {
            row,
            col: natural_col,
            natural_col,
            rows: Vec::new(),
        };
        if natural_col >= width {
            // No room for the cursor after a full row: show it at the start
            // of the next row, adding an empty one if this ends the line.
            if rows.get(row).is_some_and(|found| found.last) {
                rows[row].last = false;
                rows.insert(
                    row + 1,
                    Row {
                        start: self.cursor,
                        end: self.cursor,
                        last: true,
                    },
                );
            }
            visual.row = row + 1;
            visual.col = 0;
        }
        visual.rows = rows;
        visual
    }

    /// The position in `row` whose column is the largest not past `want`,
    /// and still inside the width.
    fn position_in_row(&self, row: Row, want: usize, width: usize) -> usize {
        let mut best = row.start;
        let mut col = 0;
        for (index, grapheme) in self.text[row.start..row.end].grapheme_indices(true) {
            if col > want || col >= width {
                return best;
            }
            best = row.start + index;
            col += cell(grapheme, width).1;
        }
        if row.last && col <= want && col < width {
            best = row.end;
        }
        best
    }
}

/// How a grapheme is drawn at `width`: itself, or [`ELLIPSIS`] if it is too
/// wide for any row; and the columns that takes.
fn cell(grapheme: &str, width: usize) -> (&str, usize) {
    let cols = grapheme_width(grapheme);
    if cols > width {
        (ELLIPSIS, 1)
    } else {
        (grapheme, cols)
    }
}

/// The kind of grapheme, for word movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Symbol,
}

fn class(grapheme: &str) -> Class {
    match grapheme.chars().next() {
        Some(c) if c.is_whitespace() => Class::Space,
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Symbol,
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |index| index + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |index| at + index)
}

/// Normalises typed or pasted text; see [`Editor::insert_str`].
fn clean_input(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.extend(std::iter::repeat_n(' ', TAB_WIDTH)),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::display_width;

    fn editor(text: &str) -> Editor {
        let mut editor = Editor::new();
        editor.insert_str(text);
        editor
    }

    /// The text with `|` at the cursor.
    fn shown(editor: &Editor) -> String {
        let mut text = editor.text().to_owned();
        text.insert(editor.cursor(), '|');
        text
    }

    #[test]
    fn typing_inserts_at_the_cursor() {
        let mut e = editor("hllo");
        e.move_home();
        e.move_right();
        e.insert_char('e');
        assert_eq!(shown(&e), "he|llo");
        e.insert_str("ğüş");
        assert_eq!(shown(&e), "heğüş|llo");
    }

    #[test]
    fn pasted_text_is_cleaned() {
        let e = editor("a\r\nb\rc\td\x1b[31me\x07\u{9b}");
        assert_eq!(e.text(), "a\nb\nc    d[31me");
        assert_eq!(e.cursor(), e.text().len());
    }

    #[test]
    fn newline_splits_the_line() {
        let mut e = editor("ab");
        e.move_left();
        e.newline();
        assert_eq!(shown(&e), "a\n|b");
    }

    #[test]
    fn backspace_and_delete_remove_whole_graphemes() {
        let mut e = editor("ae\u{301}👨‍👩‍👧z");
        e.move_left();
        e.backspace();
        assert_eq!(shown(&e), "ae\u{301}|z");
        e.backspace();
        assert_eq!(shown(&e), "a|z");
        e.delete();
        assert_eq!(shown(&e), "a|");
        e.delete();
        assert_eq!(shown(&e), "a|");
        e.move_home();
        e.backspace();
        assert_eq!(shown(&e), "|a");
    }

    #[test]
    fn backspace_at_a_line_start_joins_lines() {
        let mut e = editor("ab\ncd");
        e.move_home();
        e.backspace();
        assert_eq!(shown(&e), "ab|cd");
    }

    #[test]
    fn left_and_right_step_over_graphemes() {
        let mut e = editor("x🇹🇷e\u{301}");
        e.move_left();
        assert_eq!(shown(&e), "x🇹🇷|e\u{301}");
        e.move_left();
        assert_eq!(shown(&e), "x|🇹🇷e\u{301}");
        e.move_left();
        e.move_left();
        assert_eq!(shown(&e), "|x🇹🇷e\u{301}");
        e.move_right();
        e.move_right();
        assert_eq!(shown(&e), "x🇹🇷|e\u{301}");
        e.move_right();
        e.move_right();
        assert_eq!(shown(&e), "x🇹🇷e\u{301}|");
    }

    #[test]
    fn a_letter_typed_before_a_combining_mark_keeps_the_cursor_on_a_boundary() {
        let mut e = editor("\u{301}");
        e.move_home();
        e.insert_char('e');
        assert_eq!(shown(&e), "e\u{301}|");
    }

    #[test]
    fn word_movement_stops_at_word_and_symbol_runs() {
        let mut e = editor("let foo.bar = 1;");
        e.move_word_left();
        assert_eq!(shown(&e), "let foo.bar = 1|;");
        e.move_word_left();
        assert_eq!(shown(&e), "let foo.bar = |1;");
        e.move_word_left();
        e.move_word_left();
        assert_eq!(shown(&e), "let foo.|bar = 1;");
        e.move_word_left();
        assert_eq!(shown(&e), "let foo|.bar = 1;");
        e.move_word_right();
        assert_eq!(shown(&e), "let foo.|bar = 1;");
        e.move_word_right();
        assert_eq!(shown(&e), "let foo.bar| = 1;");
        e.move_word_right();
        assert_eq!(shown(&e), "let foo.bar =| 1;");
    }

    #[test]
    fn word_movement_crosses_line_breaks() {
        let mut e = editor("one\n  two");
        e.move_word_left();
        e.move_word_left();
        assert_eq!(shown(&e), "|one\n  two");
        e.move_word_right();
        e.move_word_right();
        assert_eq!(shown(&e), "one\n  two|");
    }

    #[test]
    fn home_and_end_work_on_the_logical_line() {
        let mut e = editor("first\nsecond line");
        e.move_word_left();
        e.move_home();
        assert_eq!(shown(&e), "first\n|second line");
        e.move_end();
        assert_eq!(shown(&e), "first\nsecond line|");
    }

    #[test]
    fn delete_word_before_removes_the_previous_word() {
        let mut e = editor("git commit  ");
        e.delete_word_before();
        assert_eq!(shown(&e), "git |");
        e.delete_word_before();
        assert_eq!(shown(&e), "|");
        e.delete_word_before();
        assert_eq!(shown(&e), "|");
    }

    #[test]
    fn kill_to_line_start_removes_the_line_then_the_break() {
        let mut e = editor("one\ntwo three");
        e.move_word_left();
        e.kill_to_line_start();
        assert_eq!(shown(&e), "one\n|three");
        e.kill_to_line_start();
        assert_eq!(shown(&e), "one|three");
    }

    #[test]
    fn kill_to_line_end_removes_the_rest_then_the_break() {
        let mut e = editor("one two\nthree");
        e.move_up(80);
        e.move_home();
        e.move_word_right();
        e.kill_to_line_end();
        assert_eq!(shown(&e), "one|\nthree");
        e.kill_to_line_end();
        assert_eq!(shown(&e), "one|three");
    }

    #[test]
    fn clear_empties_the_box() {
        let mut e = editor("something");
        e.clear();
        assert!(e.is_empty());
        assert_eq!(e.cursor(), 0);
    }

    #[test]
    fn set_text_puts_the_cursor_at_the_end() {
        let mut e = editor("old");
        e.set_text("/help\tme");
        assert_eq!(shown(&e), "/help    me|");
    }

    #[test]
    fn up_and_down_move_between_logical_lines_keeping_the_column() {
        let mut e = editor("abcdef\nab\nabcdef");
        e.move_left();
        assert_eq!(shown(&e), "abcdef\nab\nabcde|f");
        assert!(e.move_up(80));
        assert_eq!(shown(&e), "abcdef\nab|\nabcdef");
        assert!(e.move_up(80));
        assert_eq!(shown(&e), "abcde|f\nab\nabcdef");
        assert!(!e.move_up(80));
        assert!(e.move_down(80));
        assert!(e.move_down(80));
        assert_eq!(shown(&e), "abcdef\nab\nabcde|f");
        assert!(!e.move_down(80));
    }

    #[test]
    fn up_and_down_move_between_wrapped_rows_of_one_line() {
        let mut e = editor("aaaa bbbb cccc");
        assert_eq!(e.layout(5).lines, ["aaaa ", "bbbb ", "cccc"]);
        assert!(e.move_up(5));
        assert_eq!(shown(&e), "aaaa bbbb| cccc");
        assert!(e.move_up(5));
        assert_eq!(shown(&e), "aaaa| bbbb cccc");
        assert!(!e.move_up(5));
    }

    #[test]
    fn vertical_movement_respects_wide_characters() {
        let mut e = editor("日本語\nabcdef");
        e.move_home();
        e.move_right();
        e.move_right();
        e.move_right();
        assert!(e.move_up(80));
        // Column 3 is inside 本, so the cursor stops before it.
        assert_eq!(shown(&e), "日|本語\nabcdef");
    }

    #[test]
    fn history_recalls_previous_inputs_and_restores_the_draft() {
        let mut e = Editor::new();
        for input in ["first", "second"] {
            e.insert_str(input);
            assert_eq!(e.submit(), input);
        }
        e.insert_str("draft");
        e.up(80);
        assert_eq!(shown(&e), "second|");
        e.up(80);
        assert_eq!(shown(&e), "first|");
        e.up(80);
        assert_eq!(shown(&e), "first|");
        e.down(80);
        assert_eq!(shown(&e), "second|");
        e.down(80);
        assert_eq!(shown(&e), "draft|");
        e.down(80);
        assert_eq!(shown(&e), "draft|");
    }

    #[test]
    fn up_moves_inside_a_multiline_entry_before_going_further_back() {
        let mut e = Editor::new();
        e.insert_str("old");
        e.submit();
        e.insert_str("line one\nline two");
        e.submit();
        e.up(80);
        assert_eq!(shown(&e), "line one\nline two|");
        e.up(80);
        assert_eq!(shown(&e), "line one|\nline two");
        e.up(80);
        assert_eq!(shown(&e), "old|");
    }

    #[test]
    fn up_on_a_lower_row_does_not_touch_the_history() {
        let mut e = Editor::new();
        e.insert_str("old");
        e.submit();
        e.insert_str("a\nb");
        e.up(80);
        assert_eq!(shown(&e), "a|\nb");
    }

    #[test]
    fn submit_skips_blank_input_and_repeats() {
        let mut e = Editor::new();
        for input in ["same", "same", "   ", "", "other"] {
            e.insert_str(input);
            assert_eq!(e.submit(), input);
            assert!(e.is_empty());
        }
        assert_eq!(e.history(), ["same", "other"]);
    }

    #[test]
    fn submit_while_browsing_stops_browsing() {
        let mut e = Editor::new();
        e.insert_str("one");
        e.submit();
        e.insert_str("draft");
        e.up(80);
        assert_eq!(e.submit(), "one");
        assert!(!e.history_next());
        assert!(e.is_empty());
        assert_eq!(e.history(), ["one"]);
    }

    #[test]
    fn history_is_limited() {
        let mut e = Editor::new();
        e.set_history((0..HISTORY_LIMIT + 5).map(|n| n.to_string()).collect());
        assert_eq!(e.history().len(), HISTORY_LIMIT);
        assert_eq!(e.history()[0], "5");
        e.insert_str("new");
        e.submit();
        assert_eq!(e.history().len(), HISTORY_LIMIT);
        assert_eq!(e.history().last().map(String::as_str), Some("new"));
    }

    #[test]
    fn layout_wraps_at_spaces_and_breaks_long_words() {
        let e = editor("hello world abcdefghijk");
        let layout = e.layout(8);
        assert_eq!(layout.lines, ["hello ", "world ", "abcdefgh", "ijk"]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (3, 3));
    }

    #[test]
    fn layout_keeps_empty_logical_lines() {
        let mut e = editor("a\n\nb");
        e.move_up(10);
        let layout = e.layout(10);
        assert_eq!(layout.lines, ["a", "", "b"]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (1, 0));
    }

    #[test]
    fn a_cursor_after_a_full_row_goes_to_a_new_row() {
        let e = editor("abcd");
        let layout = e.layout(4);
        assert_eq!(layout.lines, ["abcd", ""]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (1, 0));
        let layout = e.layout(5);
        assert_eq!(layout.lines, ["abcd"]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (0, 4));
    }

    #[test]
    fn a_cursor_after_a_full_row_mid_line_is_on_the_next_row() {
        let mut e = editor("abcdefgh");
        e.move_left();
        e.move_left();
        e.move_left();
        e.move_left();
        let layout = e.layout(4);
        assert_eq!(layout.lines, ["abcd", "efgh"]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (1, 0));
    }

    #[test]
    fn moving_off_the_extra_row_aims_for_the_column_past_the_full_row() {
        let mut e = editor("abcd\nabcd");
        assert_eq!(e.layout(4).lines, ["abcd", "abcd", ""]);
        assert!(e.move_up(4));
        // Column 4 is past the row, so the cursor stops before its last
        // character rather than making another extra row.
        assert_eq!(shown(&e), "abcd\nabc|d");

        let mut e = editor("abcd\nabcd");
        assert!(e.move_up(80));
        assert_eq!(e.layout(4).lines, ["abcd", "", "abcd"]);
        assert!(e.move_down(4));
        assert_eq!(shown(&e), "abcd\nabc|d");
    }

    #[test]
    fn layout_measures_wide_and_turkish_text() {
        let e = editor("çığ日本");
        let layout = e.layout(10);
        assert_eq!(layout.lines, ["çığ日本"]);
        assert_eq!(layout.cursor_col, 7);
        let layout = e.layout(4);
        assert_eq!(layout.lines, ["çığ", "日本", ""]);
        assert_eq!((layout.cursor_row, layout.cursor_col), (2, 0));
    }

    #[test]
    fn layout_at_tiny_widths_does_not_panic() {
        let e = editor("日本 a");
        assert_eq!(e.layout(0).lines, [""]);
        let layout = e.layout(1);
        assert_eq!(layout.lines, ["…", "…", " ", "a", ""]);
        let mut e = editor("x");
        assert!(!e.move_up(0));
        assert!(!e.move_down(0));
        e.up(0);
    }

    #[test]
    fn no_layout_row_is_wider_than_the_width_and_the_cursor_fits() {
        let mut e =
            editor("Merhaba dünya! 日本語のテキスト 👨‍👩‍👧 e\u{301}\nsupercalifragilistic word\n\n  x");
        for step in 0..40 {
            for width in 1..=30 {
                let layout = e.layout(width);
                assert!(!layout.lines.is_empty());
                for line in &layout.lines {
                    assert!(display_width(line) <= width, "{width}: {line:?}");
                }
                assert!(layout.cursor_row < layout.lines.len());
                assert!(layout.cursor_col < width, "step {step}, width {width}");
            }
            if step % 2 == 0 {
                e.move_left();
            } else {
                e.up(7);
            }
        }
    }

    #[test]
    fn layout_rows_cover_the_whole_text() {
        let e = editor("alpha beta\ngamma delta epsilon");
        for width in 1..=20 {
            let layout = e.layout(width);
            let joined: String = layout.lines.concat();
            assert_eq!(joined, e.text().replace('\n', ""), "width {width}");
        }
    }
}

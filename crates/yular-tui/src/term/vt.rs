//! A small virtual terminal for testing the painter.
//!
//! It understands exactly what the painter writes, and panics on anything
//! else: printable text measured in display columns, CR and LF, cursor moves
//! (`CSI A`, `B`, `C`, `D`, `G`, `H`), erasing (`CSI J`, `CSI 2J`, `CSI K`),
//! inserting characters (`CSI @`), styles (`CSI … m`, only counted) and the
//! private modes for the cursor, bracketed paste and synchronized updates.
//! Rows that scroll off the top go into the scrollback. Wrapping at the right
//! edge comes in both flavours terminals use, and a resize can either reflow
//! the screen or cut its rows.

use unicode_segmentation::UnicodeSegmentation;

use crate::style::grapheme_width;

/// One cell of the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Cell {
    /// Never written, or erased.
    Empty,
    /// A character, starting in this cell.
    Glyph(String),
    /// The second column of a wide character.
    Continuation,
}

/// One row of the screen.
#[derive(Clone, Debug)]
struct Row {
    cells: Vec<Cell>,
    /// The text went on to the next row because this one was full.
    wrapped: bool,
}

impl Row {
    fn new(width: usize) -> Self {
        Row {
            cells: vec![Cell::Empty; width],
            wrapped: false,
        }
    }

    fn text(&self) -> String {
        let text: String = self
            .cells
            .iter()
            .map(|cell| match cell {
                Cell::Empty => " ",
                Cell::Glyph(text) => text.as_str(),
                Cell::Continuation => "",
            })
            .collect();
        text.trim_end().to_owned()
    }

    /// The characters up to the last written cell, as `(text, width)`;
    /// empty cells in between count as one-column blanks.
    fn content(&self) -> Vec<(String, usize)> {
        let end = self
            .cells
            .iter()
            .rposition(|cell| *cell != Cell::Empty)
            .map_or(0, |index| index + 1);
        let mut out = Vec::new();
        for cell in &self.cells[..end] {
            match cell {
                Cell::Empty => out.push((" ".to_owned(), 1)),
                Cell::Glyph(text) => out.push((text.clone(), grapheme_width(text))),
                Cell::Continuation => {}
            }
        }
        out
    }
}

/// The virtual terminal.
pub(crate) struct Vt {
    width: usize,
    height: usize,
    rows: Vec<Row>,
    scrollback: Vec<Row>,
    row: usize,
    column: usize,
    /// Delayed wrap: after the last column is written the cursor stays there
    /// until the next character (xterm and most others). Otherwise the cursor
    /// moves to the next row at once (the Windows console by default).
    delayed_wrap: bool,
    pending_wrap: bool,
    cursor_visible: bool,
    in_sync: bool,
    sgr_count: usize,
}

impl Vt {
    /// A terminal with delayed wrapping.
    pub(crate) fn new(width: u16, height: u16) -> Self {
        let (width, height) = (usize::from(width), usize::from(height));
        Vt {
            width,
            height,
            rows: (0..height).map(|_| Row::new(width)).collect(),
            scrollback: Vec::new(),
            row: 0,
            column: 0,
            delayed_wrap: true,
            pending_wrap: false,
            cursor_visible: true,
            in_sync: false,
            sgr_count: 0,
        }
    }

    /// A terminal that wraps as soon as the last column is written.
    pub(crate) fn with_immediate_wrap(width: u16, height: u16) -> Self {
        Vt {
            delayed_wrap: false,
            ..Vt::new(width, height)
        }
    }

    pub(crate) fn size(&self) -> (u16, u16) {
        (
            u16::try_from(self.width).expect("width"),
            u16::try_from(self.height).expect("height"),
        )
    }

    /// The visible rows, without trailing blank rows.
    pub(crate) fn screen(&self) -> Vec<String> {
        let mut rows: Vec<String> = self.rows.iter().map(Row::text).collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    /// The rows that scrolled off the top, oldest first.
    pub(crate) fn scrollback(&self) -> Vec<String> {
        self.scrollback.iter().map(Row::text).collect()
    }

    pub(crate) fn cursor(&self) -> (usize, usize) {
        (self.row, self.column)
    }

    pub(crate) fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    pub(crate) fn sgr_count(&self) -> usize {
        self.sgr_count
    }

    /// How many columns of a visible row were written, blanks included.
    pub(crate) fn written_width(&self, row: usize) -> usize {
        self.rows[row]
            .cells
            .iter()
            .rposition(|cell| *cell != Cell::Empty)
            .map_or(0, |index| index + 1)
    }

    /// Interprets output, as the terminal would.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        let text = std::str::from_utf8(bytes).expect("output is UTF-8");
        let mut rest = text;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("\x1b[") {
                let end = after
                    .find(|c: char| ('@'..='~').contains(&c))
                    .unwrap_or_else(|| panic!("unfinished sequence in {rest:?}"));
                self.csi(&after[..end], after[end..].chars().next().expect("final"));
                rest = &after[end + 1..];
                continue;
            }
            let grapheme = rest.graphemes(true).next().expect("not empty");
            rest = &rest[grapheme.len()..];
            match grapheme {
                "\r\n" => {
                    self.carriage_return();
                    self.line_feed();
                }
                "\r" => self.carriage_return(),
                "\n" => self.line_feed(),
                _ if grapheme.chars().any(char::is_control) => {
                    panic!("unexpected control character {grapheme:?}")
                }
                _ => self.print(grapheme),
            }
        }
    }

    /// Resizes the terminal. With `reflow`, wrapped rows are joined and
    /// rewrapped to the new width, as most terminals do; without, rows are
    /// cut, as xterm does.
    pub(crate) fn resize(&mut self, width: u16, height: u16, reflow: bool) {
        let (width, height) = (usize::from(width), usize::from(height));
        if reflow {
            self.reflow(width, height);
        } else {
            for row in &mut self.rows {
                row.cells.resize(width, Cell::Empty);
                drop_cut_wide_character(&mut row.cells);
                row.wrapped = false;
            }
            self.width = width;
            self.fit_height(height);
            self.column = self.column.min(width - 1);
        }
        self.pending_wrap = false;
    }

    fn reflow(&mut self, width: usize, height: usize) {
        // Logical lines: rows joined where they wrapped.
        let mut lines: Vec<Vec<(String, usize)>> = Vec::new();
        let mut cursor = (0, 0);
        let mut continues = false;
        for (index, row) in self.rows.iter().enumerate() {
            if !continues {
                lines.push(Vec::new());
            }
            let current = lines.len() - 1;
            let line = &mut lines[current];
            let offset: usize = line.iter().map(|(_, width)| width).sum();
            if index == self.row {
                cursor = (current, offset + self.column);
            }
            line.extend(row.content());
            continues = row.wrapped;
        }
        let last_text = lines.iter().rposition(|line| !line.is_empty());
        let keep = last_text.map_or(cursor.0, |last| last.max(cursor.0)) + 1;
        lines.truncate(keep);

        let mut rows = Vec::new();
        let mut at = (0, 0);
        for (index, line) in lines.iter().enumerate() {
            let first = rows.len();
            let mut row = Row::new(width);
            let mut column = 0;
            let mut offset = 0;
            let mut cursor_placed = false;
            let mut cells: Vec<(Option<&str>, usize)> = line
                .iter()
                .map(|(text, w)| (Some(text.as_str()), *w))
                .collect();
            if index == cursor.0 {
                let content: usize = line.iter().map(|(_, w)| w).sum();
                cells.extend((content..=cursor.1).map(|_| (None, 1)));
            }
            for (text, cell_width) in cells {
                if column > 0 && column + cell_width > width {
                    row.wrapped = true;
                    rows.push(std::mem::replace(&mut row, Row::new(width)));
                    column = 0;
                }
                if index == cursor.0 && offset >= cursor.1 && !cursor_placed {
                    at = (rows.len() - first, column);
                    cursor_placed = true;
                }
                if let Some(text) = text {
                    row.cells[column] = Cell::Glyph(text.to_owned());
                    if cell_width > 1 && column + 1 < width {
                        row.cells[column + 1] = Cell::Continuation;
                    }
                }
                column += cell_width;
                offset += cell_width;
            }
            rows.push(row);
            if index == cursor.0 {
                at.0 += first;
            }
        }
        let excess = rows.len().saturating_sub(height);
        self.scrollback.extend(rows.drain(..excess));
        rows.resize_with(height, || Row::new(width));
        self.rows = rows;
        self.width = width;
        self.height = height;
        self.row = at.0 - excess;
        self.column = at.1.min(width - 1);
    }

    /// Changes the height, keeping the cursor's row on screen.
    fn fit_height(&mut self, height: usize) {
        let excess = (self.row + 1).saturating_sub(height);
        self.scrollback.extend(self.rows.drain(..excess));
        self.row -= excess;
        self.rows.resize_with(height, || Row::new(self.width));
        self.height = height;
    }

    fn csi(&mut self, params: &str, last: char) {
        if let Some(mode) = params.strip_prefix('?') {
            let on = match last {
                'h' => true,
                'l' => false,
                _ => panic!("unexpected private sequence {params}{last}"),
            };
            match mode {
                "25" => self.cursor_visible = on,
                "2026" => {
                    assert_ne!(self.in_sync, on, "unbalanced synchronized update");
                    self.in_sync = on;
                }
                "2004" => {}
                _ => panic!("unexpected private mode {mode}"),
            }
            return;
        }
        let numbers: Vec<usize> = params
            .split(';')
            .map(|n| {
                if n.is_empty() {
                    0
                } else {
                    n.parse().expect("number")
                }
            })
            .collect();
        let first = numbers.first().copied().unwrap_or(0);
        let count = first.max(1);
        if last != 'm' {
            self.pending_wrap = false;
        }
        match last {
            'A' => self.row = self.row.saturating_sub(count),
            'B' => self.row = (self.row + count).min(self.height - 1),
            'C' => self.column = (self.column + count).min(self.width - 1),
            'D' => self.column = self.column.saturating_sub(count),
            'G' => self.column = (count - 1).min(self.width - 1),
            'H' => {
                let column = numbers.get(1).copied().unwrap_or(0).max(1);
                self.row = (count - 1).min(self.height - 1);
                self.column = (column - 1).min(self.width - 1);
            }
            'J' => match first {
                0 => {
                    self.erase_line_from(self.column);
                    for row in &mut self.rows[self.row + 1..] {
                        *row = Row::new(self.width);
                    }
                }
                2 => {
                    for row in &mut self.rows {
                        *row = Row::new(self.width);
                    }
                }
                _ => panic!("unexpected erase {first}J"),
            },
            'K' if first == 0 => self.erase_line_from(self.column),
            '@' => self.insert_blanks(count),
            'm' => self.sgr_count += 1,
            _ => panic!("unexpected sequence {params}{last}"),
        }
    }

    fn erase_line_from(&mut self, column: usize) {
        let row = &mut self.rows[self.row];
        if column > 0 && row.cells[column] == Cell::Continuation {
            row.cells[column - 1] = Cell::Empty;
        }
        for cell in &mut row.cells[column..] {
            *cell = Cell::Empty;
        }
        row.wrapped = false;
    }

    fn insert_blanks(&mut self, count: usize) {
        let width = self.width;
        let column = self.column;
        let row = &mut self.rows[self.row];
        if row.cells[column] == Cell::Continuation {
            row.cells[column - 1] = Cell::Empty;
            row.cells[column] = Cell::Empty;
        }
        for _ in 0..count.min(width - column) {
            row.cells.insert(column, Cell::Empty);
        }
        row.cells.truncate(width);
        drop_cut_wide_character(&mut row.cells);
    }

    fn carriage_return(&mut self) {
        self.column = 0;
        self.pending_wrap = false;
    }

    fn line_feed(&mut self) {
        self.pending_wrap = false;
        if self.row + 1 < self.height {
            self.row += 1;
        } else {
            self.scrollback.push(self.rows.remove(0));
            self.rows.push(Row::new(self.width));
        }
    }

    /// Moves to the start of the next row because the text wrapped there.
    fn wrap(&mut self) {
        self.rows[self.row].wrapped = true;
        self.column = 0;
        self.line_feed();
    }

    fn print(&mut self, grapheme: &str) {
        let width = grapheme_width(grapheme);
        if width == 0 {
            return;
        }
        if self.pending_wrap {
            self.pending_wrap = false;
            self.wrap();
        }
        if self.column + width > self.width {
            self.wrap();
        }
        let column = self.column;
        let row = &mut self.rows[self.row];
        for offset in 0..width {
            let index = column + offset;
            let wide =
                matches!(row.cells.get(index), Some(Cell::Glyph(old)) if grapheme_width(old) > 1);
            if wide && index + 1 < row.cells.len() {
                row.cells[index + 1] = Cell::Empty;
            }
        }
        if row.cells[column] == Cell::Continuation && column > 0 {
            row.cells[column - 1] = Cell::Empty;
        }
        row.cells[column] = Cell::Glyph(grapheme.to_owned());
        for offset in 1..width {
            row.cells[column + offset] = Cell::Continuation;
        }
        self.column += width;
        if self.column >= self.width {
            if self.delayed_wrap {
                self.column = self.width - 1;
                self.pending_wrap = true;
            } else {
                self.wrap();
            }
        }
    }
}

/// Empties the last cell if it holds a wide character whose second half was
/// cut off by the edge.
fn drop_cut_wide_character(cells: &mut [Cell]) {
    let wide = matches!(cells.last(), Some(Cell::Glyph(text)) if grapheme_width(text) > 1);
    if let (true, Some(last)) = (wide, cells.last_mut()) {
        *last = Cell::Empty;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_at_the_edge_and_scrolls_into_the_scrollback() {
        let mut vt = Vt::new(4, 2);
        vt.feed(b"abcdefghij");
        assert_eq!(vt.scrollback(), ["abcd"]);
        assert_eq!(vt.screen(), ["efgh", "ij"]);
        assert_eq!(vt.cursor(), (1, 2));
    }

    #[test]
    fn delayed_wrap_waits_for_the_next_character() {
        let mut vt = Vt::new(4, 3);
        vt.feed(b"abcd");
        assert_eq!(vt.cursor(), (0, 3));
        vt.feed(b"\r\nx");
        assert_eq!(vt.screen(), ["abcd", "x"]);

        let mut vt = Vt::with_immediate_wrap(4, 3);
        vt.feed(b"abcd");
        assert_eq!(vt.cursor(), (1, 0));
        vt.feed(b"\r\nx");
        assert_eq!(vt.screen(), ["abcd", "", "x"]);
    }

    #[test]
    fn inserting_characters_shifts_the_rest_of_the_row() {
        let mut vt = Vt::new(7, 2);
        vt.feed("本語x".as_bytes());
        vt.feed(b"\r\x1b[2@");
        vt.feed("日".as_bytes());
        assert_eq!(vt.screen(), ["日本語x"]);
        assert_eq!(vt.cursor(), (0, 2));
    }

    #[test]
    fn erasing_and_moving_the_cursor() {
        let mut vt = Vt::new(6, 4);
        vt.feed(b"one\r\ntwo\r\nthree\x1b[1A\r\x1b[J");
        assert_eq!(vt.screen(), ["one"]);
        vt.feed(b"\x1b[4Gx\x1b[H\x1b[2J");
        assert!(vt.screen().is_empty());
        assert_eq!(vt.cursor(), (0, 0));
    }

    #[test]
    fn reflow_rewraps_lines_and_keeps_the_cursor_on_its_character() {
        let mut vt = Vt::new(8, 6);
        vt.feed(b"abcdefgh\r\nxy\r\n12345\x1b[3G");
        vt.resize(3, 6, true);
        assert_eq!(vt.screen(), ["abc", "def", "gh", "xy", "123", "45"]);
        assert_eq!(vt.cursor(), (4, 2));
        vt.resize(8, 6, true);
        assert_eq!(vt.screen(), ["abcdefgh", "xy", "12345"]);
        assert_eq!(vt.cursor(), (2, 2));
    }
}

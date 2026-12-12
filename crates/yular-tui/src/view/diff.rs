//! A line diff of two texts, for showing what an edit changes.
//!
//! The diff is the classic longest-common-subsequence one over lines. Edits
//! are small in practice; for very large texts, where the table would be
//! costly, the whole old text is shown removed and the whole new text added,
//! which is still correct, only less precise.

use crate::style::{Color, Line, Span, Style, truncate};

/// The largest `old lines × new lines` table computed; beyond it the diff
/// falls back to "all removed, all added".
const TABLE_LIMIT: usize = 250_000;
/// Unchanged lines kept around each change.
const CONTEXT: usize = 2;

const REMOVED: Style = Style::new().fg(Color::Danger);
const ADDED: Style = Style::new().fg(Color::Success);
const SAME: Style = Style::new().fg(Color::Muted);

/// What happened to one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// In both texts.
    Same,
    /// Only in the old text.
    Removed,
    /// Only in the new text.
    Added,
    /// Unchanged lines left out between two changes.
    Gap,
}

/// One row of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLine {
    /// What happened to the line.
    pub change: Change,
    /// The line, without its newline. Empty for a gap.
    pub text: String,
}

/// The diff of `old` and `new`, with unchanged lines far from any change
/// collapsed into gaps.
pub(crate) fn diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let full = if old.len().saturating_mul(new.len()) > TABLE_LIMIT {
        old.iter()
            .map(|text| (Change::Removed, *text))
            .chain(new.iter().map(|text| (Change::Added, *text)))
            .collect()
    } else {
        lcs_diff(&old, &new)
    };
    collapse(&full)
}

/// How many lines were added and removed.
pub(crate) fn counts(lines: &[DiffLine]) -> (usize, usize) {
    let added = lines.iter().filter(|l| l.change == Change::Added).count();
    let removed = lines.iter().filter(|l| l.change == Change::Removed).count();
    (added, removed)
}

fn lcs_diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Change, &'a str)> {
    // table[i][j]: the common subsequence length of old[i..] and new[j..].
    let columns = new.len() + 1;
    let mut table = vec![0usize; (old.len() + 1) * columns];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            table[i * columns + j] = if old[i] == new[j] {
                table[(i + 1) * columns + j + 1] + 1
            } else {
                table[(i + 1) * columns + j].max(table[i * columns + j + 1])
            };
        }
    }
    let mut out = Vec::with_capacity(old.len() + new.len());
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            out.push((Change::Same, old[i]));
            i += 1;
            j += 1;
        } else if table[(i + 1) * columns + j] >= table[i * columns + j + 1] {
            out.push((Change::Removed, old[i]));
            i += 1;
        } else {
            out.push((Change::Added, new[j]));
            j += 1;
        }
    }
    out.extend(old[i..].iter().map(|text| (Change::Removed, *text)));
    out.extend(new[j..].iter().map(|text| (Change::Added, *text)));
    out
}

/// Keeps changes and up to [`CONTEXT`] unchanged lines around each; longer
/// unchanged runs become one gap.
fn collapse(full: &[(Change, &str)]) -> Vec<DiffLine> {
    let near_change = |index: usize| {
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT + 1).min(full.len());
        full[start..end]
            .iter()
            .any(|(change, _)| *change != Change::Same)
    };
    let mut out: Vec<DiffLine> = Vec::new();
    for (index, (change, text)) in full.iter().enumerate() {
        if *change != Change::Same || near_change(index) {
            out.push(DiffLine {
                change: *change,
                text: (*text).to_owned(),
            });
        } else if out.last().is_some_and(|last| last.change != Change::Gap) {
            out.push(DiffLine {
                change: Change::Gap,
                text: String::new(),
            });
        }
    }
    if out.last().is_some_and(|last| last.change == Change::Gap) {
        out.pop();
    }
    out
}

/// The diff as lines at most `width` wide, each behind `indent`, showing at
/// most `max` rows; a longer diff ends with `more(hidden)`, the localised
/// "… +N lines".
pub(crate) fn render(
    lines: &[DiffLine],
    indent: &str,
    width: usize,
    max: usize,
    more: impl Fn(usize) -> String,
) -> Vec<Line> {
    let shown = if lines.len() > max {
        max.saturating_sub(1)
    } else {
        lines.len()
    };
    let mut out: Vec<Line> = lines[..shown]
        .iter()
        .map(|line| {
            let (sign, style) = match line.change {
                Change::Same => (" ", SAME),
                Change::Removed => ("-", REMOVED),
                Change::Added => ("+", ADDED),
                Change::Gap => ("…", SAME),
            };
            let mut row = Line::plain(indent);
            row.push(Span::styled(format!("{sign} {}", line.text), style));
            truncate(&row, width)
        })
        .collect();
    if shown < lines.len() {
        let hidden = lines.len() - shown;
        out.push(truncate(
            &Line::plain(indent).with(more(hidden), SAME),
            width,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signs(lines: &[DiffLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let sign = match line.change {
                    Change::Same => ' ',
                    Change::Removed => '-',
                    Change::Added => '+',
                    Change::Gap => '…',
                };
                format!("{sign}{}", line.text)
            })
            .collect()
    }

    #[test]
    fn a_changed_line_shows_as_removed_then_added() {
        assert_eq!(signs(&diff("a\nb\nc", "a\nB\nc")), [" a", "-b", "+B", " c"]);
        assert_eq!(counts(&diff("a\nb\nc", "a\nB\nc")), (1, 1));
    }

    #[test]
    fn far_unchanged_lines_collapse_into_a_gap() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\nx";
        let new = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\ny";
        assert_eq!(
            signs(&diff(old, new)),
            ["+0", " 1", " 2", "…", " 8", " 9", "-x", "+y"]
        );
    }

    #[test]
    fn huge_texts_fall_back_to_removed_then_added() {
        let old = "a\n".repeat(600);
        let new = "b\n".repeat(600);
        let lines = diff(&old, &new);
        assert_eq!(counts(&lines), (600, 600));
    }

    #[test]
    fn long_diffs_are_cut_with_a_count_and_never_too_wide() {
        let lines = diff("", &"a very long added line\n".repeat(30));
        let shown = render(&lines, "    ", 12, 5, |n| format!("+{n}"));
        assert_eq!(shown.len(), 5);
        assert_eq!(shown[4].text(), "    +26");
        assert!(shown.iter().all(|line| line.width() <= 12));
    }
}

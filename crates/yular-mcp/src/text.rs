//! Small text helpers shared by the tool layer and the diagnostics.

/// Replaces every character that could break a one-line display (control
/// characters, including newlines and escape sequences, and the Unicode line
/// and paragraph separators) with a space.
pub(crate) fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Cuts `text` to at most `max_chars` characters, marking the cut with `…`.
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        None => text.to_string(),
        Some((byte_index, _)) => {
            let mut cut = text[..byte_index].to_string();
            cut.push('…');
            cut
        }
    }
}

/// Text over `max_chars` characters keeps its first `head_chars` and its
/// last `max_chars - head_chars`, with a marker in place of the middle that
/// says how much was left out. The marker reads like the one the `shell`
/// tool uses, so the model sees one convention.
pub(crate) fn shorten_middle(text: &str, max_chars: usize, head_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let head_chars = head_chars.min(max_chars);
    let tail_chars = max_chars - head_chars;
    let tail_start_char = total - tail_chars;
    let omitted = tail_start_char - head_chars;
    let head_end = byte_index_of_char(text, head_chars);
    let tail_start = byte_index_of_char(text, tail_start_char);
    format!(
        "{}\n\n[... {omitted} characters omitted: the output was longer than {max_chars} characters ...]\n\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// The byte position where the character with this index starts.
fn byte_index_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte_index, _)| byte_index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_removes_every_kind_of_line_break_and_escape() {
        assert_eq!(
            single_line("a\nb\r\tc\u{1b}[31md\u{2028}e"),
            "a b  c [31md e"
        );
    }

    #[test]
    fn truncate_chars_marks_only_real_cuts() {
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("abcd", 3), "abc…");
        assert_eq!(truncate_chars("ééé", 2), "éé…");
    }

    #[test]
    fn shorten_middle_keeps_both_ends_and_counts_the_cut() {
        assert_eq!(shorten_middle("short", 10, 4), "short");
        let text = format!("{}{}{}", "h".repeat(4), "m".repeat(5), "t".repeat(6));
        let short = shorten_middle(&text, 10, 4);
        assert!(short.starts_with("hhhh\n"));
        assert!(short.ends_with("\ntttttt"));
        assert!(short.contains("[... 5 characters omitted"));
        assert!(!short.contains("hm") && !short.contains("mt"));
    }
}

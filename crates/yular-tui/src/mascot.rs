//! yular's mascot: a small horse's head wearing a halter, with the lead rope
//! hanging off it. ("Yular" is Turkish for halter.)
//!
//! ```text
//!    /\___/\
//!   (  o o  )
//!    \=====/~~.
//!     |. .|   )
//!      \_/   '
//! ```
//!
//! The halter band and the rope are in the accent colour, the eyes are bold,
//! and the head is in the terminal's own colour. Every line is padded to
//! [`WIDTH`], so text can be set beside the mascot.

use crate::style::{Color, Line, Span, Style};

/// The mascot's width in columns; every line is exactly this wide.
pub const WIDTH: usize = 13;

/// The mascot's height in lines.
pub const HEIGHT: usize = 5;

const HEAD: Style = Style::new();
const HALTER: Style = Style::new().fg(Color::Accent);
const EYES: Style = Style::new().bold();

/// The mascot's lines, top to bottom. With `blink` set its eyes are closed
/// (`- -` instead of `o o`), for a blink animation.
pub fn lines(blink: bool) -> Vec<Line> {
    let eyes = if blink { "- -" } else { "o o" };
    let rows: [&[(&str, Style)]; HEIGHT] = [
        &[("   /\\___/\\", HEAD)],
        &[("  (  ", HEAD), (eyes, EYES), ("  )", HEAD)],
        &[
            ("   \\", HEAD),
            ("=====", HALTER),
            ("/", HEAD),
            ("~~.", HALTER),
        ],
        &[("    |. .|   ", HEAD), (")", HALTER)],
        &[("     \\_/   ", HEAD), ("'", HALTER)],
    ];
    rows.iter()
        .map(|parts| {
            let mut line = Line::new();
            for (text, style) in parts.iter() {
                line.push(Span::styled(text, *style));
            }
            let pad = WIDTH.saturating_sub(line.width());
            line.push(Span::plain(" ".repeat(pad)));
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mascot_is_the_agreed_drawing() {
        let drawing: Vec<String> = lines(false)
            .iter()
            .map(|line| line.text().trim_end().to_owned())
            .collect();
        assert_eq!(
            drawing,
            [
                "   /\\___/\\",
                "  (  o o  )",
                "   \\=====/~~.",
                "    |. .|   )",
                "     \\_/   '",
            ]
        );
    }

    #[test]
    fn every_line_has_the_same_width() {
        for blink in [false, true] {
            let mascot = lines(blink);
            assert_eq!(mascot.len(), HEIGHT);
            for line in &mascot {
                assert_eq!(line.width(), WIDTH);
            }
        }
    }

    #[test]
    fn blinking_closes_the_eyes() {
        let open = lines(false);
        let closed = lines(true);
        assert!(open[1].text().contains("o o"));
        assert!(closed[1].text().contains("- -"));
        assert_eq!(open[0], closed[0]);
        assert_eq!(open[2..], closed[2..]);
    }

    #[test]
    fn the_halter_and_rope_are_in_the_accent_color() {
        let mascot = lines(false);
        let accented: Vec<&str> = mascot
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.style.fg == Color::Accent)
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(accented, ["=====", "~~.", ")", "'"]);
        let eyes = mascot[1].spans.iter().find(|span| span.text == "o o");
        assert_eq!(eyes.map(|span| span.style), Some(EYES));
    }

    #[test]
    fn the_mascot_is_plain_ascii() {
        for line in lines(false).iter().chain(&lines(true)) {
            assert!(line.text().is_ascii());
        }
    }
}

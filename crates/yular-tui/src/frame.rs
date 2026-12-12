//! One picture of the interface, ready to be painted.

use crate::style::Line;

/// What to show after one update.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    /// Finished lines to print into the scrollback above the live area, in
    /// order. They are printed once and never redrawn. Each line must already
    /// fit the width the frame was rendered for.
    pub commit: Vec<Line>,
    /// The live area at the bottom of the screen, redrawn on every frame. Each
    /// line must already fit the width the frame was rendered for.
    pub live: Vec<Line>,
    /// Where the terminal's cursor goes: the row within `live` and the column.
    /// `None` hides the cursor.
    pub cursor: Option<(usize, usize)>,
}

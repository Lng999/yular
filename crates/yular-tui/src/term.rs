//! The terminal driver: the one layer of the interface that talks to the
//! terminal.
//!
//! Everything else in this crate turns data into [`Frame`](crate::frame::Frame)s
//! without touching the terminal. This module puts them on the screen and
//! reads the keyboard:
//!
//! - [`Painter`] paints frames inline, in the normal screen: committed lines go
//!   into the scrollback once, and the live area at the bottom is erased and
//!   redrawn on every frame.
//! - [`TerminalGuard`] switches the terminal into raw mode with bracketed
//!   paste, and puts everything back when it is dropped, when the interface is
//!   suspended, and when the program panics.
//! - [`InputStream`] reads the terminal's events as [`Input`](crate::input::Input)s;
//!   [`map_event`] is the pure translation behind it.
//! - [`size`], [`is_interactive`] and [`colors_enabled`] answer the questions
//!   asked before the interface starts.
//!
//! The order of calls in an interactive session:
//!
//! 1. [`is_interactive`] decides whether to start the interface at all.
//! 2. [`TerminalGuard::enter`], then [`Painter::new`] on stdout with
//!    [`colors_enabled`], and [`InputStream::new`].
//! 3. [`Painter::paint`] after every change, with the size from [`size`] or the
//!    latest [`Input::Resize`](crate::input::Input::Resize).
//!    [`Painter::refresh`] when the user asks for a redraw (Ctrl+L).
//! 4. To hand the terminal to something else for a while: [`Painter::clear`],
//!    [`TerminalGuard::suspend`], … , [`TerminalGuard::resume`], then
//!    [`Painter::paint`] again.
//! 5. At the end: a last [`Painter::paint`] that commits whatever should stay
//!    in the scrollback, [`Painter::finish`], then drop the guard.

mod events;
mod guard;
mod painter;
#[cfg(test)]
pub(crate) mod vt;

use std::ffi::OsStr;
use std::io::{self, IsTerminal};

pub use events::{InputStream, map_event};
pub use guard::TerminalGuard;
pub use painter::Painter;

/// The terminal's size as `(columns, rows)`.
pub fn size() -> io::Result<(u16, u16)> {
    crossterm::terminal::size()
}

/// Whether both stdin and stdout are terminals, which the interactive
/// interface needs: it reads keys from one and paints on the other. When
/// either is redirected, run without the interface.
pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Whether to paint in colour, judged from the environment: not when
/// `NO_COLOR` is set to anything but the empty string
/// (<https://no-color.org>), and not when `TERM` is `dumb`.
pub fn colors_enabled() -> bool {
    colors_from(
        std::env::var_os("NO_COLOR").as_deref(),
        std::env::var_os("TERM").as_deref(),
    )
}

/// The decision behind [`colors_enabled`], from the two variables' values.
fn colors_from(no_color: Option<&OsStr>, term: Option<&OsStr>) -> bool {
    let no_color = no_color.is_some_and(|value| !value.is_empty());
    let dumb = term.is_some_and(|value| value == "dumb");
    !no_color && !dumb
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(value: &str) -> Option<&OsStr> {
        Some(OsStr::new(value))
    }

    #[test]
    fn colors_are_on_when_neither_variable_says_otherwise() {
        assert!(colors_from(None, None));
        assert!(colors_from(None, os("xterm-256color")));
    }

    #[test]
    fn a_non_empty_no_color_turns_colors_off() {
        assert!(!colors_from(os("1"), None));
        assert!(!colors_from(os("anything"), os("xterm")));
    }

    #[test]
    fn an_empty_no_color_is_ignored() {
        assert!(colors_from(os(""), os("xterm")));
    }

    #[test]
    fn a_dumb_terminal_gets_no_colors() {
        assert!(!colors_from(None, os("dumb")));
    }
}

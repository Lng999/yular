//! Terminal user interface.
//!
//! The interface runs inline, in the terminal's normal screen: finished output
//! is printed into the scrollback, and only a small live area at the bottom
//! (the reply still arriving, the input box, the status bar) is redrawn. To
//! redraw it exactly, the interface must know how many rows everything takes,
//! so it is built on pure layers that turn data and a width into lines and
//! never touch the terminal:
//!
//! - [`style`]: styled text ([`Line`], [`Span`], [`Style`], [`Color`]), display
//!   width, wrapping, truncation and ANSI output.
//! - [`editor`]: the input box as a state machine, with history and layout.
//! - [`markdown`]: model replies from Markdown to lines.
//! - [`mascot`]: yular's mascot.
//! - [`input`]: what the person at the keyboard did, independent of the
//!   terminal library.
//! - [`frame`]: one picture of the interface, ready to be painted.
//!
//! On top of them sits the interface itself, still without touching the
//! terminal:
//!
//! - [`app`]: the state machine. It takes keys, protocol events, host results
//!   and the time, and gives back effects (work for the run loop) and frames.
//!   Its module documentation is the contract the run loop follows.
//! - [`host`]: what the interface needs from the program around it (opening
//!   sessions, signing in, settings), as the [`Host`] trait.
//! - [`slash`]: the slash commands.
//! - [`i18n`]: the interface languages and every text it shows.
//!
//! The view, which turns the state into lines, is internal to the crate.
//!
//! Under all of that sits:
//!
//! - [`term`]: the one layer that does touch the terminal: it paints frames,
//!   switches raw mode on and off, and reads the keyboard as [`input`]s.
//!
//! And [`run`] ties it all together: it takes over the terminal and runs the
//! interface until the user leaves it.

pub mod app;
pub mod editor;
pub mod frame;
pub mod host;
pub mod i18n;
pub mod input;
pub mod markdown;
pub mod mascot;
mod run;
pub mod slash;
pub mod style;
pub mod term;
mod view;

pub use app::{App, Effect};
pub use host::Host;
pub use i18n::Language;
pub use run::run;

pub use style::{Color, Line, Span, Style};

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

pub mod editor;
pub mod frame;
pub mod input;
pub mod markdown;
pub mod mascot;
pub mod style;

pub use style::{Color, Line, Span, Style};

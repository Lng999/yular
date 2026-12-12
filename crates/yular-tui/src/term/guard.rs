//! Raw mode and the other terminal modes, switched on and reliably back off.

use std::io::{self, Write};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{execute, terminal};

/// Whether the terminal is in the interface's modes now. The state is global
/// because the terminal is: the panic hook has to see it too.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Whether keyboard enhancement flags were pushed and must be popped.
static ENHANCED: AtomicBool = AtomicBool::new(false);
/// Installs the panic hook once per process.
static PANIC_HOOK: Once = Once::new();

/// Ends a synchronized update, resets text attributes and shows the cursor:
/// whatever state a paint may have been interrupted in.
const RESET_SCREEN_STATE: &[u8] = b"\x1b[?2026l\x1b[0m\x1b[?25h";

/// Keeps the terminal in the modes the interface needs, and puts it back.
///
/// [`enter`](Self::enter) switches to raw mode (keys arrive one by one,
/// unechoed, Ctrl+C included), turns on bracketed paste (pasted text arrives
/// as one [`Input::Paste`](crate::input::Input::Paste)), and, where the
/// terminal supports the kitty keyboard protocol, asks it to report keys
/// unambiguously so that Shift+Enter differs from Enter. The Windows console
/// reports modifiers on its own and needs no such request.
///
/// Everything is put back when the guard is dropped, by
/// [`restore`](Self::restore) and [`suspend`](Self::suspend), and when the
/// program panics: a panic hook restores the terminal before the panic
/// message is printed, so the message is readable. Restoring twice does
/// nothing the second time. The hook wraps the hook that was set when the
/// first guard was entered; a hook set later replaces it.
///
/// Only one guard should exist at a time.
///
/// On Windows, entering also makes sure the console interprets ANSI escape
/// sequences, which the [`Painter`](super::Painter) writes; entering fails on
/// a console too old to do so.
#[derive(Debug)]
pub struct TerminalGuard {
    _private: (),
}

impl TerminalGuard {
    /// Switches the terminal into the interface's modes.
    pub fn enter() -> io::Result<Self> {
        install_panic_hook();
        activate()?;
        Ok(TerminalGuard { _private: () })
    }

    /// Puts the terminal back as it was, for something else to use it (a
    /// shell command, a sign-in prompt) until [`resume`](Self::resume).
    pub fn suspend(&mut self) -> io::Result<()> {
        deactivate(false)
    }

    /// Switches back into the interface's modes after
    /// [`suspend`](Self::suspend).
    pub fn resume(&mut self) -> io::Result<()> {
        activate()
    }

    /// Puts the terminal back as it was, reporting any error; dropping the
    /// guard does the same and ignores errors.
    pub fn restore(&mut self) -> io::Result<()> {
        deactivate(false)
    }

    /// Whether the terminal is in the interface's modes now.
    pub fn is_active(&self) -> bool {
        ACTIVE.load(Ordering::SeqCst)
    }

    /// Whether the terminal was asked to report keys unambiguously (the kitty
    /// keyboard protocol), so that Shift+Enter can be told from Enter. On
    /// Windows this is `false`, yet Shift+Enter is still reported.
    pub fn keyboard_enhanced(&self) -> bool {
        ENHANCED.load(Ordering::SeqCst)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = deactivate(false);
    }
}

/// Wraps the current panic hook with one that restores the terminal first.
fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = deactivate(true);
            previous(info);
        }));
    });
}

/// Switches the modes on, unless they are on already. On failure, whatever
/// was switched on is switched off again.
fn activate() -> io::Result<()> {
    ensure_ansi()?;
    if ACTIVE.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let result = switch_on();
    if result.is_err() {
        let _ = deactivate(false);
    }
    result
}

fn switch_on() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnableBracketedPaste)?;
    // Asks the terminal and waits for its answer, so it needs raw mode.
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        ENHANCED.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// Switches the modes off, unless they are off already. All steps are tried
/// even if one fails; the first error is returned. After a panic the cursor
/// also moves to a fresh row and the rest of the screen is erased, so the
/// panic message starts on a clean row instead of inside the live area.
fn deactivate(panicking: bool) -> io::Result<()> {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    let mut out = io::stdout();
    let mut result = Ok(());
    if ENHANCED.swap(false, Ordering::SeqCst) {
        keep_first_error(&mut result, execute!(out, PopKeyboardEnhancementFlags));
    }
    keep_first_error(&mut result, execute!(out, DisableBracketedPaste));
    keep_first_error(&mut result, out.write_all(RESET_SCREEN_STATE));
    if panicking {
        keep_first_error(&mut result, out.write_all(b"\r\n\x1b[J"));
    }
    keep_first_error(&mut result, out.flush());
    keep_first_error(&mut result, terminal::disable_raw_mode());
    result
}

fn keep_first_error(result: &mut io::Result<()>, next: io::Result<()>) {
    if result.is_ok() {
        *result = next;
    }
}

/// Makes sure the console interprets ANSI escape sequences. On Windows this
/// turns on virtual terminal processing for stdout (once per process); other
/// terminals always do.
fn ensure_ansi() -> io::Result<()> {
    #[cfg(windows)]
    if !crossterm::ansi_support::supports_ansi() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this console does not support ANSI escape sequences \
             (Windows 10 or later is needed)",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_a_terminal_that_was_never_entered_does_nothing() {
        assert!(!ACTIVE.load(Ordering::SeqCst));
        assert!(deactivate(false).is_ok());
        assert!(deactivate(true).is_ok());
    }

    #[test]
    fn the_first_error_is_kept() {
        let mut result = Ok(());
        keep_first_error(&mut result, Ok(()));
        keep_first_error(&mut result, Err(io::Error::other("first")));
        keep_first_error(&mut result, Err(io::Error::other("second")));
        assert_eq!(result.expect_err("error").to_string(), "first");
    }

    /// Runs only on a real terminal (`cargo test -- --ignored` in a console
    /// window): enters and leaves the modes, paints, and suspends and resumes.
    #[test]
    #[ignore = "needs a real terminal"]
    fn the_modes_switch_on_and_off_on_a_real_terminal() {
        use crate::frame::Frame;
        use crate::style::Line;
        use crate::term::{InputStream, Painter, is_interactive, size};

        if !is_interactive() {
            eprintln!("skipped: stdin and stdout are not both terminals");
            return;
        }
        let (width, height) = size().expect("size");
        assert!(width > 0 && height > 0);
        let mut guard = TerminalGuard::enter().expect("enter");
        assert!(guard.is_active());
        assert!(terminal::is_raw_mode_enabled().expect("raw mode"));
        let input = InputStream::new();
        let mut painter = Painter::new(io::stdout(), true);
        let frame = Frame {
            commit: vec![Line::plain("committed by the smoke test")],
            live: vec![Line::plain("live 1"), Line::plain("> ")],
            cursor: Some((1, 2)),
        };
        painter.paint(&frame, width, height).expect("paint");
        painter.clear().expect("clear");
        guard.suspend().expect("suspend");
        assert!(!terminal::is_raw_mode_enabled().expect("raw mode"));
        guard.suspend().expect("suspending twice");
        guard.resume().expect("resume");
        assert!(terminal::is_raw_mode_enabled().expect("raw mode"));
        painter.paint(&frame, width, height).expect("paint again");
        painter.finish().expect("finish");
        drop(input);
        guard.restore().expect("restore");
        guard.restore().expect("restoring twice");
        assert!(!terminal::is_raw_mode_enabled().expect("raw mode"));
        drop(guard);
    }
}

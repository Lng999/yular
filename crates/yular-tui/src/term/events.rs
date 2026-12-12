//! The terminal's events as [`Input`]s.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use crossterm::event::{
    Event, EventStream, KeyCode as TermKeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::Stream;

use crate::input::{Input, Key, KeyCode};

/// The terminal's input as a stream of [`Input`]s, for `tokio::select!` and
/// the like.
///
/// Events are read by `crossterm` on a thread of its own. Key releases, focus
/// changes and mouse events are left out; see [`map_event`]. The stream ends
/// when the terminal's input does, and yields an error when reading fails.
///
/// Pasted text arrives as one [`Input::Paste`] where the terminal supports
/// bracketed paste and [`TerminalGuard`](super::TerminalGuard) has turned it
/// on. On Windows, `crossterm` reads the console's key events instead, so a
/// paste arrives as keys there, newlines as Enter.
#[derive(Debug)]
pub struct InputStream {
    events: EventStream,
}

impl InputStream {
    /// Starts reading the terminal's input. Create one per session; two
    /// streams would compete for the same events.
    pub fn new() -> Self {
        InputStream {
            events: EventStream::new(),
        }
    }
}

impl Default for InputStream {
    fn default() -> Self {
        InputStream::new()
    }
}

impl Stream for InputStream {
    type Item = io::Result<Input>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match Pin::new(&mut self.events).poll_next(cx) {
                Poll::Ready(Some(Ok(event))) => {
                    if let Some(input) = map_event(event) {
                        return Poll::Ready(Some(Ok(input)));
                    }
                }
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Translates one `crossterm` event into an [`Input`], or `None` for events
/// the interface ignores.
///
/// - Key presses and repeats become [`Input::Key`]; releases (which Windows
///   and the kitty keyboard protocol report) are dropped. Ctrl+C is an
///   ordinary key, `Key { code: Char('c'), ctrl: true, .. }`: deciding what it
///   does is not the driver's job.
/// - For character keys, `shift` is always `false`: the character carries the
///   shift already (`'A'`, `'?'`), so `Key::char('A')` matches however the
///   terminal reported it. Ctrl+Alt together with a character that is not an
///   ASCII letter or digit is taken for AltGr, which Windows reports as
///   Ctrl+Alt (`@` on a Turkish keyboard is AltGr+Q), and becomes the plain
///   character.
/// - Shift+Tab becomes [`KeyCode::BackTab`] without `shift`, however it was
///   reported. Ctrl+Space, which some terminals send as a NUL byte, becomes
///   `Char(' ')` with `ctrl`.
/// - Keys the interface has no use for (Insert, Caps Lock, media keys,
///   modifiers alone) are dropped, as are focus and mouse events.
/// - Pastes and resizes pass through.
pub fn map_event(event: Event) -> Option<Input> {
    match event {
        Event::Key(key) => map_key(key).map(Input::Key),
        Event::Paste(text) => Some(Input::Paste(text)),
        Event::Resize(width, height) => Some(Input::Resize { width, height }),
        Event::FocusGained | Event::FocusLost | Event::Mouse(_) => None,
    }
}

fn map_key(event: KeyEvent) -> Option<Key> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let modifiers = event.modifiers;
    let mut ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let mut alt = modifiers.contains(KeyModifiers::ALT);
    let mut shift = modifiers.contains(KeyModifiers::SHIFT);
    let code = match event.code {
        TermKeyCode::Char(c) => {
            shift = false;
            if ctrl && alt && !c.is_ascii_alphanumeric() {
                ctrl = false;
                alt = false;
            }
            KeyCode::Char(c)
        }
        TermKeyCode::Null => {
            ctrl = true;
            shift = false;
            KeyCode::Char(' ')
        }
        TermKeyCode::Tab if shift => {
            shift = false;
            KeyCode::BackTab
        }
        TermKeyCode::BackTab => {
            shift = false;
            KeyCode::BackTab
        }
        TermKeyCode::Enter => KeyCode::Enter,
        TermKeyCode::Tab => KeyCode::Tab,
        TermKeyCode::Backspace => KeyCode::Backspace,
        TermKeyCode::Delete => KeyCode::Delete,
        TermKeyCode::Esc => KeyCode::Esc,
        TermKeyCode::Left => KeyCode::Left,
        TermKeyCode::Right => KeyCode::Right,
        TermKeyCode::Up => KeyCode::Up,
        TermKeyCode::Down => KeyCode::Down,
        TermKeyCode::Home => KeyCode::Home,
        TermKeyCode::End => KeyCode::End,
        TermKeyCode::PageUp => KeyCode::PageUp,
        TermKeyCode::PageDown => KeyCode::PageDown,
        TermKeyCode::F(n) => KeyCode::F(n),
        _ => return None,
    };
    Some(Key {
        code,
        ctrl,
        alt,
        shift,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{MouseEvent, MouseEventKind};

    fn key(code: TermKeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Press,
        ))
    }

    fn mapped(code: TermKeyCode, modifiers: KeyModifiers) -> Option<Input> {
        map_event(key(code, modifiers))
    }

    #[test]
    fn presses_and_repeats_pass_and_releases_are_dropped() {
        let press = KeyEvent::new_with_kind(
            TermKeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        let repeat = KeyEvent::new_with_kind(
            TermKeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        );
        let release = KeyEvent::new_with_kind(
            TermKeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(
            map_event(Event::Key(press)),
            Some(Input::Key(Key::char('a')))
        );
        assert_eq!(
            map_event(Event::Key(repeat)),
            Some(Input::Key(Key::char('a')))
        );
        assert_eq!(map_event(Event::Key(release)), None);
    }

    #[test]
    fn ctrl_c_is_an_ordinary_key() {
        assert_eq!(
            mapped(TermKeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(Input::Key(Key::ctrl('c')))
        );
    }

    #[test]
    fn shift_enter_differs_from_enter() {
        assert_eq!(
            mapped(TermKeyCode::Enter, KeyModifiers::NONE),
            Some(Input::Key(Key::plain(KeyCode::Enter)))
        );
        assert_eq!(
            mapped(TermKeyCode::Enter, KeyModifiers::SHIFT),
            Some(Input::Key(Key::shift(KeyCode::Enter)))
        );
    }

    #[test]
    fn alt_and_an_arrow_keep_alt() {
        assert_eq!(
            mapped(TermKeyCode::Left, KeyModifiers::ALT),
            Some(Input::Key(Key::alt(KeyCode::Left)))
        );
        assert_eq!(
            mapped(TermKeyCode::Char('b'), KeyModifiers::ALT),
            Some(Input::Key(Key::alt(KeyCode::Char('b'))))
        );
    }

    #[test]
    fn shift_tab_is_back_tab_however_it_is_reported() {
        let back_tab = Some(Input::Key(Key::plain(KeyCode::BackTab)));
        assert_eq!(mapped(TermKeyCode::BackTab, KeyModifiers::SHIFT), back_tab);
        assert_eq!(mapped(TermKeyCode::BackTab, KeyModifiers::NONE), back_tab);
        assert_eq!(mapped(TermKeyCode::Tab, KeyModifiers::SHIFT), back_tab);
        assert_eq!(
            mapped(TermKeyCode::Tab, KeyModifiers::NONE),
            Some(Input::Key(Key::plain(KeyCode::Tab)))
        );
    }

    #[test]
    fn a_shifted_character_carries_the_shift_itself() {
        assert_eq!(
            mapped(TermKeyCode::Char('A'), KeyModifiers::SHIFT),
            Some(Input::Key(Key::char('A')))
        );
    }

    #[test]
    fn altgr_characters_reported_as_ctrl_alt_are_plain_characters() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(
            mapped(TermKeyCode::Char('@'), altgr),
            Some(Input::Key(Key::char('@')))
        );
        let ctrl_alt_x = mapped(TermKeyCode::Char('x'), altgr);
        assert_eq!(
            ctrl_alt_x,
            Some(Input::Key(Key {
                code: KeyCode::Char('x'),
                ctrl: true,
                alt: true,
                shift: false,
            }))
        );
    }

    #[test]
    fn ctrl_space_sent_as_nul_is_ctrl_and_space() {
        assert_eq!(
            mapped(TermKeyCode::Null, KeyModifiers::NONE),
            Some(Input::Key(Key::ctrl(' ')))
        );
    }

    #[test]
    fn named_keys_and_function_keys_map_one_to_one() {
        let pairs = [
            (TermKeyCode::Backspace, KeyCode::Backspace),
            (TermKeyCode::Delete, KeyCode::Delete),
            (TermKeyCode::Esc, KeyCode::Esc),
            (TermKeyCode::Right, KeyCode::Right),
            (TermKeyCode::Up, KeyCode::Up),
            (TermKeyCode::Down, KeyCode::Down),
            (TermKeyCode::Home, KeyCode::Home),
            (TermKeyCode::End, KeyCode::End),
            (TermKeyCode::PageUp, KeyCode::PageUp),
            (TermKeyCode::PageDown, KeyCode::PageDown),
            (TermKeyCode::F(5), KeyCode::F(5)),
        ];
        for (from, to) in pairs {
            assert_eq!(
                mapped(from, KeyModifiers::NONE),
                Some(Input::Key(Key::plain(to)))
            );
        }
        assert_eq!(
            mapped(TermKeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            Some(Input::Key(Key {
                code: KeyCode::Up,
                ctrl: true,
                alt: false,
                shift: true,
            }))
        );
    }

    #[test]
    fn keys_without_a_use_are_dropped() {
        assert_eq!(mapped(TermKeyCode::Insert, KeyModifiers::NONE), None);
        assert_eq!(mapped(TermKeyCode::CapsLock, KeyModifiers::NONE), None);
    }

    #[test]
    fn pastes_and_resizes_pass_through() {
        assert_eq!(
            map_event(Event::Paste("line one\nline two".to_owned())),
            Some(Input::Paste("line one\nline two".to_owned()))
        );
        assert_eq!(
            map_event(Event::Resize(120, 40)),
            Some(Input::Resize {
                width: 120,
                height: 40
            })
        );
    }

    #[test]
    fn focus_and_mouse_events_are_dropped() {
        assert_eq!(map_event(Event::FocusGained), None);
        assert_eq!(map_event(Event::FocusLost), None);
        let mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(map_event(Event::Mouse(mouse)), None);
    }
}

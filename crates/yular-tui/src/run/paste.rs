//! Telling a paste from typing where the terminal cannot.
//!
//! With bracketed paste, a terminal hands pasted text over as one
//! [`Input::Paste`]. The Windows console cannot: `crossterm` reads its key
//! events, so pasted text arrives one key at a time and each newline as an
//! Enter, which would send the first line of a multi-line paste on its own.
//!
//! What gives a paste away is its speed. The console has every key of it at
//! once, so the keys arrive microseconds apart; a person's keys are tens of
//! milliseconds apart even when typing fast, and auto-repeat is slower still.
//! [`PasteDetector`] holds back the keys that could be text (characters,
//! Enter, Tab) for a moment. If more of them follow within [`BURST_GAP`] they
//! form a burst; a burst of at least [`MIN_PASTE_CHARS`] characters becomes
//! one [`Input::Paste`] with its Enters as newlines, and anything shorter is
//! handed on as the keys it was. A lone key is delayed by at most
//! [`BURST_GAP`], too little to notice.
//!
//! A large paste may reach the console in several chunks. Keys that start
//! within [`PASTE_TAIL`] of the end of a paste continue it, so an Enter that
//! happens to start the next chunk is still a newline.
//!
//! The detector is pure: it is given the time with every call, and says when
//! it next needs to be asked ([`PasteDetector::deadline`]).

use std::time::{Duration, Instant};

use crate::input::{Input, Key, KeyCode};

/// Keys closer together than this belong to one burst.
pub(crate) const BURST_GAP: Duration = Duration::from_millis(15);
/// The fewest characters (newlines included) a burst needs to be a paste.
/// Two keys can come close together when typing fast (one pressed before the
/// other is released); three in a row that fast do not.
pub(crate) const MIN_PASTE_CHARS: usize = 3;
/// A burst that starts this soon after a paste ended continues it.
pub(crate) const PASTE_TAIL: Duration = Duration::from_millis(60);

/// Gathers keys that arrive in a burst into pastes; see the module
/// documentation.
#[derive(Debug)]
pub(crate) struct PasteDetector {
    enabled: bool,
    /// The keys held back, in order.
    held: Vec<Key>,
    /// The same keys as text.
    text: String,
    /// When the last held key arrived.
    last: Option<Instant>,
    /// The held keys follow a paste closely, so they are pasted too.
    continues_paste: bool,
    /// When the last key of the last paste arrived.
    paste_ended: Option<Instant>,
}

impl PasteDetector {
    /// A detector; when not `enabled` it hands every input on at once.
    pub(crate) fn new(enabled: bool) -> Self {
        PasteDetector {
            enabled,
            held: Vec::new(),
            text: String::new(),
            last: None,
            continues_paste: false,
            paste_ended: None,
        }
    }

    /// Takes one input that arrived at `now`, and returns what to hand to the
    /// app now, in order: possibly nothing (the input is held back), possibly
    /// earlier inputs that are settled now.
    pub(crate) fn push(&mut self, input: Input, now: Instant) -> Vec<Input> {
        if !self.enabled {
            return vec![input];
        }
        let Some((key, c)) = text_key(&input) else {
            let mut out = self.flush();
            out.push(input);
            return out;
        };
        let joins = !self.held.is_empty()
            && self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) <= BURST_GAP);
        let mut out = Vec::new();
        if !joins {
            out = self.flush();
            self.continues_paste = self
                .paste_ended
                .is_some_and(|ended| now.saturating_duration_since(ended) <= PASTE_TAIL);
        }
        self.held.push(key);
        self.text.push(c);
        self.last = Some(now);
        out
    }

    /// When the held keys are settled if nothing else arrives, or `None` if
    /// nothing is held.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.held.is_empty() {
            return None;
        }
        self.last.map(|last| last + BURST_GAP)
    }

    /// Settles the held keys if their deadline has passed at `now`.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Input> {
        match self.deadline() {
            Some(deadline) if deadline <= now => self.flush(),
            _ => Vec::new(),
        }
    }

    /// Settles the held keys now: one paste, or the keys themselves.
    pub(crate) fn flush(&mut self) -> Vec<Input> {
        if self.held.is_empty() {
            return Vec::new();
        }
        let held = std::mem::take(&mut self.held);
        let text = std::mem::take(&mut self.text);
        let last = self.last.take();
        if self.continues_paste || text.chars().count() >= MIN_PASTE_CHARS {
            self.paste_ended = last;
            vec![Input::Paste(text)]
        } else {
            self.paste_ended = None;
            held.into_iter().map(Input::Key).collect()
        }
    }
}

/// The key, and the text it stands for in a paste, if it could be part of
/// pasted text: a character, Enter or Tab, without Ctrl or Alt.
fn text_key(input: &Input) -> Option<(Key, char)> {
    let Input::Key(key) = input else {
        return None;
    };
    if key.ctrl || key.alt {
        return None;
    }
    let c = match key.code {
        KeyCode::Char(c) => c,
        KeyCode::Enter if !key.shift => '\n',
        KeyCode::Tab if !key.shift => '\t',
        _ => return None,
    };
    Some((*key, c))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Duration = Duration::from_micros(200);
    /// A quick typist: well apart, but faster than auto-repeat.
    const TYPING: Duration = Duration::from_millis(45);

    fn enter() -> Input {
        Input::Key(Key::plain(KeyCode::Enter))
    }

    fn char(c: char) -> Input {
        Input::Key(Key::char(c))
    }

    /// Feeds `inputs` `gap` apart starting at `start`, then lets every
    /// deadline pass; returns everything handed on.
    fn feed(
        detector: &mut PasteDetector,
        start: Instant,
        gap: Duration,
        inputs: &[Input],
    ) -> (Vec<Input>, Instant) {
        let mut out = Vec::new();
        let mut now = start;
        for input in inputs {
            out.extend(detector.expire(now));
            out.extend(detector.push(input.clone(), now));
            now += gap;
        }
        let end = detector.deadline().unwrap_or(now).max(now);
        out.extend(detector.expire(end));
        (out, end)
    }

    fn keys(text: &str) -> Vec<Input> {
        text.chars()
            .map(|c| if c == '\n' { enter() } else { char(c) })
            .collect()
    }

    #[test]
    fn an_enter_inside_a_burst_is_a_newline_of_one_paste() {
        let mut detector = PasteDetector::new(true);
        let (out, _) = feed(
            &mut detector,
            Instant::now(),
            FAST,
            &keys("first line\nsecond"),
        );
        assert_eq!(out, [Input::Paste("first line\nsecond".to_owned())]);
    }

    #[test]
    fn a_lone_enter_is_handed_on_as_enter_after_the_short_gap() {
        let mut detector = PasteDetector::new(true);
        let start = Instant::now();
        assert!(detector.push(enter(), start).is_empty());
        assert_eq!(detector.deadline(), Some(start + BURST_GAP));
        assert!(detector.expire(start + BURST_GAP / 2).is_empty());
        assert_eq!(detector.expire(start + BURST_GAP), [enter()]);
        assert_eq!(detector.deadline(), None);
    }

    #[test]
    fn slow_typing_is_handed_on_key_by_key() {
        let mut detector = PasteDetector::new(true);
        let (out, _) = feed(&mut detector, Instant::now(), TYPING, &keys("fix it\n"));
        assert_eq!(out, keys("fix it\n"));
    }

    #[test]
    fn two_keys_pressed_close_together_stay_keys() {
        let mut detector = PasteDetector::new(true);
        let (out, _) = feed(&mut detector, Instant::now(), FAST, &keys("o\n"));
        assert_eq!(out, keys("o\n"));
    }

    #[test]
    fn any_other_input_settles_the_held_keys_first() {
        let mut detector = PasteDetector::new(true);
        let now = Instant::now();
        assert!(detector.push(char('a'), now).is_empty());
        let escape = Input::Key(Key::plain(KeyCode::Esc));
        assert_eq!(
            detector.push(escape.clone(), now + FAST),
            [char('a'), escape]
        );
        let ctrl_c = Input::Key(Key::ctrl('c'));
        for c in "abc".chars() {
            assert!(detector.push(char(c), now).is_empty());
        }
        assert_eq!(
            detector.push(ctrl_c.clone(), now),
            [Input::Paste("abc".to_owned()), ctrl_c]
        );
    }

    #[test]
    fn a_chunk_that_follows_a_paste_closely_continues_it() {
        let mut detector = PasteDetector::new(true);
        let (out, end) = feed(&mut detector, Instant::now(), FAST, &keys("one\ntwo"));
        assert_eq!(out, [Input::Paste("one\ntwo".to_owned())]);
        // The next chunk begins with the newline, a moment later.
        let (out, end) = feed(
            &mut detector,
            end + Duration::from_millis(20),
            FAST,
            &keys("\n"),
        );
        assert_eq!(out, [Input::Paste("\n".to_owned())]);
        // Long after the paste, Enter is Enter again.
        let (out, _) = feed(
            &mut detector,
            end + Duration::from_secs(1),
            FAST,
            &keys("\n"),
        );
        assert_eq!(out, keys("\n"));
    }

    #[test]
    fn tabs_and_shifted_characters_are_pasted_as_text() {
        let mut detector = PasteDetector::new(true);
        let inputs = vec![
            char('A'),
            Input::Key(Key::plain(KeyCode::Tab)),
            char('?'),
            enter(),
        ];
        let (out, _) = feed(&mut detector, Instant::now(), FAST, &inputs);
        assert_eq!(out, [Input::Paste("A\t?\n".to_owned())]);
    }

    #[test]
    fn a_lone_tab_stays_a_tab() {
        let mut detector = PasteDetector::new(true);
        let tab = Input::Key(Key::plain(KeyCode::Tab));
        let (out, _) = feed(
            &mut detector,
            Instant::now(),
            FAST,
            std::slice::from_ref(&tab),
        );
        assert_eq!(out, [tab]);
    }

    #[test]
    fn a_disabled_detector_holds_nothing_back() {
        let mut detector = PasteDetector::new(false);
        let now = Instant::now();
        for input in keys("ab\n") {
            assert_eq!(detector.push(input.clone(), now), [input]);
        }
        assert_eq!(detector.deadline(), None);
    }
}

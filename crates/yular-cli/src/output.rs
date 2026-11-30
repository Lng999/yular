//! Writing to the terminal: the model's text to stdout, everything else to
//! stderr.
//!
//! Both streams usually end up in the same terminal window, so the order of
//! writes matters. All writes go through one [`Printer`], which flushes after
//! every write so nothing sits in a buffer while something else is printed.

use std::io::Write;
use std::sync::{Mutex, MutexGuard};

use yular_core::EventSink;
use yular_protocol::AgentEvent;

use crate::text;

/// The single place where the command line writes output.
pub struct Printer {
    // One lock around both streams, so a write to one can never interleave
    // with a write to the other.
    state: Mutex<PrinterState>,
}

struct PrinterState {
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
    /// Whether the model's text so far ends in the middle of a line.
    stdout_mid_line: bool,
}

impl Printer {
    /// A printer for the process's real stdout and stderr.
    pub fn stdio() -> Self {
        Self::new(Box::new(std::io::stdout()), Box::new(std::io::stderr()))
    }

    /// A printer for any two writers, so tests can capture what is printed.
    pub fn new(stdout: Box<dyn Write + Send>, stderr: Box<dyn Write + Send>) -> Self {
        Self {
            state: Mutex::new(PrinterState {
                stdout,
                stderr,
                stdout_mid_line: false,
            }),
        }
    }

    /// Writes a piece of the model's answer to stdout, as it arrives.
    pub fn text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut state = self.lock();
        // Write errors (for example a closed pipe) are ignored: there is
        // nowhere better to report them, and the turn itself is unaffected.
        let _ = state.stdout.write_all(text.as_bytes());
        let _ = state.stdout.flush();
        state.stdout_mid_line = !text.ends_with('\n');
    }

    /// Writes a full line to stderr.
    pub fn line(&self, line: &str) {
        let mut state = self.lock();
        state.end_stdout_line();
        let _ = writeln!(state.stderr, "{line}");
        let _ = state.stderr.flush();
    }

    /// Writes a question to stderr, leaving the cursor after it for the answer.
    pub fn prompt(&self, prompt: &str) {
        let mut state = self.lock();
        state.end_stdout_line();
        let _ = write!(state.stderr, "{prompt}");
        let _ = state.stderr.flush();
    }

    fn lock(&self) -> MutexGuard<'_, PrinterState> {
        // A panic while printing cannot leave the state inconsistent in any way
        // that matters, so a poisoned lock is simply used anyway.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl PrinterState {
    /// If the model's text stopped mid-line, finishes that line, so that the
    /// next stderr line starts at the left edge instead of after the text.
    fn end_stdout_line(&mut self) {
        if self.stdout_mid_line {
            let _ = writeln!(self.stdout);
            let _ = self.stdout.flush();
            self.stdout_mid_line = false;
        }
    }
}

/// How the line-based front end shows the agent's events.
impl EventSink for Printer {
    fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } => self.text(&text),
            AgentEvent::ToolCallStarted { summary, .. } => self.line(&text::tool_started(&summary)),
            AgentEvent::ToolCallFinished {
                content, is_error, ..
            } => self.line(&text::tool_finished(&content, is_error)),
            AgentEvent::TurnFinished { usage, .. } => self.line(&text::turn_usage(&usage)),
            // Reasoning is not shown in this stage, and per-step usage would be
            // noise next to the per-turn summary.
            AgentEvent::ReasoningDelta { .. } | AgentEvent::StepFinished { .. } => {}
        }
    }
}

#[cfg(test)]
pub mod testing {
    //! A capturing writer for tests that need to see what was printed, and in
    //! which order across the two streams.

    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::Printer;

    /// Everything written, as `(stream, text)` pairs in the order of writing.
    #[derive(Clone, Default)]
    pub struct Capture {
        writes: Arc<Mutex<Vec<(&'static str, String)>>>,
    }

    impl Capture {
        /// A printer whose output lands in this capture.
        pub fn printer(&self) -> Printer {
            Printer::new(
                Box::new(Tagged {
                    stream: "out",
                    capture: self.clone(),
                }),
                Box::new(Tagged {
                    stream: "err",
                    capture: self.clone(),
                }),
            )
        }

        /// The writes so far, with consecutive writes to the same stream joined.
        pub fn writes(&self) -> Vec<(&'static str, String)> {
            let mut joined: Vec<(&'static str, String)> = Vec::new();
            for (stream, text) in self.writes.lock().unwrap().iter() {
                match joined.last_mut() {
                    Some((last, buffer)) if last == stream => buffer.push_str(text),
                    _ => joined.push((stream, text.clone())),
                }
            }
            joined
        }

        /// Everything written to one stream.
        pub fn stream(&self, stream: &str) -> String {
            self.writes()
                .into_iter()
                .filter(|(s, _)| *s == stream)
                .map(|(_, text)| text)
                .collect()
        }
    }

    struct Tagged {
        stream: &'static str,
        capture: Capture,
    }

    impl Write for Tagged {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let text = String::from_utf8_lossy(buf).into_owned();
            self.capture
                .writes
                .lock()
                .unwrap()
                .push((self.stream, text));
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Capture;
    use super::*;
    use yular_protocol::{StopReason, Usage};

    #[test]
    fn text_goes_to_stdout_and_progress_to_stderr_in_order() {
        let capture = Capture::default();
        let printer = capture.printer();

        printer.emit(AgentEvent::TextDelta {
            text: "Let me look".into(),
        });
        printer.emit(AgentEvent::ReasoningDelta {
            text: "hidden".into(),
        });
        printer.emit(AgentEvent::StepFinished {
            usage: Usage::default(),
        });
        printer.emit(AgentEvent::ToolCallStarted {
            id: "1".into(),
            name: "read".into(),
            summary: "read a.txt".into(),
        });
        printer.emit(AgentEvent::ToolCallFinished {
            id: "1".into(),
            content: "contents".into(),
            is_error: false,
        });
        printer.emit(AgentEvent::TextDelta {
            text: "Done.".into(),
        });
        printer.emit(AgentEvent::TurnFinished {
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 5,
                output_tokens: 7,
                ..Usage::default()
            },
        });

        assert_eq!(
            capture.writes(),
            vec![
                // The unfinished line of text is ended before stderr is used.
                ("out", "Let me look\n".to_owned()),
                ("err", "* read a.txt\n  done\n".to_owned()),
                ("out", "Done.\n".to_owned()),
                ("err", "tokens: 5 input, 0 cached, 7 output\n".to_owned()),
            ]
        );
    }

    #[test]
    fn no_extra_newline_after_text_that_ends_a_line() {
        let capture = Capture::default();
        let printer = capture.printer();
        printer.text("A full line\n");
        printer.line("status");
        assert_eq!(capture.stream("out"), "A full line\n");
    }

    #[test]
    fn a_prompt_comes_after_the_text_before_it_and_has_no_newline() {
        let capture = Capture::default();
        let printer = capture.printer();
        printer.text("I will edit the file");
        printer.prompt("Allow edit a.txt? ");
        assert_eq!(
            capture.writes(),
            vec![
                ("out", "I will edit the file\n".to_owned()),
                ("err", "Allow edit a.txt? ".to_owned()),
            ]
        );
    }

    #[test]
    fn a_failed_tool_call_shows_its_first_error_line() {
        let capture = Capture::default();
        let printer = capture.printer();
        printer.emit(AgentEvent::ToolCallFinished {
            id: "1".into(),
            content: "No such file\nmore".into(),
            is_error: true,
        });
        assert_eq!(capture.stream("err"), "  error: No such file\n");
    }
}

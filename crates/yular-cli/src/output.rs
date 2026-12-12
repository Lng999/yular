//! Writing to the terminal: the model's text to stdout, everything else to
//! stderr.
//!
//! Both streams usually end up in the same terminal window, so the order of
//! writes matters. All writes go through one [`Printer`], which flushes after
//! every write so nothing sits in a buffer while something else is printed.
//!
//! With `--json` the printer writes for programs instead: stdout carries one
//! JSON object per line, and the progress lines meant for people are left
//! out, because the same facts are in those objects.

use std::io::Write;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use yular_core::SessionInfo;
use yular_protocol::{Event, EventEnvelope, PROTOCOL_VERSION, SessionId, ToolStatus};

use crate::text;

/// How a session's progress is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// For people: the model's text on stdout, progress lines on stderr.
    Text,
    /// For programs: JSON Lines on stdout, a session header and then every
    /// event; stderr only for errors that no event carries.
    Json,
}

/// The single place where the command line writes output.
pub struct Printer {
    format: Format,
    // One lock around both streams, so a write to one can never interleave
    // with a write to the other.
    state: Mutex<PrinterState>,
}

/// The first JSON line: which session the events that follow belong to.
#[derive(Serialize)]
struct SessionHeader<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    protocol_version: u32,
    session_id: &'a SessionId,
    provider: &'a str,
    model: &'a str,
    cwd: String,
    resumed: bool,
    message_count: u64,
    warnings: Vec<&'a str>,
}

struct PrinterState {
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
    /// Whether the model's text so far ends in the middle of a line.
    stdout_mid_line: bool,
    summaries: std::collections::HashMap<String, String>,
}

impl Printer {
    /// A printer for the process's real stdout and stderr.
    pub fn stdio() -> Self {
        Self::new(Box::new(std::io::stdout()), Box::new(std::io::stderr()))
    }

    /// A printer for any two writers, so tests can capture what is printed.
    pub fn new(stdout: Box<dyn Write + Send>, stderr: Box<dyn Write + Send>) -> Self {
        Self {
            format: Format::Text,
            state: Mutex::new(PrinterState {
                stdout,
                stderr,
                stdout_mid_line: false,
                summaries: std::collections::HashMap::new(),
            }),
        }
    }

    /// The same printer, writing a session's progress in `format`.
    pub fn with_format(self, format: Format) -> Self {
        Self { format, ..self }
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

    /// Writes a progress line for people to stderr; JSON output leaves it out,
    /// because the events already carry what it says.
    pub fn progress(&self, line: &str) {
        match self.format {
            Format::Text => self.line(line),
            Format::Json => {}
        }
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

impl Printer {
    /// Announces an opened session: its setup notes as progress lines, or the
    /// JSON header line.
    ///
    /// `earlier_warnings` came before the session opened (MCP servers that
    /// did not start, say). Text output has already shown them as progress
    /// lines when they happened; JSON output shows no progress lines, so its
    /// header carries them, ahead of the session's own.
    pub fn session(&self, info: &SessionInfo, earlier_warnings: &[String]) {
        match self.format {
            Format::Text => {
                for warning in &info.warnings {
                    self.line(&text::warning(warning));
                }
                if !info.instruction_files.is_empty() {
                    self.line(&text::instructions(&info.instruction_files));
                }
                if info.resumed {
                    self.line(&text::resumed(info));
                }
            }
            Format::Json => self.json_line(&SessionHeader {
                kind: "session",
                protocol_version: PROTOCOL_VERSION,
                session_id: &info.id,
                provider: &info.provider,
                model: &info.model,
                cwd: yular_core::normalise_canonical_path(&info.cwd)
                    .display()
                    .to_string(),
                resumed: info.resumed,
                message_count: info.message_count,
                warnings: earlier_warnings
                    .iter()
                    .chain(&info.warnings)
                    .map(String::as_str)
                    .collect(),
            }),
        }
    }

    /// Writes one event from the session, as text or as a JSON line.
    pub fn envelope(&self, envelope: EventEnvelope) {
        match self.format {
            Format::Text => self.event(envelope.event),
            Format::Json => self.json_line(&envelope),
        }
    }

    /// Writes `value` as one line of JSON to stdout.
    fn json_line(&self, value: &impl Serialize) {
        // Serialising these plain data types cannot fail; if it ever did, a
        // missing line is better than a broken one.
        let Ok(json) = serde_json::to_string(value) else {
            return;
        };
        let mut state = self.lock();
        let _ = writeln!(state.stdout, "{json}");
        let _ = state.stdout.flush();
    }

    /// Render progress in event order; terminal errors are worded by the client.
    pub fn event(&self, event: Event) {
        match event {
            Event::TextDelta { text } => self.text(&text),
            Event::ToolCallRequested { call } => {
                self.lock().summaries.insert(call.id, call.summary);
            }
            Event::ToolCallStarted { id } => {
                let summary = self.lock().summaries.get(&id).cloned().unwrap_or(id);
                self.line(&text::tool_started(&summary));
            }
            Event::ToolCallFinished {
                id,
                content,
                status,
            } => {
                self.lock().summaries.remove(&id);
                self.line(&text::tool_finished(&content, status != ToolStatus::Ok));
            }
            Event::TurnFinished { usage, .. }
            | Event::TurnFailed { usage, .. }
            | Event::TurnInterrupted { usage, .. } => self.line(&text::turn_usage(&usage)),
            Event::Warning { message } => self.line(&text::warning(&message)),
            Event::CommandRejected { reason } => self.line(&text::rejected(&reason)),
            Event::Retrying {
                attempt,
                max_attempts,
                delay_ms,
                error,
            } => self.line(&text::retrying(
                attempt,
                max_attempts,
                delay_ms,
                &error.message,
            )),
            Event::CompactionStarted { trigger, messages } => {
                self.line(&text::compaction_started(trigger, messages))
            }
            Event::CompactionFinished {
                messages_before,
                messages_after,
                usage,
                ..
            } => self.line(&text::compaction_finished(
                messages_before,
                messages_after,
                &usage,
            )),
            Event::CompactionFailed { error, .. } => {
                self.line(&text::compaction_failed(&error.message))
            }
            Event::CompactionInterrupted { .. } => self.line(text::COMPACTION_INTERRUPTED),
            _ => {}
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

        printer.event(Event::TextDelta {
            text: "Let me look".into(),
        });
        printer.event(Event::ReasoningDelta {
            text: "hidden".into(),
        });
        printer.event(Event::StepFinished {
            usage: Usage::default(),
        });
        printer.event(Event::ToolCallRequested {
            call: yular_protocol::ToolCall {
                id: "1".into(),
                name: "read".into(),
                summary: "read a.txt".into(),
                input: serde_json::json!({}),
            },
        });
        printer.event(Event::ToolCallStarted { id: "1".into() });
        printer.event(Event::ToolCallFinished {
            id: "1".into(),
            content: "contents".into(),
            status: ToolStatus::Ok,
        });
        printer.event(Event::TextDelta {
            text: "Done.".into(),
        });
        printer.event(Event::TurnFinished {
            turn: 1,
            steps: 1,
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
        printer.event(Event::ToolCallFinished {
            id: "1".into(),
            content: "No such file\nmore".into(),
            status: ToolStatus::Error,
        });
        assert_eq!(capture.stream("err"), "  error: No such file\n");
    }

    #[test]
    fn json_output_writes_each_event_as_one_line_and_no_progress() {
        let capture = Capture::default();
        let printer = capture.printer().with_format(Format::Json);
        let id = SessionId::generate();
        let events = [
            Event::TextDelta {
                text: "Let me\nlook".into(),
            },
            Event::ReasoningDelta {
                text: "hidden".into(),
            },
            Event::ToolCallStarted { id: "1".into() },
            Event::Warning {
                message: "careful".into(),
            },
        ];
        for (seq, event) in (1..).zip(events.clone()) {
            printer.envelope(EventEnvelope {
                session_id: id.clone(),
                seq,
                event,
            });
        }
        printer.progress("interrupted");

        assert_eq!(capture.stream("err"), "");
        let out = capture.stream("out");
        let lines: Vec<EventEnvelope> = out
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(out.ends_with('\n'));
        assert_eq!(lines.len(), events.len());
        for ((line, event), seq) in lines.iter().zip(events).zip(1..) {
            assert_eq!(line.session_id, id);
            assert_eq!(line.seq, seq);
            assert_eq!(line.event, event);
        }
    }

    #[test]
    fn a_retry_is_one_progress_line_after_the_text_before_it() {
        let capture = Capture::default();
        let printer = capture.printer();
        printer.event(Event::TextDelta {
            text: "Reading".into(),
        });
        printer.event(Event::Retrying {
            attempt: 1,
            max_attempts: 5,
            delay_ms: 1000,
            error: yular_protocol::ErrorInfo {
                kind: yular_protocol::ErrorKind::Overloaded,
                message: "provider overloaded: Overloaded".into(),
                retry_after_ms: None,
            },
        });
        assert_eq!(
            capture.writes(),
            vec![
                ("out", "Reading\n".to_owned()),
                (
                    "err",
                    "retrying in 1s (attempt 2 of 5): provider overloaded: Overloaded\n".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn each_compaction_event_is_one_progress_line() {
        use yular_protocol::{CompactionTrigger, ErrorInfo, ErrorKind};
        let capture = Capture::default();
        let printer = capture.printer();
        printer.event(Event::CompactionStarted {
            trigger: CompactionTrigger::Manual,
            messages: 124,
        });
        printer.event(Event::CompactionFinished {
            trigger: CompactionTrigger::Manual,
            messages_before: 124,
            messages_after: 9,
            usage: Usage {
                input_tokens: 900,
                output_tokens: 80,
                ..Usage::default()
            },
        });
        printer.event(Event::CompactionStarted {
            trigger: CompactionTrigger::Automatic,
            messages: 30,
        });
        printer.event(Event::CompactionFailed {
            trigger: CompactionTrigger::Automatic,
            error: ErrorInfo {
                kind: ErrorKind::Network,
                message: "network error: reset\nmore".into(),
                retry_after_ms: None,
            },
            usage: Usage::default(),
        });
        printer.event(Event::CompactionStarted {
            trigger: CompactionTrigger::Recovery,
            messages: 31,
        });
        printer.event(Event::CompactionInterrupted {
            trigger: CompactionTrigger::Recovery,
        });
        assert_eq!(
            capture.stream("err"),
            "compacting the conversation (124 messages)…\n\
             compacted: 124 → 9 messages (tokens: 900 input, 0 cached, 80 output)\n\
             the conversation is getting long; compacting it (30 messages)…\n\
             compacting failed, the conversation is unchanged: network error: reset\n\
             the conversation no longer fits in the model's context window; compacting it \
             (31 messages)…\n\
             compacting cancelled, the conversation is unchanged\n"
        );
        assert_eq!(capture.stream("out"), "");
    }

    #[test]
    fn errors_still_go_to_stderr_as_text_in_json_output() {
        let capture = Capture::default();
        let printer = capture.printer().with_format(Format::Json);
        printer.line("error: the session closed before the turn ended.");
        assert_eq!(
            capture.writes(),
            vec![(
                "err",
                "error: the session closed before the turn ended.\n".to_owned()
            )]
        );
    }
}

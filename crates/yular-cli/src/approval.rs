//! Asking the user, on the terminal, whether a tool call may run.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use yular_core::Approver;
use yular_protocol::{ApprovalDecision, ApprovalRequest};

use crate::output::Printer;
use crate::text;

/// Somewhere lines of user input come from.
///
/// The real one is stdin; tests use a scripted list of lines. Both the
/// interactive loop and the approval prompt read through the same source, so
/// they never compete for input.
#[async_trait]
pub trait LineSource: Send + Sync {
    /// The next line, without its line ending, or `None` at end of input.
    async fn read_line(&self) -> Option<String>;
}

/// Lines typed on (or piped into) standard input.
pub struct StdinLines;

#[async_trait]
impl LineSource for StdinLines {
    async fn read_line(&self) -> Option<String> {
        // Reading stdin blocks the thread, so it happens on a thread meant for
        // blocking work instead of one that runs async tasks.
        let read = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line),
            }
        });
        let line = read.await.ok().flatten()?;
        // Handles both `\n` and the `\r\n` that Windows terminals send.
        Some(line.trim_end_matches(['\r', '\n']).to_owned())
    }
}

/// What the user answered to an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Run this call.
    Yes,
    /// Run this call and every later call of the same tool.
    Always,
    /// Do not run it, optionally with the user's explanation.
    No {
        /// What the user typed, if it was more than a plain "no".
        reason: Option<String>,
    },
}

/// Reads an answer. Only `y`/`yes` and `a`/`always` (in any case) allow the
/// call; everything else denies it, and anything longer than a plain `n` or
/// `no` is passed on to the model as the reason, so the user can redirect the
/// model in the same breath ("no, edit the other file").
pub fn parse_answer(line: &str) -> Answer {
    let answer = line.trim();
    match answer.to_lowercase().as_str() {
        "y" | "yes" => Answer::Yes,
        "a" | "always" => Answer::Always,
        "" | "n" | "no" => Answer::No { reason: None },
        _ => Answer::No {
            reason: Some(answer.to_owned()),
        },
    }
}

/// Approves tool calls by asking on the terminal.
pub struct TerminalApprover {
    /// `--yes`: allow everything without asking.
    approve_all: bool,
    /// Whether there is a person at a terminal to ask.
    can_ask: bool,
    /// Tools the user answered "always" for during this session.
    always_allowed: Mutex<HashSet<String>>,
    printer: Arc<Printer>,
    input: Arc<dyn LineSource>,
}

impl TerminalApprover {
    /// Creates an approver. `approve_all` is `--yes`; `can_ask` says whether
    /// stdin is a terminal, so that a person can answer.
    pub fn new(
        approve_all: bool,
        can_ask: bool,
        printer: Arc<Printer>,
        input: Arc<dyn LineSource>,
    ) -> Self {
        Self {
            approve_all,
            can_ask,
            always_allowed: Mutex::new(HashSet::new()),
            printer,
            input,
        }
    }

    fn is_always_allowed(&self, tool_name: &str) -> bool {
        self.always_allowed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(tool_name)
    }

    fn allow_always(&self, tool_name: &str) {
        self.always_allowed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(tool_name.to_owned());
    }
}

#[async_trait]
impl Approver for TerminalApprover {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalDecision {
        if self.approve_all || self.is_always_allowed(&request.tool_name) {
            return ApprovalDecision::Allow;
        }

        if !self.can_ask {
            // Waiting for an answer that can never come would hang forever
            // (or read the next piped prompt as an answer), so deny instead.
            self.printer
                .line(&text::denied_without_terminal(&request.summary));
            return ApprovalDecision::Deny {
                reason: Some(text::NO_ONE_TO_APPROVE.to_owned()),
            };
        }

        self.printer
            .prompt(&text::approval_prompt(&request.summary));
        let Some(line) = self.input.read_line().await else {
            // End of input: finish the prompt's line, and treat it as a "no".
            self.printer.line("");
            return ApprovalDecision::Deny { reason: None };
        };

        match parse_answer(&line) {
            Answer::Yes => ApprovalDecision::Allow,
            Answer::Always => {
                self.allow_always(&request.tool_name);
                ApprovalDecision::Allow
            }
            Answer::No { reason } => ApprovalDecision::Deny { reason },
        }
    }
}

#[cfg(test)]
pub mod testing {
    //! A scripted [`LineSource`] for tests.

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::LineSource;

    /// Returns the given lines one by one, then end of input.
    pub struct ScriptedLines(Mutex<VecDeque<String>>);

    impl ScriptedLines {
        /// A source that returns `lines`, then end of input.
        pub fn new(lines: &[&str]) -> Self {
            Self(Mutex::new(lines.iter().map(|s| s.to_string()).collect()))
        }
    }

    #[async_trait]
    impl LineSource for ScriptedLines {
        async fn read_line(&self) -> Option<String> {
            self.0.lock().unwrap().pop_front()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::ScriptedLines;
    use super::*;
    use crate::output::testing::Capture;
    use serde_json::json;

    fn request(tool_name: &str) -> ApprovalRequest {
        ApprovalRequest {
            tool_use_id: "call_1".into(),
            tool_name: tool_name.into(),
            summary: format!("{tool_name} a.txt"),
            input: json!({ "path": "a.txt" }),
        }
    }

    fn approver(approve_all: bool, can_ask: bool, lines: &[&str]) -> (TerminalApprover, Capture) {
        let capture = Capture::default();
        let approver = TerminalApprover::new(
            approve_all,
            can_ask,
            Arc::new(capture.printer()),
            Arc::new(ScriptedLines::new(lines)),
        );
        (approver, capture)
    }

    #[test]
    fn answers_are_parsed() {
        assert_eq!(parse_answer("y"), Answer::Yes);
        assert_eq!(parse_answer(" YES "), Answer::Yes);
        assert_eq!(parse_answer("a"), Answer::Always);
        assert_eq!(parse_answer("Always"), Answer::Always);
        assert_eq!(parse_answer("n"), Answer::No { reason: None });
        assert_eq!(parse_answer("No"), Answer::No { reason: None });
        assert_eq!(parse_answer(""), Answer::No { reason: None });
        assert_eq!(
            parse_answer("no, edit b.txt instead"),
            Answer::No {
                reason: Some("no, edit b.txt instead".into())
            }
        );
        assert_eq!(
            parse_answer("yep"),
            Answer::No {
                reason: Some("yep".into())
            }
        );
    }

    #[tokio::test]
    async fn yes_allows_once_and_the_question_is_asked_again() {
        let (approver, capture) = approver(false, true, &["y"]);
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Allow
        );
        assert_eq!(
            capture.stream("err"),
            "Allow write a.txt? [y]es / [n]o / [a]lways: "
        );
        // The script has run out, which reads as end of input: a denial.
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Deny { reason: None }
        );
    }

    #[tokio::test]
    async fn always_allows_that_tool_for_the_rest_of_the_session() {
        let (approver, _) = approver(false, true, &["a", "n"]);
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Allow
        );
        // Not asked again for the same tool...
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Allow
        );
        // ...but still asked for a different one.
        assert_eq!(
            approver.approve(&request("shell")).await,
            ApprovalDecision::Deny { reason: None }
        );
    }

    #[tokio::test]
    async fn a_longer_no_becomes_the_reason() {
        let (approver, _) = approver(false, true, &["not that file"]);
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Deny {
                reason: Some("not that file".into())
            }
        );
    }

    #[tokio::test]
    async fn yes_flag_allows_without_asking() {
        let (approver, capture) = approver(true, false, &[]);
        assert_eq!(
            approver.approve(&request("write")).await,
            ApprovalDecision::Allow
        );
        assert!(capture.writes().is_empty());
    }

    #[tokio::test]
    async fn without_a_terminal_calls_are_denied_without_waiting() {
        let (approver, capture) = approver(false, false, &["y"]);
        let ApprovalDecision::Deny {
            reason: Some(reason),
        } = approver.approve(&request("write")).await
        else {
            panic!("expected a denial with a reason");
        };
        assert!(reason.contains("--yes"));
        assert!(capture.stream("err").contains("write a.txt"));
        assert!(capture.stream("err").contains("--yes"));
    }
}

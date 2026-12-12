//! Read terminal lines and translate offered approval choices into commands.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{Mutex, mpsc};
use yular_protocol::{ApprovalDecision, ApprovalRequest, RememberOption};

use crate::{output::Printer, text};

/// A shared source for prompts and approval answers.
#[async_trait]
pub trait LineSource: Send + Sync {
    /// The next line without its ending, or end of input.
    async fn read_line(&self) -> Option<String>;
}

/// A single reader thread avoids uninterruptible Tokio stdin tasks.
///
/// The OS reader can remain blocked when Ctrl-C cancels a read. It is not a
/// runtime blocking worker, so it cannot hold up runtime shutdown. Buffered
/// lines stay in this source and are never lost by dropping a read future.
pub struct StdinLines(Mutex<mpsc::UnboundedReceiver<String>>);

impl StdinLines {
    /// Start the sole stdin reader.
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            loop {
                let mut line = String::new();
                match std::io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if sender
                            .send(line.trim_end_matches(['\r', '\n']).to_owned())
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        Self(Mutex::new(receiver))
    }
}

#[async_trait]
impl LineSource for StdinLines {
    async fn read_line(&self) -> Option<String> {
        self.0.lock().await.recv().await
    }
}

/// Parse yes, an offered option number, or a denial with an optional reason.
pub fn parse_answer(line: &str, options: &[RememberOption]) -> ApprovalDecision {
    let line = line.trim();
    match line.to_lowercase().as_str() {
        "y" | "yes" => return ApprovalDecision::Allow,
        "" | "n" | "no" => return ApprovalDecision::Deny { reason: None },
        _ => {}
    }
    if let Ok(number) = line.parse::<usize>() {
        if let Some(option) = number.checked_sub(1).and_then(|index| options.get(index)) {
            return ApprovalDecision::AllowAndRemember {
                option_id: option.id.clone(),
            };
        }
    }
    ApprovalDecision::Deny {
        reason: Some(line.to_owned()),
    }
}

/// Presents questions; the core alone decides whether a question is needed.
pub struct TerminalApprover {
    can_ask: bool,
    printer: Arc<Printer>,
    input: Arc<dyn LineSource>,
}

impl TerminalApprover {
    /// Connect questions to the same input and printer as the main loop.
    pub fn new(can_ask: bool, printer: Arc<Printer>, input: Arc<dyn LineSource>) -> Self {
        Self {
            can_ask,
            printer,
            input,
        }
    }

    /// Return the user's decision, without remembering any grants in the UI.
    pub async fn approve(&self, request: &ApprovalRequest) -> ApprovalDecision {
        if !self.can_ask {
            self.printer
                .progress(&text::denied_without_terminal(&request.summary));
            return ApprovalDecision::Deny {
                reason: Some(text::NO_ONE_TO_APPROVE.to_owned()),
            };
        }
        self.printer
            .prompt(&text::approval_prompt(&request.summary, &request.options));
        match self.input.read_line().await {
            Some(line) => parse_answer(&line, &request.options),
            None => {
                self.printer.line("");
                ApprovalDecision::Deny { reason: None }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yular_protocol::GrantScope;

    #[test]
    fn offered_numbers_replace_always_and_other_text_is_a_reason() {
        let options = vec![RememberOption {
            id: "file-session".into(),
            label: "This file".into(),
            scope: GrantScope::Session,
        }];
        assert_eq!(parse_answer(" YES ", &options), ApprovalDecision::Allow);
        assert_eq!(
            parse_answer("1", &options),
            ApprovalDecision::AllowAndRemember {
                option_id: "file-session".into()
            }
        );
        for line in ["", "n", "NO"] {
            assert_eq!(
                parse_answer(line, &options),
                ApprovalDecision::Deny { reason: None }
            );
        }
        for line in ["a", "always", "0", "2", "edit another file"] {
            assert_eq!(
                parse_answer(line, &options),
                ApprovalDecision::Deny {
                    reason: Some(line.into())
                }
            );
        }
    }
}

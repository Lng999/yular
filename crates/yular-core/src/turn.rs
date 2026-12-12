//! A turn advances only between valid, durably saved histories.

use std::any::Any;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;

use futures::{FutureExt, StreamExt};
use yular_protocol::{
    ContentBlock, ErrorInfo, ErrorKind, Event, Message, Role, StopReason, ToolCall, ToolResult,
    ToolStatus, ToolUse, Usage, validate_history,
};
use yular_providers::{Completion, ProviderError, Request, StreamEvent};
use yular_store::{SessionUpdate, TurnRecord, TurnStatus};

use crate::actor::Actor;

enum Ending {
    Finished(StopReason),
    Failed(ErrorInfo),
    Interrupted,
}

impl Actor {
    pub(crate) async fn run_turn(&mut self, text: String) {
        let turn = self.next_turn;
        self.next_turn += 1;
        let started_at_ms = now_ms();
        let mut usage = Usage::default();
        let mut steps = 0;
        let saved = self.save_input(text).await;
        // Front ends pair every ending with its start, so the start is
        // reported even when saving the input failed; the turn then fails at
        // once, before any model call.
        self.control.hub.emit(Event::TurnStarted { turn });
        let mut ending = match saved {
            Ok(()) => self.guarded_steps(&mut usage, &mut steps).await,
            Err(error) => Ending::Failed(error),
        };
        let record = TurnRecord {
            status: match &ending {
                Ending::Finished(_) => TurnStatus::Finished,
                Ending::Failed(_) => TurnStatus::Failed,
                Ending::Interrupted => TurnStatus::Interrupted,
            },
            usage,
            steps,
            started_at_ms,
            finished_at_ms: now_ms(),
            error: match &ending {
                Ending::Failed(error) => Some(error.message.clone()),
                _ => None,
            },
        };
        if let Err(error) = self
            .store(move |store, id| store.record_turn(&id, &record))
            .await
        {
            let error = self.store_error(error).await;
            self.control.hub.emit(Event::Warning {
                message: format!("The turn summary could not be saved: {}", error.message),
            });
            // Reporting success when its summary failed to save would hide a
            // storage failure. There is no retry, and no duplicate terminal event.
            ending = Ending::Failed(error);
        }
        let event = match ending {
            Ending::Finished(stop_reason) => Event::TurnFinished {
                turn,
                stop_reason,
                usage,
                steps,
            },
            Ending::Failed(error) => Event::TurnFailed {
                turn,
                error,
                usage,
                steps,
            },
            Ending::Interrupted => Event::TurnInterrupted { turn, usage, steps },
        };
        self.control.hub.emit(event);
    }

    async fn save_input(&mut self, text: String) -> Result<(), ErrorInfo> {
        // If saving the title failed on the first input, retry from that
        // original saved input rather than renaming the session after a later one.
        let first_text = self
            .history
            .first()
            .and_then(|message| {
                message.content.iter().find_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
            })
            .unwrap_or(&text);
        let title: String = first_text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        let mut next = self.history.clone();
        let replace = next.last().is_some_and(|last| last.role == Role::User);
        if replace {
            next.last_mut()
                .expect("last message exists")
                .content
                .push(ContentBlock::text(text));
        } else {
            next.push(Message::user_text(text));
        }
        validate_history(&next).map_err(invalid_history)?;
        let expected = self.revision;
        let message = next.last().expect("input added a message").clone();
        let write = self
            .store(move |store, id| {
                if replace {
                    store.replace_last_message(&id, expected, &message)
                } else {
                    store.append_messages(&id, expected, &[message])
                }
            })
            .await;
        self.revision = match write {
            Ok(revision) => revision,
            Err(error) => return Err(self.store_error(error).await),
        };
        self.history = next;
        if self.record.title.is_none() {
            let update = SessionUpdate {
                title: Some(Some(title)),
                ..SessionUpdate::default()
            };
            self.record = match self
                .store(move |store, id| store.update_session(&id, update))
                .await
            {
                Ok(record) => record,
                Err(error) => return Err(self.store_error(error).await),
            };
        }
        self.record.cwd = crate::normalise_canonical_path(&self.record.cwd);
        Ok(())
    }

    /// A panic in a provider or in response handling costs the turn, not the
    /// session: unwinding the actor task would close every subscriber without
    /// a terminal event and lose the session until it is reopened.
    async fn guarded_steps(&mut self, usage: &mut Usage, steps: &mut u32) -> Ending {
        // Asserting unwind safety is sound here because the steps only replace
        // history and revision together, after a store write has committed,
        // and the reload below re-reads both from the store anyway. Hub state
        // recovers from mutex poisoning, and tool panics are caught earlier.
        let outcome = AssertUnwindSafe(self.steps(usage, steps))
            .catch_unwind()
            .await;
        match outcome {
            Ok(ending) => ending,
            Err(payload) => {
                // Following the store-failure rule: continue only from the
                // saved history, or refuse further turns when it is unknown.
                self.reload().await;
                Ending::Failed(error_info(
                    ErrorKind::Internal,
                    format!(
                        "the turn stopped because of an internal error (a panic): {}",
                        panic_message(&*payload)
                    ),
                ))
            }
        }
    }

    async fn steps(&mut self, usage: &mut Usage, steps: &mut u32) -> Ending {
        loop {
            if self.control.cancel.is_cancelled() {
                return Ending::Interrupted;
            }
            if *steps >= self.setup.max_steps {
                return Ending::Failed(error_info(
                    ErrorKind::StepLimit,
                    format!(
                        "the turn was stopped after {} model calls without finishing",
                        self.setup.max_steps
                    ),
                ));
            }
            if let Err(error) = validate_history(&self.history) {
                return Ending::Failed(invalid_history(error));
            }
            *steps += 1;
            let completion = match self.call_model().await {
                Ok(Some(completion)) => completion,
                Ok(None) => return Ending::Interrupted,
                Err(error) => return Ending::Failed(provider_error(error)),
            };
            self.control.hub.emit(Event::StepFinished {
                usage: completion.usage,
            });
            usage.add(&completion.usage);
            let Completion {
                mut message,
                stop_reason,
                ..
            } = completion;
            message.role = Role::Assistant;
            message.content.retain(
                |block| !matches!(block, ContentBlock::Text { text, .. } if text.trim().is_empty()),
            );
            let calls: Vec<_> = message.tool_uses().cloned().collect();
            if let Err(error) = self.check_response(&message, &calls) {
                return Ending::Failed(error);
            }

            if !calls.is_empty() {
                let mut results = Vec::new();
                for call in &calls {
                    let tool = self
                        .setup
                        .tools
                        .iter()
                        .zip(&self.specs)
                        .find(|(_, spec)| spec.name == call.name)
                        .map(|(tool, _)| tool.clone());
                    // A tool's own code may panic; the call then fails alone.
                    // The tool sits behind an Arc, so a broken internal state
                    // can only affect that tool's later calls, never ours.
                    let (summary, crash) = match tool.as_ref().map(|tool| {
                        std::panic::catch_unwind(AssertUnwindSafe(|| tool.summarize(&call.input)))
                    }) {
                        None => (call.name.clone(), None),
                        Some(Ok(summary)) => (summary, None),
                        Some(Err(payload)) => (call.name.clone(), Some(payload)),
                    };
                    self.control.hub.emit(Event::ToolCallRequested {
                        call: ToolCall {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            summary: summary.clone(),
                            input: call.input.clone(),
                        },
                    });
                    let result = if self.control.cancel.is_cancelled() {
                        result(
                            call,
                            ToolStatus::Cancelled,
                            "The tool call was cancelled before it finished.",
                        )
                    } else if stop_reason != StopReason::ToolUse {
                        result(
                            call,
                            ToolStatus::NotRun,
                            format!(
                                "This tool call was not run because the response was cut off ({stop_reason:?}). Make the call again if it is still needed."
                            ),
                        )
                    } else if let Some(payload) = crash {
                        tool_crashed(call, &*payload, false)
                    } else {
                        self.tool_call(call, tool, summary).await
                    };
                    self.control.hub.emit(Event::ToolCallFinished {
                        id: result.tool_use_id.clone(),
                        status: result.status,
                        content: result.content.clone(),
                    });
                    results.push(ContentBlock::ToolResult(result));
                }
                let results = Message {
                    role: Role::User,
                    content: results,
                };
                if let Err(error) = self.append(vec![message, results]).await {
                    return Ending::Failed(error);
                }
                if self.control.cancel.is_cancelled() {
                    return Ending::Interrupted;
                }
                if stop_reason == StopReason::ToolUse {
                    continue;
                }
            } else {
                if self.control.cancel.is_cancelled() {
                    return Ending::Interrupted;
                }
                if !message.content.is_empty() {
                    if let Err(error) = self.append(vec![message]).await {
                        return Ending::Failed(error);
                    }
                }
            }
            if self.control.cancel.is_cancelled() {
                return Ending::Interrupted;
            }
            return Ending::Finished(stop_reason);
        }
    }

    async fn call_model(&mut self) -> Result<Option<Completion>, ProviderError> {
        let request = Request {
            model: self.record.model.clone(),
            system: Some(self.record.system_prompt.clone()),
            messages: self.history.clone(),
            tools: self.specs.clone(),
            max_output_tokens: self.setup.max_output_tokens,
        };
        let provider = self.setup.provider.clone();
        let Some(stream) = self.control.wait(provider.stream(request), true).await else {
            return Ok(None);
        };
        let mut stream = stream?;
        loop {
            let Some(item) = self.control.wait(stream.next(), true).await else {
                return Ok(None);
            };
            match item {
                Some(Ok(StreamEvent::TextDelta(text))) => {
                    self.control.hub.emit(Event::TextDelta { text })
                }
                Some(Ok(StreamEvent::ReasoningDelta(text))) => {
                    self.control.hub.emit(Event::ReasoningDelta { text })
                }
                Some(Ok(StreamEvent::Completed(completion))) => return Ok(Some(completion)),
                Some(Err(error)) => return Err(error),
                None => {
                    return Err(ProviderError::Protocol(
                        "the response ended before it was complete".into(),
                    ));
                }
            }
        }
    }

    fn check_response(&self, message: &Message, calls: &[ToolUse]) -> Result<(), ErrorInfo> {
        let mut seen: HashSet<_> = self
            .history
            .iter()
            .flat_map(Message::tool_uses)
            .map(|call| call.id.as_str())
            .collect();
        for call in calls {
            if !seen.insert(&call.id) {
                return Err(error_info(
                    ErrorKind::Provider,
                    format!(
                        "the provider reused tool-use id '{}'; the response was discarded",
                        call.id
                    ),
                ));
            }
        }
        // Validate all content before any tools run. Temporary results make
        // the check cover block placement as well as duplicate ids.
        if !message.content.is_empty() {
            let mut candidate = self.history.clone();
            candidate.push(message.clone());
            if !calls.is_empty() {
                candidate.push(Message {
                    role: Role::User,
                    content: calls
                        .iter()
                        .map(|call| {
                            ContentBlock::ToolResult(result(
                                call,
                                ToolStatus::NotRun,
                                "validation placeholder",
                            ))
                        })
                        .collect(),
                });
            }
            validate_history(&candidate)
                .map_err(|error| error_info(ErrorKind::Provider, error.to_string()))?;
        }
        Ok(())
    }

    async fn append(&mut self, messages: Vec<Message>) -> Result<(), ErrorInfo> {
        let mut next = self.history.clone();
        next.extend_from_slice(&messages);
        validate_history(&next).map_err(invalid_history)?;
        let expected = self.revision;
        self.revision = match self
            .store(move |store, id| store.append_messages(&id, expected, &messages))
            .await
        {
            Ok(revision) => revision,
            Err(error) => return Err(self.store_error(error).await),
        };
        self.history = next;
        Ok(())
    }
}

pub(crate) fn result(call: &ToolUse, status: ToolStatus, content: impl Into<String>) -> ToolResult {
    ToolResult {
        tool_use_id: call.id.clone(),
        status,
        content: content.into(),
    }
}

/// A panic message longer than this many characters is cut.
const MAX_PANIC_CHARS: usize = 200;

/// The answer to a call whose tool panicked, so the model can move on.
pub(crate) fn tool_crashed(call: &ToolUse, payload: &(dyn Any + Send), ran: bool) -> ToolResult {
    let message = panic_message(payload);
    result(
        call,
        ToolStatus::Error,
        if ran {
            format!(
                "The {} tool crashed while running (it panicked: {message}); its effects may be partial.",
                call.name
            )
        } else {
            format!(
                "The {} tool crashed before running (it panicked: {message}), so the call did not run.",
                call.name
            )
        },
    )
}

/// The first line of a panic's message, shortened. Panic messages often
/// quote paths or values; one short line keeps them from flooding the
/// conversation. The panic's source location is never part of the payload.
pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    let first_line = text.lines().next().unwrap_or("").trim();
    let mut shortened: String = first_line.chars().take(MAX_PANIC_CHARS).collect();
    if shortened.len() < text.trim().len() {
        shortened.push('…');
    }
    shortened
}

pub(crate) fn error_info(kind: ErrorKind, message: impl Into<String>) -> ErrorInfo {
    ErrorInfo {
        kind,
        message: message.into(),
        retry_after_ms: None,
    }
}

fn invalid_history(error: yular_protocol::HistoryError) -> ErrorInfo {
    error_info(ErrorKind::Internal, error.to_string())
}

fn provider_error(error: ProviderError) -> ErrorInfo {
    let kind = match &error {
        ProviderError::Auth(_) => ErrorKind::Auth,
        ProviderError::RateLimited { .. } => ErrorKind::RateLimited,
        ProviderError::Overloaded(_) => ErrorKind::Overloaded,
        ProviderError::InvalidRequest(_) => ErrorKind::InvalidRequest,
        ProviderError::Network(_) => ErrorKind::Network,
        ProviderError::Api { .. } | ProviderError::Protocol(_) => ErrorKind::Provider,
    };
    let retry_after_ms = match &error {
        ProviderError::RateLimited {
            retry_after: Some(duration),
            ..
        } => Some(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        _ => None,
    };
    ErrorInfo {
        kind,
        message: error.to_string(),
        retry_after_ms,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

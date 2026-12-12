//! A turn advances only between valid, durably saved histories.

use std::any::Any;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use yular_protocol::{
    CompactionTrigger, ContentBlock, ErrorInfo, ErrorKind, Event, Message, Role, StopReason,
    ToolCall, ToolResult, ToolStatus, ToolUse, Usage, validate_history,
};
use yular_providers::{Completion, ProviderError, Request, StreamEvent};
use yular_store::{SessionUpdate, TurnRecord, TurnStatus};

use crate::RetryPolicy;
use crate::actor::Actor;
use crate::compaction::Outcome;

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
        // Automatic compaction stops for the rest of the turn once it failed
        // or did not help (the call after it was still over the threshold,
        // as when the system prompt and tools alone are that large): the
        // history still fits, as the threshold is below the window, and
        // every further attempt would cost a model call for nothing.
        let mut automatic_off = false;
        // Set between an automatic compaction and the next completed call.
        let mut just_compacted = false;
        // Set while the same step is made again after a recovery
        // compaction; a second overflow then ends the turn.
        let mut recovering = false;
        loop {
            if self.control.cancel.is_cancelled() {
                return Ending::Interrupted;
            }
            if !recovering && *steps >= self.setup.max_steps {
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
            if !recovering && !automatic_off && self.wants_automatic_compaction() {
                match self.compact(CompactionTrigger::Automatic).await {
                    Outcome::Compacted => just_compacted = true,
                    Outcome::Nothing | Outcome::Failed { fatal: false, .. } => {
                        automatic_off = true;
                    }
                    Outcome::Failed { error, fatal: true } => return Ending::Failed(error),
                    Outcome::Interrupted => return Ending::Interrupted,
                }
            }
            // The call made again after a recovery is the same step.
            if !recovering {
                *steps += 1;
            }
            let request = self.turn_request();
            let completion = match self.call_model_with_retries(request, true).await {
                Ok(Some(completion)) => completion,
                Ok(None) => return Ending::Interrupted,
                Err(error) if error.kind == ErrorKind::ContextOverflow => {
                    if recovering || !self.setup.compaction.automatic {
                        return Ending::Failed(overflow(error, recovering));
                    }
                    match self.compact(CompactionTrigger::Recovery).await {
                        Outcome::Compacted => {
                            recovering = true;
                            continue;
                        }
                        Outcome::Failed { error, fatal: true } => return Ending::Failed(error),
                        Outcome::Nothing | Outcome::Failed { fatal: false, .. } => {
                            return Ending::Failed(overflow(error, false));
                        }
                        Outcome::Interrupted => return Ending::Interrupted,
                    }
                }
                Err(error) => return Ending::Failed(error),
            };
            recovering = false;
            self.control.hub.emit(Event::StepFinished {
                usage: completion.usage,
            });
            usage.add(&completion.usage);
            self.last_input_tokens = Some(
                completion.usage.input_tokens
                    + completion.usage.cache_read_input_tokens
                    + completion.usage.cache_creation_input_tokens,
            );
            if std::mem::take(&mut just_compacted) && self.wants_automatic_compaction() {
                automatic_off = true;
            }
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

    /// The next model call of a turn: the whole saved history, with tools.
    fn turn_request(&self) -> Request {
        Request {
            model: self.record.model.clone(),
            system: Some(self.record.system_prompt.clone()),
            messages: self.history.clone(),
            tools: self.specs.clone(),
            max_output_tokens: self.setup.max_output_tokens,
        }
    }

    /// Makes one model call, retrying temporary failures as the session's
    /// [`RetryPolicy`] allows. `Ok(None)` means the call, or a wait between
    /// attempts, was interrupted. With `show`, its text and reasoning are
    /// streamed to the front ends; the summary call of a compaction is not.
    ///
    /// Each attempt sends the same request, because a failed attempt adds
    /// nothing to the history. An attempt that already streamed text or
    /// reasoning is never retried: the front ends have shown that text, and a
    /// second answer would appear after it rather than replace it.
    pub(crate) async fn call_model_with_retries(
        &mut self,
        request: Request,
        show: bool,
    ) -> Result<Option<Completion>, ErrorInfo> {
        let policy = self.setup.retry;
        let mut attempt = 1;
        loop {
            let mut streamed = false;
            let error = match self.call_model(request.clone(), show, &mut streamed).await {
                Ok(outcome) => return Ok(outcome),
                Err(error) => error,
            };
            let delay = if streamed || attempt >= policy.max_attempts {
                None
            } else {
                retry_delay(&policy, attempt, &error)
            };
            let mut info = provider_error(error);
            let Some(delay) = delay else {
                if attempt > 1 {
                    info.message = format!("{} (gave up after {attempt} attempts)", info.message);
                }
                return Err(info);
            };
            self.control.hub.emit(Event::Retrying {
                attempt,
                max_attempts: policy.max_attempts,
                delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                error: info,
            });
            if self
                .control
                .wait(tokio::time::sleep(delay), true)
                .await
                .is_none()
            {
                return Ok(None);
            }
            attempt += 1;
        }
    }

    /// One attempt of a model call. `streamed` is set once a delta of this
    /// attempt has been emitted to the front ends, which only happens with
    /// `show`.
    async fn call_model(
        &mut self,
        request: Request,
        show: bool,
        streamed: &mut bool,
    ) -> Result<Option<Completion>, ProviderError> {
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
                Some(Ok(StreamEvent::TextDelta(_) | StreamEvent::ReasoningDelta(_))) if !show => {}
                Some(Ok(StreamEvent::TextDelta(text))) => {
                    *streamed = true;
                    self.control.hub.emit(Event::TextDelta { text })
                }
                Some(Ok(StreamEvent::ReasoningDelta(text))) => {
                    *streamed = true;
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

/// The ending of a turn whose request did not fit in the context window, in
/// the words of what was tried. The front ends add what the user can do
/// (`/compact`, `/new`), as they do for other errors.
fn overflow(error: ErrorInfo, after_compacting: bool) -> ErrorInfo {
    let message = if after_compacting {
        format!(
            "the conversation was compacted, but the request still does not fit in the model's \
             context window ({})",
            error.message
        )
    } else {
        error.message
    };
    ErrorInfo { message, ..error }
}

/// How long to wait before retrying after `attempt` (counting from 1)
/// failed with `error`, or `None` if the call must not be retried.
///
/// The caller has already checked the attempt count and whether the attempt
/// streamed anything; this only looks at the failure itself.
fn retry_delay(policy: &RetryPolicy, attempt: u32, error: &ProviderError) -> Option<Duration> {
    if !error.is_retryable() {
        return None;
    }
    if let Some(requested) = error.retry_after() {
        // The provider knows best when it will serve again. A wait longer
        // than the limit is not worth hiding behind a status line: the turn
        // fails with the provider's delay in its error instead.
        return (requested <= policy.max_retry_after).then_some(requested);
    }
    Some(backoff(policy, attempt, jitter_fraction()))
}

/// The wait after `attempt` failed without the provider naming one:
/// `base_delay` doubled for every earlier retry, raised by `jitter` (a
/// fraction from 0 to 1) times a tenth of itself, and capped at `max_delay`.
fn backoff(policy: &RetryPolicy, attempt: u32, jitter: f64) -> Duration {
    let doublings = attempt.saturating_sub(1).min(31);
    let exponential = policy
        .base_delay
        .saturating_mul(1u32 << doublings)
        .min(policy.max_delay);
    let spread = exponential.mul_f64(jitter.clamp(0.0, 1.0) / 10.0);
    exponential.saturating_add(spread).min(policy.max_delay)
}

/// A number from 0 to 1 that differs from one call to the next.
///
/// Jitter only needs to keep clients that failed together from retrying in
/// lockstep, not to be unpredictable, so the clock's nanoseconds are enough
/// and no random number generator is needed.
fn jitter_fraction() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_nanos());
    f64::from(nanos % 1_000) / 1_000.0
}

fn provider_error(error: ProviderError) -> ErrorInfo {
    let kind = match &error {
        ProviderError::Auth(_) => ErrorKind::Auth,
        ProviderError::RateLimited { .. } => ErrorKind::RateLimited,
        ProviderError::Overloaded(_) => ErrorKind::Overloaded,
        ProviderError::InvalidRequest(_) => ErrorKind::InvalidRequest,
        ProviderError::ContextOverflow(_) => ErrorKind::ContextOverflow,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: f64) -> Duration {
        Duration::from_secs_f64(value)
    }

    #[test]
    fn the_default_waits_double_from_one_second_and_stop_at_thirty() {
        let policy = RetryPolicy::default();
        let waits: Vec<_> = (1..=4)
            .map(|attempt| backoff(&policy, attempt, 0.0))
            .collect();
        assert_eq!(waits, [secs(1.0), secs(2.0), secs(4.0), secs(8.0)]);
        assert_eq!(backoff(&policy, 6, 0.0), secs(30.0));
        assert_eq!(backoff(&policy, u32::MAX, 1.0), secs(30.0));
    }

    #[test]
    fn jitter_adds_at_most_a_tenth_and_never_passes_the_cap() {
        let policy = RetryPolicy::default();
        assert_eq!(backoff(&policy, 2, 1.0), secs(2.2));
        assert_eq!(backoff(&policy, 2, 0.5), secs(2.1));
        assert_eq!(backoff(&policy, 5, 1.0), secs(17.6));
        assert_eq!(backoff(&policy, 6, 1.0), secs(30.0));
        for _ in 0..100 {
            let fraction = jitter_fraction();
            assert!((0.0..1.0).contains(&fraction), "{fraction}");
        }
    }

    #[test]
    fn only_temporary_failures_get_a_delay() {
        let policy = RetryPolicy::default();
        for error in [
            ProviderError::Overloaded("busy".into()),
            ProviderError::Network("reset".into()),
            ProviderError::Api {
                status: 502,
                message: "bad gateway".into(),
            },
            ProviderError::RateLimited {
                retry_after: None,
                message: "slow".into(),
            },
        ] {
            let delay = retry_delay(&policy, 1, &error).expect("retried");
            assert!(
                delay >= secs(1.0) && delay <= secs(1.1),
                "{error}: {delay:?}"
            );
        }
        for error in [
            ProviderError::Auth("no".into()),
            ProviderError::InvalidRequest("prompt is too long".into()),
            ProviderError::Protocol("garbled".into()),
            ProviderError::Api {
                status: 418,
                message: "teapot".into(),
            },
        ] {
            assert_eq!(retry_delay(&policy, 1, &error), None, "{error}");
        }
    }

    #[test]
    fn a_requested_delay_is_used_as_is_up_to_the_limit() {
        let policy = RetryPolicy::default();
        let limited = |seconds: u64| ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(seconds)),
            message: "slow".into(),
        };
        // Longer than doubling would reach, shorter than the limit.
        assert_eq!(retry_delay(&policy, 1, &limited(45)), Some(secs(45.0)));
        assert_eq!(retry_delay(&policy, 1, &limited(60)), Some(secs(60.0)));
        assert_eq!(retry_delay(&policy, 1, &limited(61)), None);
    }
}

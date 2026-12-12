//! Replacing the older part of a long history with a summary.
//!
//! The plan is simple on purpose. The history is cut in two at a message
//! boundary that splits no tool call from its result: the older part (the
//! "head") goes to the model, as a plain transcript, with instructions to
//! summarise it; the newer part (the "tail") is kept word for word, so the
//! model still sees exactly what it did last, reasoning blocks and provider
//! metadata included. The new history is one user message holding the
//! summary, followed by the tail. It is checked with `validate_history` and
//! written in one store operation that archives the replaced messages, so
//! that memory and store change together or not at all.
//!
//! The summary request is built as text rather than as the original
//! messages because it must carry no tools (a request with tool calls in its
//! messages but no tool definitions is refused by some providers), and
//! because text can be shortened freely when the head is too long to be
//! summarised in one request.

use std::panic::AssertUnwindSafe;

use futures::FutureExt;
use yular_protocol::{
    CompactionTrigger, ContentBlock, ErrorInfo, ErrorKind, Event, Message, Role, ToolStatus, Usage,
    validate_history,
};
use yular_providers::Request;

use crate::actor::Actor;
use crate::turn::{error_info, panic_message};

/// The first line of every summary message, so that a later compaction (and
/// a person reading a saved session) can tell it from what the user wrote.
pub(crate) const SUMMARY_HEADER: &str = "[Summary of the earlier conversation]";

/// The longest summary yular asks for, in tokens. A summary is useful only
/// while it stays much smaller than what it replaces.
const SUMMARY_MAX_OUTPUT_TOKENS: u32 = 8_192;

/// Below this many tokens, halving the summary request's size again is not
/// worth trying: the provider's window is smaller than any useful summary
/// request.
const MIN_SUMMARY_INPUT_TOKENS: u64 = 8_000;

/// About how many bytes make one token, for the estimates. Four is the usual
/// rule of thumb for English text and code; for other languages the
/// estimate comes out low, which the generous defaults allow for.
const BYTES_PER_TOKEN: u64 = 4;

/// Tool outputs longer than this many bytes are shortened when the summary
/// request is too large: their start and end usually say what matters.
const TOOL_OUTPUT_KEEP_BYTES: usize = 2_000;

/// What a compaction came to, for the turn or command that asked for it.
pub(crate) enum Outcome {
    /// The history was replaced and saved.
    Compacted,
    /// There was nothing to compact: the history is empty, or it holds
    /// nothing older than the part that is kept anyway. No event was emitted.
    Nothing,
    /// The history was left as it was. `fatal` means the session's state is
    /// in doubt (a store failure or a panic) and the turn must end.
    Failed { error: ErrorInfo, fatal: bool },
    /// Cancelled; the history was left as it was.
    Interrupted,
}

/// How the work between the start and end events ended.
enum Work {
    Done(Usage),
    Failed {
        error: ErrorInfo,
        usage: Usage,
        fatal: bool,
    },
    Interrupted,
}

impl Actor {
    /// Compacts the history now, reporting it with a start event and one
    /// ending event. A panic is caught here, so that the start event always
    /// gets its ending, then treated like any other internal failure: the
    /// saved history is reloaded.
    ///
    /// A history that was just compacted holds only the summary and the
    /// kept tail. Asked again by hand, or because even that does not fit,
    /// the tail is summarised as well: compacting again must always be able
    /// to make the history smaller, or a session could stay stuck.
    pub(crate) async fn compact(&mut self, trigger: CompactionTrigger) -> Outcome {
        let keep = self.setup.compaction.keep_recent_tokens;
        let cut = plan(&self.history, keep).or_else(|| match trigger {
            CompactionTrigger::Automatic => None,
            CompactionTrigger::Manual | CompactionTrigger::Recovery => plan(&self.history, 0),
        });
        let Some(cut) = cut else {
            return Outcome::Nothing;
        };
        let before = self.history.len() as u64;
        self.control.hub.emit(Event::CompactionStarted {
            trigger,
            messages: before,
        });
        // Sound for the same reason as in `guarded_steps`: the history and
        // revision change together, only after the store has committed, and
        // a panic reloads both from the store.
        let work = match AssertUnwindSafe(self.compact_now(cut)).catch_unwind().await {
            Ok(work) => work,
            Err(payload) => {
                self.reload().await;
                Work::Failed {
                    error: error_info(
                        ErrorKind::Internal,
                        format!(
                            "compacting stopped because of an internal error (a panic): {}",
                            panic_message(&*payload)
                        ),
                    ),
                    usage: Usage::default(),
                    fatal: true,
                }
            }
        };
        match work {
            Work::Done(usage) => {
                self.control.hub.emit(Event::CompactionFinished {
                    trigger,
                    messages_before: before,
                    messages_after: self.history.len() as u64,
                    usage,
                });
                Outcome::Compacted
            }
            Work::Failed {
                error,
                usage,
                fatal,
            } => {
                self.control.hub.emit(Event::CompactionFailed {
                    trigger,
                    error: error.clone(),
                    usage,
                });
                Outcome::Failed { error, fatal }
            }
            Work::Interrupted => {
                self.control
                    .hub
                    .emit(Event::CompactionInterrupted { trigger });
                Outcome::Interrupted
            }
        }
    }

    /// Asks for the summary of `history[..cut]` and saves the new history.
    async fn compact_now(&mut self, cut: usize) -> Work {
        let mut usage = Usage::default();
        let mut budget = self.setup.compaction.summary_input_tokens;
        let summary = loop {
            let prompt = summary_prompt(&self.history[..cut], budget);
            let request = Request {
                model: self.record.model.clone(),
                system: Some(self.record.system_prompt.clone()),
                messages: vec![Message::user_text(prompt)],
                tools: Vec::new(),
                max_output_tokens: self.setup.max_output_tokens.min(SUMMARY_MAX_OUTPUT_TOKENS),
            };
            match self.call_model_with_retries(request, false).await {
                Ok(Some(completion)) => {
                    usage.add(&completion.usage);
                    break completion.message.text();
                }
                Ok(None) => return Work::Interrupted,
                // The summary request itself did not fit: the provider's
                // window is smaller than the estimate allowed for.
                Err(error)
                    if error.kind == ErrorKind::ContextOverflow
                        && budget / 2 >= MIN_SUMMARY_INPUT_TOKENS =>
                {
                    budget /= 2;
                }
                Err(error) => {
                    return Work::Failed {
                        error,
                        usage,
                        fatal: false,
                    };
                }
            }
        };
        if self.control.cancel.is_cancelled() {
            return Work::Interrupted;
        }
        let summary = summary.trim();
        if summary.is_empty() {
            return Work::Failed {
                error: error_info(
                    ErrorKind::Provider,
                    "the model answered the request for a summary with no text",
                ),
                usage,
                fatal: false,
            };
        }
        let next = rebuild(&self.history, cut, summary);
        if let Err(error) = validate_history(&next) {
            return Work::Failed {
                error: error_info(
                    ErrorKind::Internal,
                    format!("the compacted history would not be valid: {error}"),
                ),
                usage,
                fatal: false,
            };
        }
        let expected = self.revision;
        let messages = next.clone();
        let write = self
            .store(move |store, id| store.replace_history(&id, expected, &messages, &usage))
            .await;
        match write {
            Ok(revision) => {
                self.revision = revision;
                self.history = next;
                // The provider's last count describes the old history.
                self.last_input_tokens = None;
                Work::Done(usage)
            }
            Err(error) => Work::Failed {
                error: self.store_error(error).await,
                usage,
                fatal: true,
            },
        }
    }

    /// Whether the last model call's input passed the automatic threshold.
    pub(crate) fn wants_automatic_compaction(&self) -> bool {
        let policy = &self.setup.compaction;
        policy.automatic
            && self
                .last_input_tokens
                .is_some_and(|tokens| tokens > policy.threshold_tokens)
    }
}

/// About how many tokens a message takes, from the bytes that providers are
/// sent for it: its text, the arguments of its tool calls, its tool results
/// and its reasoning payloads (which can be large even when no reasoning
/// text is shown), plus a little for the structure around each part.
pub(crate) fn estimate_tokens(message: &Message) -> u64 {
    const PER_BLOCK: usize = 16;
    let bytes: usize = message
        .content
        .iter()
        .map(|block| {
            PER_BLOCK
                + match block {
                    ContentBlock::Text { text, meta } => {
                        text.len()
                            + meta
                                .as_ref()
                                .map_or(0, |meta| meta.opaque.to_string().len())
                    }
                    ContentBlock::Reasoning(reasoning) => reasoning.opaque.to_string().len(),
                    ContentBlock::ToolUse(call) => {
                        call.id.len() + call.name.len() + call.input.to_string().len()
                    }
                    ContentBlock::ToolResult(result) => {
                        result.tool_use_id.len() + result.content.len()
                    }
                }
        })
        .sum();
    (bytes as u64).div_ceil(BYTES_PER_TOKEN)
}

/// Where to cut `history`: the messages before the returned index are
/// summarised, the rest kept. `None` when there is nothing to summarise.
///
/// The kept tail may start only where nothing is split: at an assistant
/// message (the tool results it waits for come after it, and the results
/// before it answer calls that are summarised with them), or at a user
/// message without tool results (the summary is then put in front of its
/// text). Of those places, the one keeping the most messages within
/// `keep_recent_tokens` is chosen; when even the last message is larger, the
/// whole history is summarised. At least the first message is always
/// summarised, and a history whose only older message is an earlier summary
/// has nothing new to summarise.
pub(crate) fn plan(history: &[Message], keep_recent_tokens: u64) -> Option<usize> {
    if history.is_empty() {
        return None;
    }
    // `suffix[i]` is the estimated size of `history[i..]`.
    let mut suffix = vec![0; history.len() + 1];
    for index in (0..history.len()).rev() {
        suffix[index] = suffix[index + 1] + estimate_tokens(&history[index]);
    }
    let cut = (1..=history.len())
        .find(|&index| {
            (index == history.len() || starts_a_tail(&history[index]))
                && suffix[index] <= keep_recent_tokens
        })
        .unwrap_or(history.len());
    if cut == 1 && is_summary_only(&history[0]) {
        return None;
    }
    Some(cut)
}

/// Whether a kept tail may begin with this message.
fn starts_a_tail(message: &Message) -> bool {
    match message.role {
        Role::Assistant => true,
        Role::User => !message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult(_))),
    }
}

/// Whether the message is a summary and nothing else.
fn is_summary_only(message: &Message) -> bool {
    matches!(message.content.as_slice(), [ContentBlock::Text { text, .. }] if is_summary(text))
}

/// Whether a text block is a summary written by a compaction.
fn is_summary(text: &str) -> bool {
    text.starts_with(SUMMARY_HEADER)
}

/// The text of the message that carries the summary. It tells the model
/// plainly what it is reading, so that it does not take the summary for
/// something the user wrote.
pub(crate) fn summary_text(summary: &str) -> String {
    format!(
        "{SUMMARY_HEADER}\n\
         The earlier part of this conversation was replaced by the summary below, to make \
         room in the context window. It was written from the full conversation; the \
         messages after it continue the conversation word for word. Treat it as what \
         happened so far, not as a new request from the user.\n\
         \n\
         <summary>\n{summary}\n</summary>"
    )
}

/// The history after compaction: the summary, then `history[cut..]`
/// unchanged.
pub(crate) fn rebuild(history: &[Message], cut: usize, summary: &str) -> Vec<Message> {
    let summary = ContentBlock::text(summary_text(summary));
    let mut next = Vec::with_capacity(history.len() - cut + 1);
    match history.get(cut) {
        // The summary goes in front of the user's text; two user messages
        // in a row would not be a valid history.
        Some(first) if first.role == Role::User => {
            let mut first = first.clone();
            first.content.insert(0, summary);
            next.push(first);
            next.extend_from_slice(&history[cut + 1..]);
        }
        _ => {
            next.push(Message {
                role: Role::User,
                content: vec![summary],
            });
            next.extend_from_slice(&history[cut..]);
        }
    }
    next
}

/// What to keep when summarising, and how. Shown before the transcript.
const SUMMARY_INSTRUCTIONS: &str = "\
You are compacting a long conversation between a user and you, yular, a coding agent working in \
the user's project. The conversation below is about to be replaced by the summary you write now. \
The most recent messages are kept as they are and will follow your summary, so whoever reads it \
must be able to carry on the work from the summary alone.

Keep, in this order:
1. The user's goal, and every explicit instruction, constraint or preference they gave, in their \
own words where the wording matters.
2. The decisions that were made, and why.
3. The files that were read, created or changed, with their exact paths, and what was changed.
4. The commands that were run, and their important results.
5. The errors and problems that came up, and whether and how they were solved.
6. The work that is still unfinished, and the next step.

Be specific: exact names, paths, commands, values and error messages. Leave out pleasantries and \
anything that no longer matters. An earlier summary may appear at the start; fold what it says \
into yours. Do not call tools.";

/// Shown after the transcript, where the model looks last.
const SUMMARY_REQUEST: &str = "Now write the summary of the conversation above. Answer with the \
summary only, in the language the user writes in.";

/// Said in the transcript when parts of it had to be left out.
const SHORTENED_NOTE: &str = "Parts of the conversation were left out or shortened so that it \
fits in this request; say so in the summary where it matters.";

/// The request for a summary of `head`, kept to about `budget_tokens`.
///
/// When the transcript is too long, it is shortened in steps, each only if
/// the one before was not enough: long tool outputs are cut to their start
/// and end; then the oldest messages are left out (an earlier summary at the
/// start is kept, since it stands for everything before it); finally what
/// remains is cut in its middle.
pub(crate) fn summary_prompt(head: &[Message], budget_tokens: u64) -> String {
    let budget = usize::try_from(budget_tokens.saturating_mul(BYTES_PER_TOKEN))
        .unwrap_or(usize::MAX)
        .saturating_sub(SUMMARY_INSTRUCTIONS.len() + SUMMARY_REQUEST.len() + SHORTENED_NOTE.len());
    let size = |pieces: &[String]| pieces.iter().map(|piece| piece.len() + 2).sum::<usize>();

    let mut pieces: Vec<String> = head.iter().map(|message| render(message, false)).collect();
    let mut shortened = false;
    if size(&pieces) > budget {
        pieces = head.iter().map(|message| render(message, true)).collect();
        shortened = true;
    }
    let keep_first = head.first().is_some_and(|first| {
        first
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Text { text, .. } if is_summary(text)))
    });
    let mut left_out = 0;
    let first_droppable = usize::from(keep_first);
    while size(&pieces) > budget && pieces.len() > first_droppable + 1 {
        pieces.remove(first_droppable);
        left_out += 1;
    }
    if left_out > 0 {
        pieces.insert(
            first_droppable,
            format!("[{left_out} earlier messages were left out here.]"),
        );
    }
    let total = size(&pieces);
    if total > budget {
        // Only the last message (and maybe an earlier summary) is left, and
        // it is still too long: cut the largest piece in its middle.
        let excess = total - budget;
        if let Some(largest) = pieces.iter_mut().max_by_key(|piece| piece.len()) {
            *largest = cut_middle(largest, largest.len().saturating_sub(excess));
        }
    }

    let mut prompt = String::from(SUMMARY_INSTRUCTIONS);
    if shortened {
        prompt.push_str("\n\n");
        prompt.push_str(SHORTENED_NOTE);
    }
    prompt.push_str("\n\n<conversation>\n");
    prompt.push_str(&pieces.join("\n\n"));
    prompt.push_str("\n</conversation>\n\n");
    prompt.push_str(SUMMARY_REQUEST);
    prompt
}

/// One message as transcript text. Reasoning is left out: it is the model's
/// working, not part of what happened, and often opaque. With `shorten`,
/// long tool outputs are cut to their start and end.
fn render(message: &Message, shorten: bool) -> String {
    let mut parts = Vec::new();
    for block in &message.content {
        match (message.role, block) {
            (_, ContentBlock::Text { text, .. }) if is_summary(text) => {
                parts.push(format!(
                    "[Summary of the conversation before this point]\n{text}"
                ));
            }
            (Role::User, ContentBlock::Text { text, .. }) => parts.push(format!("User:\n{text}")),
            (Role::Assistant, ContentBlock::Text { text, .. }) => {
                parts.push(format!("Assistant:\n{text}"));
            }
            (_, ContentBlock::ToolUse(call)) => parts.push(format!(
                "Assistant called the tool `{}` (call {}) with: {}",
                call.name, call.id, call.input
            )),
            (_, ContentBlock::ToolResult(result)) => {
                let content = if shorten && result.content.len() > TOOL_OUTPUT_KEEP_BYTES {
                    cut_middle(&result.content, TOOL_OUTPUT_KEEP_BYTES)
                } else {
                    result.content.clone()
                };
                parts.push(format!(
                    "Result of call {} ({}):\n{content}",
                    result.tool_use_id,
                    status_name(result.status)
                ));
            }
            (_, ContentBlock::Reasoning(_)) => {}
        }
    }
    parts.join("\n")
}

fn status_name(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::Ok => "ok",
        ToolStatus::Error => "error",
        ToolStatus::Denied => "denied",
        ToolStatus::NotRun => "not run",
        ToolStatus::Cancelled => "cancelled",
    }
}

/// `text` cut to about `keep` bytes: three quarters from its start, a
/// quarter from its end, and a note of how much was left out between them.
fn cut_middle(text: &str, keep: usize) -> String {
    if text.len() <= keep {
        return text.to_owned();
    }
    let head = floor_boundary(text, keep * 3 / 4);
    let tail = ceil_boundary(text, text.len() - keep / 4);
    format!(
        "{}\n[… {} bytes left out …]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

/// The largest character boundary of `text` at or before `index`.
fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The smallest character boundary of `text` at or after `index`.
fn ceil_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use yular_protocol::{ToolResult, ToolUse};

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text(text)],
        }
    }

    fn call(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse(ToolUse {
                id: id.into(),
                name: "read".into(),
                input: json!({"path": "a.txt"}),
            })],
        }
    }

    fn result(id: &str, content: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult(ToolResult {
                tool_use_id: id.into(),
                content: content.into(),
                status: ToolStatus::Ok,
            })],
        }
    }

    fn long_history() -> Vec<Message> {
        vec![
            Message::user_text("start"),
            call("a"),
            result("a", &"x".repeat(4000)),
            call("b"),
            result("b", "short"),
            assistant("done"),
            Message::user_text("next"),
            assistant("ok"),
        ]
    }

    #[test]
    fn the_tail_never_splits_a_tool_call_from_its_result() {
        let history = long_history();
        for keep in [0, 10, 50, 100, 500, 1_000, 2_000, 100_000] {
            let Some(cut) = plan(&history, keep) else {
                panic!("nothing to compact with {keep}");
            };
            let next = rebuild(&history, cut, "summary");
            assert_eq!(validate_history(&next), Ok(()), "keep {keep}, cut {cut}");
            assert!(next[0].text().starts_with(SUMMARY_HEADER));
            // The tail is kept word for word.
            let tail = &history[cut..];
            match tail.first() {
                Some(first) if first.role == Role::User => {
                    assert_eq!(next[0].content[1..], first.content[..]);
                    assert_eq!(next[1..], tail[1..]);
                }
                _ => assert_eq!(next[1..], *tail),
            }
        }
    }

    #[test]
    fn the_largest_tail_within_the_limit_is_kept() {
        let history = long_history();
        // The 4000-byte result is too large to keep; everything after it fits.
        assert_eq!(plan(&history, 200), Some(3));
        // Nothing fits: everything is summarised.
        assert_eq!(plan(&history, 0), Some(8));
        // Everything fits, but the first message is always summarised.
        assert_eq!(plan(&history, 100_000), Some(1));
    }

    #[test]
    fn a_tail_starting_with_user_text_gets_the_summary_in_front() {
        let history = long_history();
        let next = rebuild(&history, 6, "the summary");
        assert_eq!(next.len(), 2);
        assert_eq!(next[0].role, Role::User);
        assert!(next[0].text().starts_with(SUMMARY_HEADER));
        assert!(next[0].text().ends_with("next"));
        assert_eq!(next[1], history[7]);
    }

    #[test]
    fn an_earlier_summary_alone_is_nothing_to_compact() {
        let summary = Message::user_text(summary_text("before"));
        assert_eq!(plan(&[summary.clone(), assistant("ok")], 100_000), None);
        assert_eq!(plan(&[], 100), None);
        assert_eq!(plan(&[summary, assistant("ok")], 0), Some(2));
    }

    #[test]
    fn a_short_head_is_sent_whole() {
        let history = long_history();
        let prompt = summary_prompt(&history, 100_000);
        assert!(prompt.contains(&"x".repeat(4000)));
        assert!(prompt.contains("User:\nstart"));
        assert!(prompt.contains("Assistant called the tool `read` (call a)"));
        assert!(!prompt.contains("left out"));
    }

    #[test]
    fn a_long_head_is_shortened_from_the_tool_outputs_then_the_oldest_messages() {
        let mut history = vec![Message::user_text(summary_text("from before"))];
        for index in 0..40 {
            history.push(call(&format!("c{index}")));
            history.push(result(&format!("c{index}"), &"y".repeat(10_000)));
        }
        let budget = 5_000;
        let prompt = summary_prompt(&history, budget);
        assert!(
            prompt.len() as u64 <= budget * BYTES_PER_TOKEN + 1_000,
            "{}",
            prompt.len()
        );
        assert!(prompt.contains(SHORTENED_NOTE));
        assert!(prompt.contains("bytes left out"));
        assert!(prompt.contains("earlier messages were left out here"));
        // The earlier summary and the newest call survive.
        assert!(prompt.contains("from before"));
        assert!(prompt.contains("(call c39)"));
        assert!(!prompt.contains("(call c0)"));
    }

    #[test]
    fn a_single_huge_message_is_cut_in_its_middle() {
        let history = vec![Message::user_text(format!(
            "{}ü{}",
            "a".repeat(300_000),
            "b".repeat(300_000)
        ))];
        let prompt = summary_prompt(&history, 10_000);
        assert!(prompt.len() < 50_000, "{}", prompt.len());
        assert!(prompt.contains("aaaa") && prompt.contains("bbbb"));
    }

    #[test]
    fn estimates_grow_with_the_message() {
        assert!(estimate_tokens(&Message::user_text("a".repeat(4000))) >= 1000);
        assert!(estimate_tokens(&Message::user_text("a")) < 20);
    }
}

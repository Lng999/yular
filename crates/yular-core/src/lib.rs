//! The agent loop, session state and context management.
//!
//! An [`Agent`] holds one conversation with a model. Each call to
//! [`Agent::run_turn`] adds the user's input to the conversation, then calls
//! the model, runs the tools it asks for, feeds their results back, and
//! repeats until the model gives its final answer.
//!
//! This crate knows nothing about any user interface. It reports what happens
//! through an [`EventSink`] and asks for permission through an [`Approver`];
//! a terminal front end and a desktop app are both just implementations of
//! those two traits.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use yular_protocol::{
    AgentEvent, ApprovalDecision, ApprovalRequest, ContentBlock, HistoryError, Message, Role,
    StopReason, ToolResult, ToolSpec, ToolStatus, ToolUse, Usage, validate_history,
};
use yular_providers::{Completion, Provider, ProviderError, Request, StreamEvent};
use yular_tools::{Tool, ToolContext};

/// The settings an [`Agent`] runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// The provider's id for the model to call.
    pub model: String,
    /// The system prompt sent with every model call. An empty string sends none.
    pub system_prompt: String,
    /// The most tokens the model may generate in one model call.
    pub max_output_tokens: u32,
    /// How many model calls one turn may make before it is stopped. This is
    /// the guard against a model that keeps calling tools forever.
    pub max_steps: usize,
    /// The working directory, as an absolute path. Tools resolve relative
    /// paths against it (it becomes [`ToolContext::cwd`]).
    pub cwd: PathBuf,
}

/// Receives the events of a turn synchronously, in order, as they happen.
///
/// `emit` is called from inside the agent loop, so it should return quickly:
/// print, forward to a channel, or store, but do not wait on anything slow.
pub trait EventSink: Send + Sync {
    /// Handles one event.
    fn emit(&self, event: AgentEvent);
}

/// Lets a front end receive events on another task, such as a UI task.
impl EventSink for tokio::sync::mpsc::UnboundedSender<AgentEvent> {
    fn emit(&self, event: AgentEvent) {
        // If the receiver is gone, nobody is listening any more. That is not a
        // reason to stop the agent, so the error is deliberately ignored.
        let _ = self.send(event);
    }
}

/// Decides whether a tool call that changes something may run.
///
/// Only tools that are not read-only are submitted for approval. A front end
/// typically asks the user; an automated runner may allow everything.
#[async_trait]
pub trait Approver: Send + Sync {
    /// Answers one approval request. May wait as long as needed, for example
    /// for the user to type an answer.
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalDecision;
}

/// How a successful turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// Why the final model call of the turn stopped.
    pub stop_reason: StopReason,
    /// Token counts summed over every model call of the turn.
    pub usage: Usage,
    /// How many model calls the turn made.
    pub steps: usize,
}

/// Why a turn failed.
///
/// After any of these errors the conversation history is still valid, so the
/// next call to [`Agent::run_turn`] can carry on from where this one stopped.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AgentError {
    /// A model call failed.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// The turn used every model call it was allowed without finishing.
    #[error("the turn was stopped after {max_steps} model calls without finishing")]
    StepLimit {
        /// The limit that was reached (see [`AgentConfig::max_steps`]).
        max_steps: usize,
    },
    /// The conversation would have broken the rules of [`validate_history`],
    /// so no request was sent. This is a bug in the core, except for one
    /// case: input with no visible text, which is refused before it is added
    /// to the history.
    #[error("the conversation history is invalid: {0}")]
    InvalidHistory(#[from] HistoryError),
}

/// One conversation with a model, plus the tools it may use.
pub struct Agent {
    provider: Arc<dyn Provider>,
    tools: Vec<Arc<dyn Tool>>,
    // Computed once: the specs do not change, and every model call needs them.
    tool_specs: Vec<ToolSpec>,
    config: AgentConfig,
    history: Vec<Message>,
}

impl Agent {
    /// Creates an agent with an empty conversation.
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        config: AgentConfig,
    ) -> Self {
        let tool_specs = tools.iter().map(|tool| tool.spec()).collect();
        Self {
            provider,
            tools,
            tool_specs,
            config,
            history: Vec::new(),
        }
    }

    /// The conversation so far.
    ///
    /// It is always valid in the sense of [`validate_history`], except that it
    /// is empty before the first turn and may end with an assistant message.
    /// This holds after a failed turn too.
    pub fn history(&self) -> &[Message] {
        &self.history
    }

    /// Runs one turn: from the user's `input` to the model's final answer.
    ///
    /// Progress is reported to `sink` as it happens. Tool calls that are not
    /// read-only are submitted to `approver` before they run.
    ///
    /// Input that is empty or only whitespace is refused with
    /// [`AgentError::InvalidHistory`] and leaves the history unchanged.
    pub async fn run_turn(
        &mut self,
        input: String,
        sink: &dyn EventSink,
        approver: &dyn Approver,
    ) -> Result<TurnOutcome, AgentError> {
        self.add_user_input(input)?;
        // One token for the whole turn, handed to every tool call. Nothing
        // cancels it yet; interrupting a turn will, and the tools already
        // know how to stop when it does.
        let cancel = CancellationToken::new();

        let mut usage = Usage::default();
        let mut steps = 0;
        loop {
            if steps >= self.config.max_steps {
                return Err(AgentError::StepLimit {
                    max_steps: self.config.max_steps,
                });
            }
            steps += 1;

            let completion = self.call_model(sink).await?;
            sink.emit(AgentEvent::StepFinished {
                usage: completion.usage,
            });
            usage.add(&completion.usage);

            let Completion {
                mut message,
                stop_reason,
                ..
            } = completion;
            // Providers may produce text blocks with nothing visible in them
            // (an empty block before a tool call, a lone newline). They carry
            // nothing, and a valid history has none, so they go.
            message.content.retain(|block| match block {
                ContentBlock::Text { text, .. } => !text.trim().is_empty(),
                _ => true,
            });
            let tool_uses: Vec<ToolUse> = message.tool_uses().cloned().collect();

            if !tool_uses.is_empty() && stop_reason == StopReason::ToolUse {
                // The model is waiting for tool results: run the tools and go
                // round again. The assistant message is only added once all its
                // results exist, and both are added together. That way the
                // history never ends with an unanswered tool use, even if this
                // future is dropped while a tool or an approval is pending.
                let mut results = Vec::with_capacity(tool_uses.len());
                for tool_use in &tool_uses {
                    let result = self
                        .handle_tool_use(tool_use, sink, approver, &cancel)
                        .await;
                    emit_tool_call_finished(sink, &result);
                    results.push(result);
                }
                self.history.push(message);
                self.history.push(tool_results_message(results));
                continue;
            }

            if !tool_uses.is_empty() {
                // The model asked for tools but did not finish its response
                // (for example it hit the output limit), so its tool calls may
                // be incomplete and are not run. Each one still needs an answer
                // to keep the history valid.
                let results: Vec<ToolResult> = tool_uses
                    .iter()
                    .map(|tool_use| ToolResult {
                        tool_use_id: tool_use.id.clone(),
                        content: cut_off_message(&stop_reason),
                        status: ToolStatus::NotRun,
                    })
                    .collect();
                for result in &results {
                    emit_tool_call_finished(sink, result);
                }
                self.history.push(message);
                self.history.push(tool_results_message(results));
            } else if !message.content.is_empty() {
                // An assistant message without any content is useless, and some
                // providers reject one, so it is left out.
                self.history.push(message);
            }

            sink.emit(AgentEvent::TurnFinished {
                stop_reason: stop_reason.clone(),
                usage,
            });
            return Ok(TurnOutcome {
                stop_reason,
                usage,
                steps,
            });
        }
    }

    /// Adds the user's input to the history, keeping roles alternating.
    fn add_user_input(&mut self, input: String) -> Result<(), HistoryError> {
        if input.trim().is_empty() {
            // A valid history has no blank text. Refusing the input here,
            // before it is stored, keeps one bad line from making every
            // later turn fail too.
            let index = match self.history.last() {
                Some(last) if last.role == Role::User => self.history.len() - 1,
                _ => self.history.len(),
            };
            return Err(HistoryError::BlankText { index });
        }
        let text = ContentBlock::text(input);
        match self.history.last_mut() {
            // After a failed turn the history already ends with a user message
            // (the previous input, or tool results). Two user messages in a row
            // would be invalid, so the new input joins that message.
            Some(last) if last.role == Role::User => last.content.push(text),
            _ => self.history.push(Message {
                role: Role::User,
                content: vec![text],
            }),
        }
        Ok(())
    }

    /// Makes one model call, forwarding streamed text to `sink`, and returns
    /// the finished response.
    async fn call_model(&self, sink: &dyn EventSink) -> Result<Completion, AgentError> {
        // Providers may rely on a valid history. Sending an invalid one would
        // only earn a rejection from the provider, with a less clear message.
        validate_history(&self.history)?;
        let request = Request {
            model: self.config.model.clone(),
            system: if self.config.system_prompt.is_empty() {
                None
            } else {
                Some(self.config.system_prompt.clone())
            },
            messages: self.history.clone(),
            tools: self.tool_specs.clone(),
            max_output_tokens: self.config.max_output_tokens,
        };

        let mut stream = self.provider.stream(request).await?;
        while let Some(item) = stream.next().await {
            match item? {
                StreamEvent::TextDelta(text) => sink.emit(AgentEvent::TextDelta { text }),
                StreamEvent::ReasoningDelta(text) => sink.emit(AgentEvent::ReasoningDelta { text }),
                StreamEvent::Completed(mut completion) => {
                    // The provider contract promises this already; enforcing it
                    // here keeps a buggy provider from breaking the alternation.
                    completion.message.role = Role::Assistant;
                    return Ok(completion);
                }
            }
        }
        Err(AgentError::Provider(ProviderError::Protocol(
            "the response ended before it was complete".to_owned(),
        )))
    }

    /// Decides what to do with one tool use and returns the result that will
    /// be shown to the model.
    async fn handle_tool_use(
        &self,
        tool_use: &ToolUse,
        sink: &dyn EventSink,
        approver: &dyn Approver,
        cancel: &CancellationToken,
    ) -> ToolResult {
        let Some(tool) = self.find_tool(&tool_use.name) else {
            return ToolResult {
                tool_use_id: tool_use.id.clone(),
                content: self.unknown_tool_message(&tool_use.name),
                status: ToolStatus::Error,
            };
        };

        let summary = tool.summarize(&tool_use.input);

        if !tool.is_read_only() {
            let request = ApprovalRequest {
                tool_use_id: tool_use.id.clone(),
                tool_name: tool_use.name.clone(),
                summary: summary.clone(),
                input: tool_use.input.clone(),
            };
            if let ApprovalDecision::Deny { reason } = approver.approve(&request).await {
                return ToolResult {
                    tool_use_id: tool_use.id.clone(),
                    content: denied_message(reason.as_deref()),
                    status: ToolStatus::Denied,
                };
            }
        }

        sink.emit(AgentEvent::ToolCallStarted {
            id: tool_use.id.clone(),
            name: tool_use.name.clone(),
            summary,
        });
        let context = ToolContext {
            cwd: self.config.cwd.clone(),
            cancel: cancel.clone(),
        };
        let output = tool.call(tool_use.input.clone(), &context).await;
        let status = if !output.is_error {
            // A tool that finished despite being cancelled did its work.
            ToolStatus::Ok
        } else if cancel.is_cancelled() {
            ToolStatus::Cancelled
        } else {
            ToolStatus::Error
        };
        ToolResult {
            tool_use_id: tool_use.id.clone(),
            content: output.content,
            status,
        }
    }

    fn find_tool(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools
            .iter()
            .zip(&self.tool_specs)
            .find(|(_, spec)| spec.name == name)
            .map(|(tool, _)| tool)
    }

    /// Tells the model which tools really exist, so it can correct itself.
    fn unknown_tool_message(&self, name: &str) -> String {
        if self.tool_specs.is_empty() {
            return format!("There is no tool named `{name}`. No tools are available.");
        }
        let names: Vec<&str> = self
            .tool_specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect();
        format!(
            "There is no tool named `{name}`. The available tools are: {}.",
            names.join(", ")
        )
    }
}

fn emit_tool_call_finished(sink: &dyn EventSink, result: &ToolResult) {
    sink.emit(AgentEvent::ToolCallFinished {
        id: result.tool_use_id.clone(),
        content: result.content.clone(),
        is_error: result.is_error(),
    });
}

fn tool_results_message(results: Vec<ToolResult>) -> Message {
    Message {
        role: Role::User,
        content: results.into_iter().map(ContentBlock::ToolResult).collect(),
    }
}

// The messages below are written for the model, not for the user, which is
// why they stay in the core and are not translated.

fn denied_message(reason: Option<&str>) -> String {
    match reason {
        Some(reason) => {
            format!("The user denied this tool call, so it did not run. Their reason: {reason}")
        }
        None => "The user denied this tool call, so it did not run.".to_owned(),
    }
}

fn cut_off_message(stop_reason: &StopReason) -> String {
    let why = match stop_reason {
        StopReason::MaxTokens => "it reached the output token limit".to_owned(),
        StopReason::Refusal => "the model refused to continue".to_owned(),
        StopReason::EndTurn => "it ended without waiting for tool results".to_owned(),
        StopReason::ToolUse => "it was incomplete".to_owned(),
        StopReason::Other(other) => format!("it stopped early ({other})"),
    };
    format!(
        "This tool call was not run because the response was cut off: {why}. \
         If it is still needed, make the call again, keeping the arguments shorter if necessary."
    )
}

/// The system prompt yular uses unless the user supplies their own.
///
/// It stays short on purpose: the tools describe themselves through their
/// specs, so this only sets the scene and a few working habits.
pub fn default_system_prompt(cwd: &Path) -> String {
    format!(
        "You are yular, a coding agent working in the user's terminal. You help with \
software engineering tasks by reading and changing files and running commands with \
the tools you have.

Working directory: {cwd}
Operating system: {os}

How to work:
- Read a file before you edit it.
- Prefer the `edit` tool for changes to existing files; rewrite a whole file only \
when most of it changes.
- Keep going until the task is done, then say briefly what you did.
- If something failed or you could not finish, say so plainly instead of guessing.",
        cwd = cwd.display(),
        os = operating_system_name(),
    )
}

fn operating_system_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

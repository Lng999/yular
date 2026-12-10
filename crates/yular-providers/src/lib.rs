//! Model provider clients (HTTP + streaming) behind one common interface.
//!
//! The core talks to every model through the [`Provider`] trait and never sees
//! a provider's wire format. Each provider module translates yular's neutral
//! [`Message`] history into a request, and the provider's streamed response
//! back into [`StreamEvent`]s.

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::Stream;
use yular_protocol::{Message, StopReason, ToolSpec, Usage};

pub mod anthropic;
pub mod openai;

pub use anthropic::AnthropicProvider;
pub use openai::OpenAiProvider;

/// One model call.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The provider's id for the model to call.
    pub model: String,
    /// The system prompt, if any.
    pub system: Option<String>,
    /// The conversation so far. Never empty; the last message has role `User`.
    pub messages: Vec<Message>,
    /// The tools the model may call. May be empty.
    pub tools: Vec<ToolSpec>,
    /// The most tokens the model may generate in this call.
    pub max_output_tokens: u32,
}

/// One item of a streamed model response.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A piece of the answer text, for display as it arrives.
    TextDelta(String),
    /// A piece of human-readable reasoning text, for display as it arrives.
    ReasoningDelta(String),
    /// The response is complete. Always the last item of a successful stream.
    Completed(Completion),
}

/// A finished model response.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    /// The whole assistant message, assembled from the stream. Its role is
    /// `Assistant`, and the `input` of every tool use is a parsed JSON object.
    pub message: Message,
    /// Why the model stopped.
    pub stop_reason: StopReason,
    /// Token counts for this call.
    pub usage: Usage,
}

/// The stream a [`Provider`] returns.
///
/// On success it yields zero or more deltas followed by exactly one
/// [`StreamEvent::Completed`], then ends. On failure it yields one `Err` and
/// ends; nothing follows an `Err`. The text of all `TextDelta`s concatenated
/// equals the text of the completed message.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// A model provider.
#[async_trait]
pub trait Provider: Send + Sync {
    /// A short, stable, lowercase id such as `"anthropic"`. Also used to tag
    /// the reasoning blocks this provider produces.
    fn id(&self) -> &'static str;

    /// The model used when the user does not choose one.
    fn default_model(&self) -> &'static str;

    /// Starts a model call and returns its response as a stream.
    ///
    /// Failures that happen before the response starts (bad credentials, a
    /// rejected request, no connection) are returned here; failures after that
    /// arrive through the stream.
    async fn stream(&self, request: Request) -> Result<EventStream, ProviderError>;
}

/// Why a model call failed.
///
/// The variants are the distinctions the core needs to decide what to do next:
/// tell the user to fix something, or (in a later stage) wait and retry.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    /// The credentials are missing, wrong, or not allowed to use the model.
    #[error("authentication failed: {0}")]
    Auth(String),
    /// Too many requests or tokens. Retrying later can succeed.
    #[error("rate limited: {message}")]
    RateLimited {
        /// How long the provider asked us to wait, if it said.
        retry_after: Option<Duration>,
        /// The provider's message.
        message: String,
    },
    /// The provider is temporarily unable to serve the request. Retrying later
    /// can succeed.
    #[error("provider overloaded: {0}")]
    Overloaded(String),
    /// The provider rejected the request itself. Retrying unchanged cannot
    /// succeed.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// Any other error response from the provider.
    #[error("provider returned HTTP {status}: {message}")]
    Api {
        /// The HTTP status code.
        status: u16,
        /// The provider's message.
        message: String,
    },
    /// The request could not be sent or the connection broke.
    #[error("network error: {0}")]
    Network(String),
    /// The provider's response did not have the expected shape.
    #[error("malformed response from provider: {0}")]
    Protocol(String),
}

mod sign_in;

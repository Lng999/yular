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
/// tell the user to fix something, or wait and retry (see
/// [`ProviderError::is_retryable`]).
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
    /// The request does not fit in the model's context window: the
    /// conversation is longer than the model can read, or the answer ran
    /// into the end of the window.
    ///
    /// Kept apart from [`ProviderError::InvalidRequest`] because, unlike
    /// other rejected requests, this one has a cure the core can apply on
    /// its own: a shorter conversation (compaction). Each provider decides
    /// what counts as this in one place, where it translates its errors, so
    /// nothing else ever looks at error text.
    #[error("the conversation does not fit in the model's context window: {0}")]
    ContextOverflow(String),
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

/// The HTTP statuses that mean the provider could not serve the request
/// right now, not that the request is wrong: an internal error (500), a
/// gateway that could not reach the model (502, 504), "temporarily
/// unavailable" (503) and Anthropic's own "overloaded" (529).
const TEMPORARY_STATUSES: [u16; 5] = [500, 502, 503, 504, 529];

impl ProviderError {
    /// Whether sending the same request again a little later can succeed.
    ///
    /// True for rate limits, overload, network failures (timeouts included)
    /// and the temporary server statuses 500, 502, 503, 504 and 529. The
    /// providers sort those statuses into different variants (Anthropic
    /// reports 502 and 504 as [`ProviderError::Api`], OpenAI as
    /// [`ProviderError::Overloaded`]; a stream's `server_error` or
    /// `api_error` arrives as `Api` with status 500), so the decision looks
    /// at the status rather than the variant and comes out the same for
    /// every provider. Rejected credentials, a rejected request, a response
    /// yular cannot read and any other status fail the same way every time,
    /// so they are never retried. Neither is a context overflow: only a
    /// shorter conversation cures it.
    pub fn is_retryable(&self) -> bool {
        match self {
            ProviderError::RateLimited { .. }
            | ProviderError::Overloaded(_)
            | ProviderError::Network(_) => true,
            ProviderError::Api { status, .. } => TEMPORARY_STATUSES.contains(status),
            ProviderError::Auth(_)
            | ProviderError::InvalidRequest(_)
            | ProviderError::ContextOverflow(_)
            | ProviderError::Protocol(_) => false,
        }
    }

    /// How long the provider asked to wait before the next request, if it
    /// said (a `retry-after` header on a rate-limit response).
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            ProviderError::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

/// How long a model call may wait on the network before it fails.
///
/// Without these limits a connection that silently stops delivering data (a
/// dropped Wi-Fi link, a proxy that keeps the socket open but forwards
/// nothing) leaves a turn hanging until the user cancels it.
///
/// There is deliberately no limit on a call's total duration: a long answer
/// that keeps streaming is healthy and must not be cut off. Only silence is
/// treated as a failure. A timeout surfaces as [`ProviderError::Network`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// The longest wait for a connection (TCP and TLS) to the provider.
    pub connect: Duration,
    /// The longest time the provider may send nothing at all, either while
    /// the response has not started yet or between two pieces of it.
    pub idle: Duration,
}

impl Timeouts {
    /// The default [`Timeouts::connect`].
    ///
    /// Opening a connection takes well under a second on a working network,
    /// so 30 seconds only ever fires when the provider is unreachable, while
    /// still leaving room for slow DNS or a congested link.
    pub const DEFAULT_CONNECT: Duration = Duration::from_secs(30);

    /// The default [`Timeouts::idle`].
    ///
    /// Reasoning models can think for minutes before they send the first
    /// visible token. Anthropic interleaves `ping` events into its streams,
    /// but OpenAI's Responses API may stay silent while a model reasons, and
    /// before the response headers arrive no provider sends anything. Five
    /// minutes is long enough not to cut off a model that is merely
    /// thinking, and short enough that a dead connection is noticed without
    /// the user having to give up on it first.
    pub const DEFAULT_IDLE: Duration = Duration::from_secs(300);

    /// An HTTP client builder with these timeouts and nothing else set.
    pub(crate) fn client_builder(self) -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .connect_timeout(self.connect)
            // Applies to every read and restarts after each one, so it limits
            // silence, not the length of the response.
            .read_timeout(self.idle)
    }

    /// Describes a timeout in words the user can act on, or returns `None`
    /// if `error` is not a timeout.
    ///
    /// reqwest's own message for a timeout is only "operation timed out",
    /// which says neither which limit was hit nor how long it was.
    pub(crate) fn describe(self, error: &reqwest::Error) -> Option<String> {
        if !error.is_timeout() {
            return None;
        }
        Some(if error.is_connect() {
            format!(
                "could not connect to the provider within {} seconds",
                self.connect.as_secs_f64()
            )
        } else {
            format!(
                "no data from the provider for {} seconds; the connection was given up",
                self.idle.as_secs_f64()
            )
        })
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Self::DEFAULT_CONNECT,
            idle: Self::DEFAULT_IDLE,
        }
    }
}

/// Finishes building a model client.
///
/// Building fails only in rare environments (no TLS backend could be set
/// up). The failure is kept and reported by the first model call, as a
/// normal error, instead of panicking while a provider is being created.
pub(crate) fn build_client(
    builder: reqwest::ClientBuilder,
) -> Result<reqwest::Client, ProviderError> {
    builder.build().map_err(|error| {
        ProviderError::Network(format!("could not set up the HTTP client: {error}"))
    })
}

mod sign_in;

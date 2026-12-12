//! The Anthropic Messages API.
//!
//! A model call is one `POST /v1/messages` request with `"stream": true`. The
//! work is split across three files so each can be read on its own:
//!
//! - `request.rs` turns yular's [`Request`] into the JSON body Anthropic expects.
//! - `response.rs` reads the server-sent events of a successful response and
//!   assembles them into [`StreamEvent`](crate::StreamEvent)s.
//! - `errors.rs` turns failed responses into [`ProviderError`]s.

mod errors;
mod request;
mod response;
pub mod subscription;

use std::fmt;

use async_trait::async_trait;
use reqwest::header::HeaderValue;

use crate::{EventStream, Provider, ProviderError, Request, Timeouts};

/// The public Anthropic API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// The API version sent in the `anthropic-version` header.
///
/// Anthropic ships breaking changes only behind a new version date, so pinning
/// it keeps the wire format this module was written against.
const API_VERSION: &str = "2026-10-21";

/// This provider's id, as returned by [`Provider::id`]. It also tags the
/// reasoning blocks this provider produces, so it must never change.
const PROVIDER_ID: &str = "anthropic";

/// A client for the Anthropic Messages API, authenticated with an API key.
#[derive(Clone)]
pub struct AnthropicProvider {
    api_key: String,
    subscription: Option<subscription::SubscriptionSession>,
    base_url: String,
    timeouts: Timeouts,
    /// Built once and shared by every call (and every clone), so that calls
    /// reuse open connections. A failure to build it is reported by the
    /// first call instead of panicking here.
    client: Result<reqwest::Client, ProviderError>,
}

impl AnthropicProvider {
    /// Creates a client that talks to the public Anthropic API.
    pub fn new(api_key: impl Into<String>) -> Self {
        let timeouts = Timeouts::default();
        Self {
            api_key: api_key.into(),
            subscription: None,
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeouts,
            client: http_client(false, timeouts),
        }
    }

    /// Creates a client using yular's own Claude subscription sign-in.
    /// This unsanctioned route always uses the session's pinned endpoints.
    pub fn with_subscription(session: subscription::SubscriptionSession) -> Self {
        let timeouts = Timeouts::default();
        Self {
            api_key: String::new(),
            subscription: Some(session),
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeouts,
            client: http_client(true, timeouts),
        }
    }

    /// Replaces the default network [`Timeouts`] of model calls.
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self.client = http_client(self.subscription.is_some(), timeouts);
        self
    }

    /// Points the client at another server, such as a proxy or a test double.
    /// `base_url` has no trailing slash and no `/v1` suffix.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// The API key as an HTTP header value.
    ///
    /// The value is marked sensitive so that reqwest never prints it, for
    /// example when a request is logged with `{:?}`.
    fn api_key_header(&self) -> Result<HeaderValue, ProviderError> {
        let mut value = HeaderValue::from_str(&self.api_key).map_err(|_| {
            // Deliberately does not echo the key back.
            ProviderError::Auth(
                "the API key contains characters that are not allowed in an HTTP header".to_owned(),
            )
        })?;
        value.set_sensitive(true);
        Ok(value)
    }
}

// Written by hand instead of derived so that the API key never ends up in a
// log line or panic message through `{:?}`.
impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

/// Builds the HTTP client for model calls.
///
/// The subscription route refuses redirects so that its bearer token never
/// follows the request to an unexpected host. The API-key route keeps
/// reqwest's default policy.
fn http_client(subscription: bool, timeouts: Timeouts) -> Result<reqwest::Client, ProviderError> {
    let mut builder = timeouts.client_builder();
    if subscription {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    crate::build_client(builder)
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn default_model(&self) -> &'static str {
        if self.subscription.is_some() {
            subscription::DEFAULT_MODEL
        } else {
            "claude-opus-5-5"
        }
    }

    async fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        let client = self.client.as_ref().map_err(Clone::clone)?;
        if let Some(session) = &self.subscription {
            return subscription::request::stream(session, client, self.timeouts, request).await;
        }
        let body = request::build_body(&request);
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));

        let response = client
            .post(url)
            .header("x-api-key", self.api_key_header()?)
            .header("anthropic-version", API_VERSION)
            .header("accept", "text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                errors::redact(
                    errors::from_transport_error(error, self.timeouts),
                    &self.api_key,
                )
            })?;

        if !response.status().is_success() {
            let error = errors::from_error_response(response).await;
            return Err(errors::redact(error, &self.api_key));
        }

        Ok(response::into_event_stream(response, self.timeouts))
    }
}

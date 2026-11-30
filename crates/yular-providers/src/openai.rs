//! The OpenAI Responses API.
//!
//! Each call is stateless: yular sends the whole conversation every time and
//! asks the API not to store the response. The request is built in the
//! `request` submodule, and the streamed reply is read in `stream`.

mod request;
mod stream;

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderMap, RETRY_AFTER};

use crate::{EventStream, Provider, ProviderError, Request};

/// The public OpenAI API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";

/// The model OpenAI's code generation guide recommends starting with for
/// API-based coding work.
const DEFAULT_MODEL: &str = "gpt-6.2-astra";

/// Error bodies longer than this are cut short in error messages, so that an
/// unexpected HTML error page does not flood the user's screen.
const MAX_ERROR_BODY_CHARS: usize = 500;

/// A client for the OpenAI Responses API, authenticated with an API key.
#[derive(Clone)]
pub struct OpenAiProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
}

// Written by hand instead of derived so that the API key can never end up in
// a log line or panic message through `{:?}`.
impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("api_key", &"[redacted]")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl OpenAiProvider {
    /// Creates a client that talks to the public OpenAI API.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            client: reqwest::Client::new(),
        }
    }

    /// Points the client at another server, such as a proxy or a test double.
    /// `base_url` has no trailing slash and no `/v1` suffix.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Removes the API key from a message before it is shown anywhere. The
    /// key is never put into messages on purpose, but a server or proxy may
    /// echo it back in an error.
    fn redact(&self, message: String) -> String {
        if self.api_key.is_empty() {
            message
        } else {
            message.replace(&self.api_key, "[redacted]")
        }
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn id(&self) -> &'static str {
        "openai"
    }

    fn default_model(&self) -> &'static str {
        DEFAULT_MODEL
    }

    async fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        let body = request::build_body(&request);
        let url = format!("{}/v1/responses", self.base_url);
        let response = self
            .client
            .post(url)
            .bearer_auth(&self.api_key)
            .header(ACCEPT, "text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(|err| ProviderError::Network(self.redact(err.to_string())))?;

        let status = response.status();
        if !status.is_success() {
            let retry_after = retry_after(response.headers());
            // If the body cannot be read, the status alone still says enough.
            let body = response.text().await.unwrap_or_default();
            let message = self.redact(error_message(status, &body));
            return Err(http_error(status, retry_after, message));
        }
        Ok(stream::event_stream(response))
    }
}

/// Chooses the error variant for a failed HTTP response.
fn http_error(status: StatusCode, retry_after: Option<Duration>, message: String) -> ProviderError {
    match status.as_u16() {
        401 | 403 => ProviderError::Auth(message),
        429 => ProviderError::RateLimited {
            retry_after,
            message,
        },
        // 503 is what the API returns when a model is overloaded; 502 and 504
        // come from the gateways in front of it and are just as temporary.
        502..=504 => ProviderError::Overloaded(message),
        // A malformed request, an unknown model, a body that is too large or
        // semantically wrong: retrying the same request cannot help.
        400 | 404 | 413 | 422 => ProviderError::InvalidRequest(message),
        code => ProviderError::Api {
            status: code,
            message,
        },
    }
}

/// Reads the `retry-after` header, which the API sends as a number of
/// seconds.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let seconds: f64 = value.parse().ok()?;
    // `try_from_secs_f64` rejects negative, infinite and NaN values instead
    // of panicking like `from_secs_f64` would.
    Duration::try_from_secs_f64(seconds).ok()
}

/// Finds a human-readable message in an error response body.
///
/// The API's errors look like `{"error": {"message": "...", "type": "...",
/// "code": "..."}}`. Bodies from proxies or gateways may be anything, so the
/// raw body (shortened) or the status text is used instead.
fn error_message(status: StatusCode, body: &str) -> String {
    let from_json = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|json| json["error"]["message"].as_str().map(str::to_owned))
        .filter(|message| !message.is_empty());
    if let Some(message) = from_json {
        return message;
    }
    let body = body.trim();
    if body.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("no error message")
            .to_owned()
    } else {
        body.chars().take(MAX_ERROR_BODY_CHARS).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn debug_output_hides_the_api_key() {
        let provider = OpenAiProvider::new("sk-secret");
        assert!(!format!("{provider:?}").contains("sk-secret"));
    }

    #[test]
    fn retry_after_accepts_seconds_and_ignores_garbage() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("2.5"));
        assert_eq!(retry_after(&headers), Some(Duration::from_millis(2500)));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("-1"));
        assert_eq!(retry_after(&headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn error_message_prefers_the_json_message() {
        let body = r#"{"error":{"message":"Model not found","type":"invalid_request_error"}}"#;
        assert_eq!(
            error_message(StatusCode::NOT_FOUND, body),
            "Model not found"
        );
        assert_eq!(error_message(StatusCode::BAD_GATEWAY, "  "), "Bad Gateway");
        assert_eq!(
            error_message(StatusCode::BAD_GATEWAY, "<html>oops</html>"),
            "<html>oops</html>"
        );
    }
}

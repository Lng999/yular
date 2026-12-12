//! Mapping of Anthropic failures onto [`ProviderError`].
//!
//! Anthropic reports errors in two places: as an HTTP error response before
//! the stream starts, and as an `error` event inside a stream that already
//! started with HTTP 200. Both carry the same JSON shape:
//!
//! ```json
//! { "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }
//! ```
//!
//! Neither the API key nor any request header is ever copied into an error.

use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;

use crate::{ProviderError, Timeouts};

/// The longest piece of a non-JSON error body copied into an error message.
/// Proxies sometimes answer with whole HTML pages, which are useless to show.
const MAX_RAW_BODY_CHARS: usize = 300;

/// The `error` object of an Anthropic error body or `error` stream event.
#[derive(Debug, Deserialize)]
pub(super) struct ApiErrorDetail {
    /// A machine-readable kind, such as `"rate_limit_error"`.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// A human-readable explanation.
    #[serde(default)]
    pub message: String,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    error: ApiErrorDetail,
}

/// Maps a failure to send the request or to read the response.
///
/// `timeouts` are those of the client that failed, so that a timeout can say
/// which limit was hit.
pub(super) fn from_transport_error(error: reqwest::Error, timeouts: Timeouts) -> ProviderError {
    ProviderError::Network(
        timeouts
            .describe(&error)
            .unwrap_or_else(|| describe_with_causes(&error)),
    )
}

/// Maps an HTTP response with a non-success status.
pub(super) async fn from_error_response(response: reqwest::Response) -> ProviderError {
    let status = response.status();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after);
    // If even the body cannot be read, the status alone still says enough.
    let body = response.text().await.unwrap_or_default();
    let message = error_message_from_body(&body, status);
    classify(status.as_u16(), message, retry_after)
}

/// Maps an `error` event received in the middle of a stream.
pub(super) fn from_stream_error(error: ApiErrorDetail) -> ProviderError {
    // A stream error is the same failure the API would have reported as an
    // HTTP status had it happened earlier, so it is mapped through the status
    // the API documents for each error type.
    match status_for_error_type(&error.kind) {
        Some(status) => classify(status, error.message, None),
        // An error type this code does not know yet. The HTTP status of the
        // response really was 200, so that is what gets reported.
        None => ProviderError::Api {
            status: 200,
            message: format!("{}: {}", error.kind, error.message),
        },
    }
}

/// Removes the API key from an error's message.
///
/// The key is never copied into an error on purpose, but a proxy or a
/// misconfigured server may echo it back in its error body, and that body
/// ends up on the user's screen.
pub(super) fn redact(error: ProviderError, api_key: &str) -> ProviderError {
    if api_key.is_empty() {
        return error;
    }
    let clean = |message: String| message.replace(api_key, "<redacted>");
    match error {
        ProviderError::Auth(message) => ProviderError::Auth(clean(message)),
        ProviderError::RateLimited {
            retry_after,
            message,
        } => ProviderError::RateLimited {
            retry_after,
            message: clean(message),
        },
        ProviderError::Overloaded(message) => ProviderError::Overloaded(clean(message)),
        ProviderError::InvalidRequest(message) => ProviderError::InvalidRequest(clean(message)),
        ProviderError::ContextOverflow(message) => ProviderError::ContextOverflow(clean(message)),
        ProviderError::Api { status, message } => ProviderError::Api {
            status,
            message: clean(message),
        },
        ProviderError::Network(message) => ProviderError::Network(clean(message)),
        ProviderError::Protocol(message) => ProviderError::Protocol(clean(message)),
    }
}

/// Picks the [`ProviderError`] variant for an HTTP status.
fn classify(status: u16, message: String, retry_after: Option<Duration>) -> ProviderError {
    match status {
        401 | 403 => ProviderError::Auth(message),
        429 => ProviderError::RateLimited {
            retry_after,
            message,
        },
        // 529 is Anthropic's own "overloaded" status; 503 is the standard
        // "temporarily unavailable" one that proxies in front of it use.
        503 | 529 => ProviderError::Overloaded(message),
        400 | 413 if is_context_overflow(&message) => ProviderError::ContextOverflow(message),
        // Bad request, unknown model, request too large.
        400 | 404 | 413 => ProviderError::InvalidRequest(message),
        _ => ProviderError::Api { status, message },
    }
}

/// Whether a rejected request's message says the conversation does not fit
/// in the model's context window.
///
/// Anthropic has no error type of its own for this: it is an
/// `invalid_request_error` (HTTP 400) like any malformed request, told apart
/// only by its message. Two wordings are known: current models say "prompt
/// is too long: 215000 tokens > 200000 maximum", older ones "input length
/// and `max_tokens` exceed context limit: 188240 + 21333 > 200000, decrease
/// input length or `max_tokens` and try again". This is the only place the
/// text is looked at; both HTTP responses and stream `error` events pass
/// through [`classify`].
fn is_context_overflow(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("prompt is too long") || message.contains("exceed context limit")
}

/// The HTTP status the API documents for each error type.
fn status_for_error_type(kind: &str) -> Option<u16> {
    let status = match kind {
        "invalid_request_error" => 400,
        "authentication_error" => 401,
        "billing_error" => 402,
        "permission_error" => 403,
        "not_found_error" => 404,
        "request_too_large" => 413,
        "rate_limit_error" => 429,
        "api_error" => 500,
        "overloaded_error" => 529,
        _ => return None,
    };
    Some(status)
}

/// Extracts the most useful message from an error response body.
fn error_message_from_body(body: &str, status: StatusCode) -> String {
    if let Ok(parsed) = serde_json::from_str::<ApiErrorBody>(body) {
        if !parsed.error.message.is_empty() {
            return parsed.error.message;
        }
    }

    let trimmed = body.trim();
    if trimmed.is_empty() {
        return status
            .canonical_reason()
            .unwrap_or("no error message")
            .to_owned();
    }
    if trimmed.chars().count() > MAX_RAW_BODY_CHARS {
        let shortened: String = trimmed.chars().take(MAX_RAW_BODY_CHARS).collect();
        return format!("{shortened}...");
    }
    trimmed.to_owned()
}

/// Parses a `retry-after` header given in seconds, such as `"30"` or `"1.5"`.
///
/// The header may also hold an HTTP date, which Anthropic does not send; such
/// a value is treated as absent rather than guessed at.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds: f64 = value.trim().parse().ok()?;
    // `try_from_secs_f64` rejects negative, infinite, NaN and absurdly large
    // values instead of panicking like `from_secs_f64` would.
    Duration::try_from_secs_f64(seconds).ok()
}

/// Formats an error together with its chain of causes.
///
/// reqwest's own message is often just "error sending request"; the reason
/// (connection refused, DNS failure, ...) is in the causes.
fn describe_with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        cause = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_whole_and_fractional_seconds() {
        assert_eq!(parse_retry_after("30"), Some(Duration::from_secs(30)));
        assert_eq!(
            parse_retry_after(" 1.5 "),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-1"), None);
        // Too large for a `Duration`: ignored, not a panic.
        assert_eq!(parse_retry_after("1e300"), None);
        assert_eq!(parse_retry_after("inf"), None);
    }

    #[test]
    fn body_message_prefers_json_then_raw_text_then_status() {
        let json = r#"{"type":"error","error":{"type":"not_found_error","message":"model: nope"}}"#;
        assert_eq!(
            error_message_from_body(json, StatusCode::NOT_FOUND),
            "model: nope"
        );
        assert_eq!(
            error_message_from_body("  bad gateway  ", StatusCode::BAD_GATEWAY),
            "bad gateway"
        );
        assert_eq!(
            error_message_from_body("", StatusCode::BAD_GATEWAY),
            "Bad Gateway"
        );
        let long = "x".repeat(1000);
        assert_eq!(
            error_message_from_body(&long, StatusCode::BAD_GATEWAY).len(),
            MAX_RAW_BODY_CHARS + 3
        );
    }

    #[test]
    fn redact_removes_every_copy_of_the_key() {
        let error = ProviderError::Auth("invalid key sk-ant-123, really sk-ant-123".into());
        assert_eq!(
            redact(error, "sk-ant-123"),
            ProviderError::Auth("invalid key <redacted>, really <redacted>".into())
        );
    }

    #[test]
    fn unknown_stream_error_type_keeps_its_name() {
        let error = from_stream_error(ApiErrorDetail {
            kind: "brand_new_error".into(),
            message: "something".into(),
        });
        assert_eq!(
            error,
            ProviderError::Api {
                status: 200,
                message: "brand_new_error: something".into()
            }
        );
    }
}

//! The subscription wire contract, kept separate from the API-key route.
//!
//! Hermes' native OAuth adapter supplies the smaller, newer request variant.
//! These are observed compatibility values, not an Anthropic contract. Do not
//! rewrite the user's instructions or borrow another application's credentials.

use futures::StreamExt;
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use yular_protocol::ContentBlock;

use super::SubscriptionSession;
use crate::{EventStream, ProviderError, Request, StreamEvent, Timeouts};

/// Both references: Hermes agent/anthropic_adapter.py:356,705-733;
/// omp providers/claude-code-fingerprint.ts:76-77.
const SYSTEM_PREFIX: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
/// Hermes agent/anthropic_adapter.py:230-241,596-606: the two common betas
/// followed by the two OAuth-only betas. No long-context beta is advertised.
const BETAS: &str = "interleaved-thinking-2025-05-14,fine-grained-tool-streaming-2025-05-14,claude-code-20250219,oauth-2025-04-20";
/// Hermes agent/anthropic_adapter.py:243-253,604-606 pins this fallback and
/// explains that stale versions are rejected. Never runs an installed CLI.
const USER_AGENT: &str = "claude-code/2.1.332 (external, cli)";
/// Hermes agent/anthropic_adapter.py:606 and omp anthropic-headers.ts:266.
const APP: &str = "cli";
/// Hermes agent/anthropic_adapter.py:663-671 explains the double underscore.
/// Prefix every original name to make the mapping injective, even if a tool
/// is already named mcp__something. Replies remove exactly our added prefix.
const TOOL_PREFIX: &str = "mcp__";
/// omp catalog/src/compat/anthropic.ts:30-50 and the Hermes SDK default use
/// this version. Keep the API-key route's version independent.
const API_VERSION: &str = "2023-06-01";
/// Streaming response and JSON body, as in yular's existing Messages transport.
const ACCEPT: &str = "text/event-stream";

fn build_body(request: &Request) -> Value {
    let mut system = vec![json!({"type":"text", "text":SYSTEM_PREFIX})];
    // Preserve the complete original string, including whitespace and all
    // instruction-file content. The route prefix is its own leading block.
    if let Some(text) = request.system.as_deref().filter(|text| !text.is_empty()) {
        system.push(json!({"type":"text", "text":text}));
    }
    // The shared builder places the prompt cache breakpoints, on the last
    // system block and on the last conversation block, exactly as for the
    // API-key route. Renaming tools below leaves them where they are.
    let mut body = super::super::request::build_body_with_system(request, system);
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            rename_tool(tool);
        }
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) {
                for block in content {
                    if block["type"] == "tool_use" {
                        rename_tool(block);
                    }
                }
            }
        }
    }
    body
}

fn rename_tool(tool: &mut Value) {
    if let Some(name) = tool["name"].as_str() {
        tool["name"] = json!(format!("{TOOL_PREFIX}{name}"));
    }
}

/// Sends one model call through the subscription route.
///
/// `client` is the provider's shared client, built once with redirects
/// refused (so this bearer never follows an unexpected host) and with
/// `timeouts`. Reusing it keeps connections open between the calls of a
/// turn instead of opening a new one, with a new TLS handshake, every time.
pub(crate) async fn stream(
    session: &SubscriptionSession,
    client: &reqwest::Client,
    timeouts: Timeouts,
    request: Request,
) -> Result<EventStream, ProviderError> {
    let token = session.access_token().await?;
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| ProviderError::Auth("the Claude subscription token is not valid in an HTTP header; run `yular login anthropic` again".into()))?;
    authorization.set_sensitive(true);
    let response = client
        .post(session.endpoints().messages_url())
        .header("authorization", authorization)
        .header("anthropic-beta", BETAS)
        .header("user-agent", USER_AGENT)
        .header("x-app", APP)
        .header("anthropic-version", API_VERSION)
        .header("accept", ACCEPT)
        .json(&build_body(&request))
        .send()
        .await
        .map_err(|e| {
            super::super::errors::redact(
                super::super::errors::from_transport_error(e, timeouts),
                token.expose(),
            )
        })?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let mut error = super::super::errors::from_error_response(response).await;
        if status == 403 {
            // Preserve the distinction from a rejected/expired bearer for
            // CLI guidance; the generic API-key mapping merges both as Auth.
            error = ProviderError::Auth(format!("subscription_access_denied: {error}"));
        }
        return Err(super::super::errors::redact(error, token.expose()));
    }
    let stream = super::super::response::into_event_stream(response, timeouts).map(move |event| {
        let mut event =
            event.map_err(|error| super::super::errors::redact(error, token.expose()))?;
        if let StreamEvent::Completed(completion) = &mut event {
            for block in &mut completion.message.content {
                if let ContentBlock::ToolUse(tool) = block {
                    if let Some(name) = tool.name.strip_prefix(TOOL_PREFIX) {
                        // Only names offered in this call can dispatch.
                        if request.tools.iter().any(|tool| tool.name == name) {
                            tool.name = name.to_owned();
                        }
                    }
                }
            }
        }
        Ok(event)
    });
    Ok(Box::pin(stream))
}

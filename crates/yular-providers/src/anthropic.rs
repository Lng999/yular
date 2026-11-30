//! The Anthropic Messages API.

// Placeholder until the client is implemented; remove this attribute then.
#![allow(dead_code)]

use async_trait::async_trait;

use crate::{EventStream, Provider, ProviderError, Request};

/// The public Anthropic API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// A client for the Anthropic Messages API, authenticated with an API key.
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
}

impl AnthropicProvider {
    /// Creates a client that talks to the public Anthropic API.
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
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> &'static str {
        "anthropic"
    }

    fn default_model(&self) -> &'static str {
        "claude-opus-5-5"
    }

    async fn stream(&self, _request: Request) -> Result<EventStream, ProviderError> {
        Err(ProviderError::Protocol("not implemented yet".to_owned()))
    }
}

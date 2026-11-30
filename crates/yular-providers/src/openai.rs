//! The OpenAI Responses API.

// Placeholder until the client is implemented; remove this attribute then.
#![allow(dead_code)]

use async_trait::async_trait;

use crate::{EventStream, Provider, ProviderError, Request};

/// The public OpenAI API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";

/// A client for the OpenAI Responses API, authenticated with an API key.
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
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
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn id(&self) -> &'static str {
        "openai"
    }

    fn default_model(&self) -> &'static str {
        "gpt-5"
    }

    async fn stream(&self, _request: Request) -> Result<EventStream, ProviderError> {
        Err(ProviderError::Protocol("not implemented yet".to_owned()))
    }
}

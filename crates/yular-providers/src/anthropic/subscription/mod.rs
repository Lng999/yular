//! Unsanctioned Claude subscription OAuth, isolated from API-key requests.
//!
//! The protocol is inferred from Hermes Agent and omp, not an Anthropic
//! compatibility contract. Only yular's own sign-in files are ever used.

mod login;
mod oauth;
pub(crate) mod request;
mod session;
mod store;

pub use crate::sign_in::files::StoreError;
pub use login::{BrowserPages, SignInAttempt, SignInError, SignInOutcome, sign_out};
pub use session::SubscriptionSession;
pub use store::{CredentialStore, SignInSummary};

/// omp's provider default (catalog compat/rules/providers/anthropic.kdl:4).
/// A particular subscription may not have access to this model.
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// Public client used by both references (Hermes anthropic_credentials.py:36).
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// The scopes shared by both references; no file, MCP or session management.
const SCOPES: &str = "org:create_api_key user:profile user:inference";

/// Explicit endpoint injection keeps all tests off the real service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    authorize: String,
    token: String,
    api_base: String,
}
impl Endpoints {
    /// Hermes anthropic_credentials.py:37-45,958-961 identifies these hosts.
    pub fn production() -> Self {
        Self::custom(
            "https://claude.ai/oauth/authorize",
            "https://platform.claude.com/v1/oauth/token",
            "https://api.anthropic.com",
        )
    }
    /// Fully specified endpoints for local mock servers.
    pub fn custom(
        authorize: impl Into<String>,
        token: impl Into<String>,
        api_base: impl Into<String>,
    ) -> Self {
        Self {
            authorize: authorize.into(),
            token: token.into(),
            api_base: api_base.into(),
        }
    }
    pub(crate) fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.api_base.trim_end_matches('/'))
    }
}

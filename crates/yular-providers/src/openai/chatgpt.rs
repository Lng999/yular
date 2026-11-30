//! Using a ChatGPT plan instead of an API key ("Sign in with ChatGPT").
//!
//! This follows OpenAI's documented flow for open-source and locally hosted
//! apps: <https://developers.openai.com/siwc/token-sharing-open-source>.
//! yular registers itself, under its own name, as a "user-defined agent"
//! the first time a user signs in. The user approves that in their browser,
//! and yular receives OAuth tokens that let it send Responses API requests
//! billed to the user's ChatGPT plan. No client secret or partner key is
//! involved.
//!
//! The parts:
//! - `login`: signing in and out (the browser round trip and the token
//!   exchange).
//! - `oauth`: the individual OAuth requests.
//! - `id_token`: checking the ID token's signature and claims.
//! - `store`: the files the sign-in is kept in.
//! - `session`: a stored sign-in in use, refreshed when it expires.
//! - `request`: how model requests differ on this route.
//! - `random`: random values for the OAuth exchange and the host ID.

mod id_token;
mod login;
mod oauth;
mod random;
pub(crate) mod request;
mod session;
mod store;

pub use login::{
    BrowserPages, SignInAttempt, SignInError, SignInOutcome, SignOutOutcome, sign_out,
};
pub use session::ChatGptSession;
pub use store::{CredentialStore, SignInState, SignInSummary, StoreError};

/// The name yular registers under, sent as `agent_name_hint`. The docs ask
/// for the app's actual name, the same on every installation.
pub const AGENT_NAME: &str = "yular";

/// The model used with a ChatGPT sign-in when the user does not choose one.
///
/// It differs from the API-key default: the models available through a
/// ChatGPT plan are those of the user's account, and this is the model the
/// docs' SDK examples for this route use
/// (<https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference>).
pub const DEFAULT_MODEL: &str = "gpt-6.2-sol";

/// Where users review their ChatGPT plan usage and manage each app's
/// access to it. The docs' UI guidelines ask apps to link here.
pub const USAGE_SETTINGS_URL: &str = "https://chatgpt.com/settings/usage";

/// The scope that allows using the ChatGPT plan. A sign-in without it must
/// not be used for model requests.
pub(crate) const PLAN_USAGE_SCOPE: &str = "chatgpt.tokens.use.direct";

/// Every scope yular asks for: the identity scopes and the ChatGPT plan
/// usage scopes, exactly as the sign-in docs list them.
pub(crate) const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

/// The `resource` sent when signing in and refreshing. It identifies the
/// API the tokens are for, so it stays the same even when tests point the
/// requests at a local server.
pub(crate) const RESOURCE: &str = "https://api.openai.com/v1";

/// The client ID for a first registration. The docs call it "the
/// first-time registration entrypoint, not the client ID to save".
pub(crate) const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";

/// The access token lifetime the docs give (one hour), used if a token
/// response ever leaves out `expires_in`.
pub(crate) const DEFAULT_ACCESS_TOKEN_LIFETIME: u64 = 3600;

/// The production issuer, which hosts the sign-in endpoints.
const PRODUCTION_ISSUER: &str = "https://auth.openai.com";

/// The production API base, which serves model requests on this route.
const PRODUCTION_API_BASE: &str = "https://api.openai.com/v1";

/// Where the sign-in and the model requests go.
///
/// Always [`Endpoints::production`] for real use. [`Endpoints::custom`]
/// exists so tests can point everything at a local mock server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    issuer: String,
    api_base: String,
}

impl Endpoints {
    /// OpenAI's real endpoints.
    pub fn production() -> Self {
        Self::custom(PRODUCTION_ISSUER, PRODUCTION_API_BASE)
    }

    /// Other endpoints, for tests. `issuer` replaces `https://auth.openai.com`
    /// and `api_base` replaces `https://api.openai.com/v1`; neither has a
    /// trailing slash.
    pub fn custom(issuer: impl Into<String>, api_base: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            api_base: api_base.into(),
        }
    }

    /// The issuer every ID token must name.
    pub(crate) fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The authorization endpoint, from the sign-in docs.
    pub(crate) fn authorize_url(&self) -> String {
        format!("{}/api/accounts/authorize", self.issuer)
    }

    /// The token endpoint, from the sign-in docs.
    pub(crate) fn token_url(&self) -> String {
        format!("{}/api/accounts/oauth/token", self.issuer)
    }

    /// The OpenID Connect discovery document.
    pub(crate) fn discovery_url(&self) -> String {
        format!("{}/.well-known/openid-configuration", self.issuer)
    }

    /// The Responses API endpoint.
    pub(crate) fn responses_url(&self) -> String {
        format!("{}/responses", self.api_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_endpoints_are_the_documented_ones() {
        let endpoints = Endpoints::production();
        assert_eq!(
            endpoints.authorize_url(),
            "https://auth.openai.com/api/accounts/authorize"
        );
        assert_eq!(
            endpoints.token_url(),
            "https://auth.openai.com/api/accounts/oauth/token"
        );
        assert_eq!(
            endpoints.discovery_url(),
            "https://auth.openai.com/.well-known/openid-configuration"
        );
        assert_eq!(
            endpoints.responses_url(),
            "https://api.openai.com/v1/responses"
        );
    }
}

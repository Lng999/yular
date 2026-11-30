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

use reqwest::Url;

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

/// Describes why a JSON document could not be decoded, without quoting any
/// of it.
///
/// serde_json's own messages quote the values they reject (`invalid type:
/// string "...", expected u64`), so a token in a field of the wrong type
/// would end up in the error message. This keeps only the kind of problem
/// and its position. `what` names the document, such as "the token
/// response".
pub(crate) fn json_error(what: &str, err: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let problem = match err.classify() {
        Category::Io => "could not be read",
        Category::Syntax => "is not valid JSON",
        Category::Data => "has a field that is missing or has the wrong type",
        Category::Eof => "ends too early",
    };
    format!(
        "{what} {problem} (line {}, column {})",
        err.line(),
        err.column()
    )
}

/// The production issuer, which hosts the sign-in endpoints.
const PRODUCTION_ISSUER: &str = "https://auth.openai.com";

/// The production API base, which serves model requests on this route.
const PRODUCTION_API_BASE: &str = "https://api.openai.com/v1";

/// The domain every URL in OpenAI's discovery document must be on.
const PRODUCTION_DOMAIN: &str = "openai.com";

/// Where the sign-in and the model requests go.
///
/// Always [`Endpoints::production`] for real use. [`Endpoints::custom`]
/// exists so tests can point everything at a local mock server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    issuer: String,
    api_base: String,
    /// The domain that URLs from the discovery document must be on, or
    /// `None` to require the issuer's own scheme, host and port.
    trusted_domain: Option<&'static str>,
}

impl Endpoints {
    /// OpenAI's real endpoints.
    pub fn production() -> Self {
        Self {
            trusted_domain: Some(PRODUCTION_DOMAIN),
            ..Self::custom(PRODUCTION_ISSUER, PRODUCTION_API_BASE)
        }
    }

    /// Other endpoints, for tests. `issuer` replaces `https://auth.openai.com`
    /// and `api_base` replaces `https://api.openai.com/v1`; neither has a
    /// trailing slash. URLs from the discovery document must then be on the
    /// issuer's own scheme, host and port.
    pub fn custom(issuer: impl Into<String>, api_base: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            api_base: api_base.into(),
            trusted_domain: None,
        }
    }

    /// Checks a URL taken from the discovery document (the key set or the
    /// revocation endpoint) before anything is sent to it.
    ///
    /// The discovery document is fetched over the network, and the ID
    /// token's check is only as good as the keys it points to; the
    /// revocation request carries the refresh token. So these URLs must be
    /// `https` and on OpenAI's own domain (`openai.com` or a subdomain).
    /// With [`Endpoints::custom`], they must instead share the issuer's
    /// scheme, host and port, which keeps tests against a local mock
    /// working without allowing any other server.
    pub(crate) fn check_discovered_url(&self, url: &str) -> Result<Url, String> {
        let parsed = Url::parse(url).map_err(|_| "is not a valid URL".to_owned())?;
        let trusted = match self.trusted_domain {
            Some(domain) => {
                parsed.scheme() == "https"
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
                    && parsed.domain().is_some_and(|host| {
                        host == domain
                            || host
                                .strip_suffix(domain)
                                .is_some_and(|prefix| prefix.ends_with('.'))
                    })
            }
            None => Url::parse(&self.issuer).is_ok_and(|issuer| issuer.origin() == parsed.origin()),
        };
        if trusted {
            Ok(parsed)
        } else {
            Err(match self.trusted_domain {
                Some(domain) => format!("is not an https address on {domain}"),
                None => "is not on the issuer's server".to_owned(),
            })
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

    #[test]
    fn json_errors_never_quote_the_document() {
        let wrong_type: Result<u64, _> = serde_json::from_str(r#""tok-secret""#);
        let err = wrong_type.unwrap_err();
        // serde_json itself would quote the value.
        assert!(err.to_string().contains("tok-secret"));
        let message = json_error("the token response", &err);
        assert!(!message.contains("tok-secret"), "{message}");
        assert!(
            message.starts_with("the token response has a field"),
            "{message}"
        );
        let syntax = serde_json::from_str::<u64>("{tok-secret").unwrap_err();
        assert!(!json_error("x", &syntax).contains("tok-secret"));
    }

    #[test]
    fn discovered_urls_must_be_https_on_openai_com() {
        let endpoints = Endpoints::production();
        for url in [
            "https://auth.openai.com/.well-known/jwks.json",
            "https://auth.openai.com/api/accounts/oauth/revoke",
            "https://openai.com/keys",
            "https://a.b.openai.com:8443/keys",
        ] {
            assert!(endpoints.check_discovered_url(url).is_ok(), "{url}");
        }
        for url in [
            "http://auth.openai.com/.well-known/jwks.json",
            "https://evil.example/jwks.json",
            "https://evilopenai.com/jwks.json",
            "https://openai.com.evil.example/jwks.json",
            "https://auth.openai.com@evil.example/jwks.json",
            "https://user@auth.openai.com/jwks.json",
            "https://127.0.0.2/jwks.json",
            "ftp://auth.openai.com/jwks.json",
            "/.well-known/jwks.json",
            "not a url",
        ] {
            assert!(endpoints.check_discovered_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn with_custom_endpoints_discovered_urls_stay_on_the_issuer() {
        let endpoints = Endpoints::custom("http://127.0.0.1:4000", "http://127.0.0.1:4000/v1");
        assert!(
            endpoints
                .check_discovered_url("http://127.0.0.1:4000/jwks.json")
                .is_ok()
        );
        for url in [
            "http://127.0.0.1:4001/jwks.json",
            "https://127.0.0.1:4000/jwks.json",
            "http://localhost:4000/jwks.json",
            "https://auth.openai.com/.well-known/jwks.json",
        ] {
            assert!(endpoints.check_discovered_url(url).is_err(), "{url}");
        }
    }
}

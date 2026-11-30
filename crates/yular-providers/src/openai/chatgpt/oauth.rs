//! The OAuth requests of the sign-in: the authorization URL, the code
//! exchange, the refresh, the discovery document and the revocation.
//!
//! Each function follows one step of OpenAI's docs; the step is linked in
//! its doc comment.

use std::fmt;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

use super::store::Secret;
use super::{Endpoints, RESOURCE};

/// The OAuth error codes that mean a refresh token can never be used again,
/// as listed under "Refresh errors" in
/// <https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery#refresh-errors>.
/// The docs' answer to all of them is: clear the tokens and sign in again.
const UNUSABLE_REFRESH_TOKEN_CODES: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

/// The longest one request to OpenAI's sign-in server may take. A refresh
/// and a sign-out hold the credentials lock while they wait for an answer,
/// and other processes treat a lock as abandoned after a while (see
/// `store::STALE_LOCK_AGE`); without a limit, a connection that hangs would
/// keep the lock until it is taken over, and two processes would refresh at
/// once.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The HTTP client for the sign-in's OAuth requests, with
/// [`REQUEST_TIMEOUT`] on each request.
pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        // `Client::new` fails in the same rare case (no TLS backend could
        // be set up), and panics there too.
        .expect("the HTTP client can be built")
}

/// The query parameters of one authorization request.
///
/// See the parameter table in
/// <https://developers.openai.com/siwc/token-sharing-open-source/sign-in#2-start-authorization>.
pub(crate) struct AuthorizationRequest<'a> {
    /// `dynamic_agent_client` for a first registration, else the issued ID.
    pub(crate) client_id: &'a str,
    /// The loopback address the browser returns to.
    pub(crate) redirect_uri: &'a str,
    /// The fresh random `state`.
    pub(crate) state: &'a str,
    /// The fresh random OIDC `nonce`.
    pub(crate) nonce: &'a str,
    /// The PKCE challenge derived from the verifier.
    pub(crate) code_challenge: &'a str,
    /// This host's stable ID.
    pub(crate) host_id: &'a str,
    /// The app's name; sent only with a first registration.
    pub(crate) agent_name_hint: Option<&'a str>,
    /// The saved email; sent only when signing in again.
    pub(crate) login_hint: Option<&'a str>,
    /// Asks OpenAI to show the consent screen again. Used only when the user
    /// earlier declined the ChatGPT plan permission and now signs in again to
    /// grant it, as the docs describe under "ChatGPT plan use isn't enabled".
    pub(crate) prompt_consent: bool,
}

/// Builds the URL the browser is sent to.
pub(crate) fn authorization_url(endpoints: &Endpoints, request: &AuthorizationRequest) -> Url {
    let mut params: Vec<(&str, &str)> = vec![
        ("response_type", "code"),
        ("client_id", request.client_id),
        ("redirect_uri", request.redirect_uri),
        ("scope", super::SCOPES),
        ("resource", RESOURCE),
        ("state", request.state),
        ("nonce", request.nonce),
        ("code_challenge", request.code_challenge),
        ("code_challenge_method", "S256"),
        ("ext_agent_host_id", request.host_id),
    ];
    if let Some(name) = request.agent_name_hint {
        params.push(("agent_name_hint", name));
    }
    if let Some(email) = request.login_hint {
        params.push(("login_hint", email));
    }
    if request.prompt_consent {
        params.push(("prompt", "consent"));
    }
    // `parse_with_params` URL-encodes every value, as the docs require.
    Url::parse_with_params(&endpoints.authorize_url(), &params)
        .expect("the authorize endpoint is a valid URL")
}

/// A successful answer from the token endpoint.
///
/// See "Token response and refresh tokens" in
/// <https://developers.openai.com/siwc/token-sharing-open-source/token-reference>.
#[derive(Deserialize)]
pub(crate) struct TokenResponse {
    /// The new access token.
    pub(crate) access_token: Secret,
    /// The new (or replacement) refresh token.
    #[serde(default)]
    pub(crate) refresh_token: Option<Secret>,
    /// The ID token. Always sent for a code exchange with `openid`.
    #[serde(default)]
    pub(crate) id_token: Option<Secret>,
    /// The token type, `Bearer`.
    #[serde(default)]
    pub(crate) token_type: Option<String>,
    /// Seconds until the access token expires.
    #[serde(default)]
    pub(crate) expires_in: Option<u64>,
    /// The granted scopes, separated by spaces.
    #[serde(default)]
    pub(crate) scope: Option<String>,
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl TokenResponse {
    /// The granted scopes as a list.
    pub(crate) fn scopes(&self) -> Option<Vec<String>> {
        self.scope
            .as_ref()
            .map(|scope| scope.split_whitespace().map(str::to_owned).collect())
    }
}

/// Why an OAuth request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OAuthError {
    /// The server answered with an error.
    Rejected {
        /// The HTTP status.
        status: u16,
        /// The OAuth error code, such as `invalid_grant`, or `http_<status>`
        /// when the body had none.
        code: String,
        /// The server's description, if any.
        description: Option<String>,
    },
    /// The server could not be reached or the connection broke.
    Network(String),
    /// The server's answer did not have the expected shape.
    Protocol(String),
}

impl OAuthError {
    /// Whether the server said the refresh token can never work again.
    pub(crate) fn is_unusable_refresh_token(&self) -> bool {
        matches!(self, OAuthError::Rejected { code, .. }
            if UNUSABLE_REFRESH_TOKEN_CODES.contains(&code.as_str()))
    }

    /// Whether retrying later might succeed: network trouble or a server
    /// error.
    pub(crate) fn is_temporary(&self) -> bool {
        match self {
            OAuthError::Network(_) => true,
            OAuthError::Rejected { status, .. } => *status >= 500,
            OAuthError::Protocol(_) => false,
        }
    }

    /// A short description for error messages. Never contains a token: it
    /// is built from the error code and the server's description only.
    pub(crate) fn describe(&self) -> String {
        match self {
            OAuthError::Rejected {
                code,
                description: Some(description),
                ..
            } => format!("{code}: {description}"),
            OAuthError::Rejected { code, .. } => code.clone(),
            OAuthError::Network(message) | OAuthError::Protocol(message) => message.clone(),
        }
    }
}

/// Exchanges the authorization code for tokens.
///
/// Step 3 of
/// <https://developers.openai.com/siwc/token-sharing-open-source/sign-in#3-handle-the-callback-and-exchange-the-code>:
/// a form-encoded `authorization_code` grant with the issued client ID, the
/// code, the PKCE verifier, the same redirect URI and the same resource. No
/// client secret.
pub(crate) async fn exchange_code(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    client_id: &str,
    code: &str,
    code_verifier: &Secret,
    redirect_uri: &str,
) -> Result<TokenResponse, OAuthError> {
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", code_verifier.expose()),
        ("redirect_uri", redirect_uri),
        ("resource", RESOURCE),
    ];
    token_request(client, endpoints, &form).await
}

/// Gets a new access token with the refresh token.
///
/// "Refreshing tokens" in
/// <https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions#refreshing-tokens>:
/// a form-encoded `refresh_token` grant with the issued client ID, the
/// refresh token and the resource, and no `scope`, so the grant stays as it
/// is.
pub(crate) async fn refresh(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    client_id: &str,
    refresh_token: &Secret,
) -> Result<TokenResponse, OAuthError> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", refresh_token.expose()),
        ("resource", RESOURCE),
    ];
    token_request(client, endpoints, &form).await
}

/// Posts a form to the token endpoint and reads the answer.
async fn token_request(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    form: &[(&str, &str)],
) -> Result<TokenResponse, OAuthError> {
    let response = client
        .post(endpoints.token_url())
        .header(reqwest::header::ACCEPT, "application/json")
        .form(form)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let body = response.text().await.map_err(network_error)?;
    if !status.is_success() {
        return Err(rejection(status.as_u16(), &body));
    }
    serde_json::from_str(&body).map_err(|err| {
        // The body holds tokens, so only serde's position-based message is
        // kept, never the body itself.
        OAuthError::Protocol(format!("unreadable token response: {err}"))
    })
}

/// The parts of OpenAI's OpenID Connect discovery document yular reads.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Discovery {
    /// The issuer every ID token must name.
    pub(crate) issuer: String,
    /// Where OpenAI publishes the keys that sign ID tokens.
    pub(crate) jwks_uri: String,
    /// Where a refresh token is revoked when signing out.
    #[serde(default)]
    pub(crate) revocation_endpoint: Option<String>,
}

/// Fetches the discovery document.
///
/// The docs point to it for the JWKS ("On your website", which the sign-in
/// page refers to for ID-token validation) and for the revocation endpoint
/// ("End the renewable session").
pub(crate) async fn discover(
    client: &reqwest::Client,
    endpoints: &Endpoints,
) -> Result<Discovery, OAuthError> {
    let response = client
        .get(endpoints.discovery_url())
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let body = response.text().await.map_err(network_error)?;
    if !status.is_success() {
        return Err(rejection(status.as_u16(), &body));
    }
    let discovery: Discovery = serde_json::from_str(&body)
        .map_err(|err| OAuthError::Protocol(format!("unreadable discovery document: {err}")))?;
    // The docs require the ID token's issuer to match the one discovery
    // returns; yular also pins the issuer it expects, so a discovery
    // document from somewhere else cannot change who is trusted.
    if discovery.issuer != endpoints.issuer() {
        return Err(OAuthError::Protocol(format!(
            "the discovery document names the issuer {}, expected {}",
            discovery.issuer,
            endpoints.issuer()
        )));
    }
    // Nothing is sent to an address from the document unless it is on the
    // provider's own domain: see `Endpoints::check_discovered_url`.
    endpoints
        .check_discovered_url(&discovery.jwks_uri)
        .map_err(|reason| OAuthError::Protocol(format!("the key set address {reason}")))?;
    if let Some(revocation_endpoint) = &discovery.revocation_endpoint {
        endpoints
            .check_discovered_url(revocation_endpoint)
            .map_err(|reason| OAuthError::Protocol(format!("the revocation endpoint {reason}")))?;
    }
    Ok(discovery)
}

/// Revokes a refresh token, ending the renewable session.
///
/// "End the renewable session" in
/// <https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions#end-the-renewable-session>:
/// a form-encoded POST with the token, `token_type_hint=refresh_token` and
/// the issued client ID. An empty 200 means success, also for a token that
/// was already invalid.
pub(crate) async fn revoke(
    client: &reqwest::Client,
    revocation_endpoint: &str,
    client_id: &str,
    refresh_token: &Secret,
) -> Result<(), OAuthError> {
    let form = [
        ("token", refresh_token.expose()),
        ("token_type_hint", "refresh_token"),
        ("client_id", client_id),
    ];
    let response = client
        .post(revocation_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response.text().await.unwrap_or_default();
    Err(rejection(status.as_u16(), &body))
}

/// Turns an error response into an [`OAuthError`].
///
/// Standard OAuth errors look like `{"error": "invalid_grant",
/// "error_description": "..."}`; some OpenAI endpoints use `{"error":
/// {"code": "...", "message": "..."}}` instead. Both are understood.
fn rejection(status: u16, body: &str) -> OAuthError {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = &json["error"];
    let code = error
        .as_str()
        .or_else(|| error["code"].as_str())
        .or_else(|| error["type"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("http_{status}"));
    let description = json["error_description"]
        .as_str()
        .or_else(|| error["message"].as_str())
        .or_else(|| json["detail"].as_str())
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    OAuthError::Rejected {
        status,
        code,
        description,
    }
}

/// Describes a transport failure. reqwest's message names the URL, which
/// holds no secret: tokens only ever travel in request bodies.
fn network_error(err: reqwest::Error) -> OAuthError {
    OAuthError::Network(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_registration_url_has_every_documented_parameter() {
        let endpoints = Endpoints::production();
        let url = authorization_url(
            &endpoints,
            &AuthorizationRequest {
                client_id: "dynamic_agent_client",
                redirect_uri: "http://127.0.0.1:5555/auth/callback",
                state: "the-state",
                nonce: "the-nonce",
                code_challenge: "the-challenge",
                host_id: "urn:uuid:1234",
                agent_name_hint: Some("yular"),
                login_hint: None,
                prompt_consent: false,
            },
        );
        assert_eq!(
            url.as_str().split('?').next().unwrap(),
            "https://auth.openai.com/api/accounts/authorize"
        );
        let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let expected = [
            ("response_type", "code"),
            ("client_id", "dynamic_agent_client"),
            ("redirect_uri", "http://127.0.0.1:5555/auth/callback"),
            (
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            ),
            ("resource", "https://api.openai.com/v1"),
            ("state", "the-state"),
            ("nonce", "the-nonce"),
            ("code_challenge", "the-challenge"),
            ("code_challenge_method", "S256"),
            ("ext_agent_host_id", "urn:uuid:1234"),
            ("agent_name_hint", "yular"),
        ];
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(params, expected);
        // The redirect URI and scope are URL-encoded.
        assert!(
            url.as_str()
                .contains("http%3A%2F%2F127.0.0.1%3A5555%2Fauth%2Fcallback")
        );
    }

    #[test]
    fn a_returning_sign_in_sends_the_hint_and_no_name() {
        let url = authorization_url(
            &Endpoints::production(),
            &AuthorizationRequest {
                client_id: "oaiapp_123",
                redirect_uri: "http://127.0.0.1:1/auth/callback",
                state: "s",
                nonce: "n",
                code_challenge: "c",
                host_id: "urn:uuid:1",
                agent_name_hint: None,
                login_hint: Some("user@example.com"),
                prompt_consent: true,
            },
        );
        let params: std::collections::HashMap<String, String> =
            url.query_pairs().into_owned().collect();
        assert_eq!(params["client_id"], "oaiapp_123");
        assert_eq!(params["login_hint"], "user@example.com");
        assert_eq!(params["prompt"], "consent");
        assert!(!params.contains_key("agent_name_hint"));
        assert!(!params.contains_key("id_token_hint"));
        assert!(url.as_str().contains("login_hint=user%40example.com"));
    }

    #[test]
    fn rejections_are_read_in_both_error_shapes() {
        assert_eq!(
            rejection(
                400,
                r#"{"error":"invalid_grant","error_description":"expired"}"#
            ),
            OAuthError::Rejected {
                status: 400,
                code: "invalid_grant".to_owned(),
                description: Some("expired".to_owned()),
            }
        );
        assert_eq!(
            rejection(
                401,
                r#"{"error":{"code":"refresh_token_reused","message":"used"}}"#
            ),
            OAuthError::Rejected {
                status: 401,
                code: "refresh_token_reused".to_owned(),
                description: Some("used".to_owned()),
            }
        );
        assert_eq!(
            rejection(502, "<html>bad gateway</html>"),
            OAuthError::Rejected {
                status: 502,
                code: "http_502".to_owned(),
                description: None,
            }
        );
    }

    #[test]
    fn unusable_refresh_tokens_are_recognised() {
        for code in UNUSABLE_REFRESH_TOKEN_CODES {
            let error = OAuthError::Rejected {
                status: 400,
                code: code.to_owned(),
                description: None,
            };
            assert!(error.is_unusable_refresh_token(), "{code}");
            assert!(!error.is_temporary());
        }
        let invalid_client = OAuthError::Rejected {
            status: 401,
            code: "invalid_client".to_owned(),
            description: None,
        };
        assert!(!invalid_client.is_unusable_refresh_token());
        assert!(OAuthError::Network("down".to_owned()).is_temporary());
    }

    #[test]
    fn token_responses_never_print_their_tokens() {
        let response: TokenResponse = serde_json::from_str(
            r#"{"access_token":"at-secret","refresh_token":"rt-secret","id_token":"id-secret",
                "token_type":"Bearer","expires_in":3600,"scope":"openid email"}"#,
        )
        .unwrap();
        let text = format!("{response:?}");
        assert!(!text.contains("secret"));
        assert_eq!(
            response.scopes().unwrap(),
            ["openid".to_owned(), "email".to_owned()]
        );
    }
}

//! Individual OAuth requests, following the references' native PKCE flow.
//!
//! Hermes agent/anthropic_credentials.py:945-996 describes authorization
//! and exchange; :515-530 describes refresh. No client secret or OIDC.

use super::store::Tokens;
use super::{CLIENT_ID, Endpoints, SCOPES};
use crate::sign_in::files::{Secret, now_unix};
use reqwest::Url;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

/// omp claude-code-fingerprint.ts:18-19 pins the newer axios version.
const TOKEN_USER_AGENT: &str = "axios/1.15.2";
/// omp catalog compat/rules/auth/anthropic.kdl:43-46.
const TOKEN_ACCEPT: &str = "application/json, text/plain, */*";

pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        // Never forward codes or tokens through an unexpected redirect.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("the HTTP client can be built")
}
pub(crate) fn authorization_url(
    endpoints: &Endpoints,
    redirect: &str,
    state: &str,
    challenge: &str,
) -> Url {
    Url::parse_with_params(
        &endpoints.authorize,
        &[
            ("code", "true"),
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", redirect),
            ("scope", SCOPES),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ],
    )
    .expect("the authorization endpoint is a valid URL")
}
#[derive(Debug, thiserror::Error)]
pub(crate) enum OAuthError {
    #[error("the token request was refused (HTTP {status})")]
    Rejected {
        status: u16,
        unusable_refresh_token: bool,
    },
    #[error("could not reach the sign-in server")]
    Network,
    #[error("{0}")]
    Protocol(String),
}
impl OAuthError {
    /// Hermes anthropic_credentials.py:412-428 identifies dead grants by
    /// both HTTP status and OAuth code. A status alone is not enough.
    pub(crate) fn is_unusable_refresh_token(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                unusable_refresh_token: true,
                ..
            }
        )
    }
}

#[derive(Deserialize)]
struct Rejection {
    #[serde(default)]
    error: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Secret,
    #[serde(default)]
    refresh_token: Option<Secret>,
    #[serde(default)]
    expires_in: serde_json::Value,
    #[serde(default)]
    scope: Option<String>,
}
pub(crate) async fn exchange(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    code: &str,
    state: &str,
    verifier: &Secret,
    redirect: &str,
) -> Result<Tokens, OAuthError> {
    post(
        client,
        endpoints,
        json!({"grant_type":"authorization_code", "client_id":CLIENT_ID,
        "code":code, "state":state, "code_verifier":verifier.expose(), "redirect_uri":redirect}),
        None,
    )
    .await
}
pub(crate) async fn refresh(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    tokens: &Tokens,
) -> Result<Tokens, OAuthError> {
    let refresh = tokens
        .refresh_token
        .as_ref()
        .ok_or_else(|| OAuthError::Protocol("no refresh token was issued".into()))?;
    post(
        client,
        endpoints,
        json!({"grant_type":"refresh_token", "client_id":CLIENT_ID,
        "refresh_token":refresh.expose()}),
        Some(tokens),
    )
    .await
}
async fn post(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    body: serde_json::Value,
    previous: Option<&Tokens>,
) -> Result<Tokens, OAuthError> {
    let response = client
        .post(&endpoints.token)
        .header("user-agent", TOKEN_USER_AGENT)
        .header("accept", TOKEN_ACCEPT)
        .json(&body)
        .send()
        .await
        .map_err(|_| OAuthError::Network)?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        // Retain only a classification, never an untrusted code/description:
        // the server can echo credentials in either field.
        let bytes = response.bytes().await.map_err(|_| OAuthError::Network)?;
        let unusable_refresh_token = matches!(status, 400 | 401)
            && serde_json::from_slice::<Rejection>(&bytes).is_ok_and(|error| {
                matches!(
                    error.error.as_str(),
                    "invalid_grant" | "invalid_token" | "refresh_token_reused"
                )
            });
        return Err(OAuthError::Rejected {
            status,
            unusable_refresh_token,
        });
    }
    let bytes = response.bytes().await.map_err(|_| OAuthError::Network)?;
    let response: TokenResponse = serde_json::from_slice(&bytes)
        .map_err(|e| OAuthError::Protocol(crate::sign_in::json_error("the token response", &e)))?;
    let tokens = Tokens {
        access_token: response.access_token,
        refresh_token: response
            .refresh_token
            .or_else(|| previous.and_then(|t| t.refresh_token.clone())),
        saved_at: now_unix(),
        // Hermes anthropic_credentials.py:493-497 supplies the 1-hour fallback.
        expires_in: access_token_lifetime(&response.expires_in),
        scopes: response
            .scope
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_else(|| {
                previous
                    .map(|t| t.scopes.clone())
                    .unwrap_or_else(|| SCOPES.split_whitespace().map(str::to_owned).collect())
            }),
    };
    if !tokens.valid() {
        return Err(OAuthError::Protocol(
            "missing inference permission, empty tokens or out-of-range expiry".into(),
        ));
    }
    Ok(tokens)
}

/// Hermes anthropic_credentials.py:492-497 defaults missing/corrupt expiry
/// to one hour, so a rotated refresh token is not lost over a bad lifetime.
/// Store whole seconds conservatively: fractional lifetimes expire earlier.
fn access_token_lifetime(value: &serde_json::Value) -> u64 {
    value
        .as_f64()
        .filter(|seconds| seconds.is_finite() && (0.0..=10.0 * 365.0 * 86400.0).contains(seconds))
        .map(|seconds| seconds as u64)
        .unwrap_or(3600)
}

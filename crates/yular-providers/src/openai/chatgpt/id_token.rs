//! Validating the ID token that comes back from a sign-in.
//!
//! Step 4 of
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in#4-validate-the-id-token-and-chatgpt-plan-permission>:
//! verify the signature against OpenAI's published keys (JWKS), then check
//! the issuer, the audience (the issued client ID), the expiry and the nonce
//! saved for this attempt. Only then is the token's `sub` trusted as the
//! account's identity.

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

use super::oauth::{Discovery, OAuthError};
use super::store::Secret;

/// How many seconds of clock difference between this computer and OpenAI's
/// servers are tolerated when checking expiry. The docs' example allows 5.
const CLOCK_SKEW_SECONDS: u64 = 5;

/// The verified identity in an ID token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    /// The account's stable identifier.
    pub(crate) subject: String,
    /// The account's email address, if the token carried one.
    pub(crate) email: Option<String>,
}

/// The claims yular reads; the library checks `iss`, `aud` and `exp`.
#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

/// Fetches OpenAI's signing keys and validates `id_token` with them.
pub(crate) async fn verify(
    client: &reqwest::Client,
    discovery: &Discovery,
    id_token: &Secret,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, String> {
    let keys = fetch_keys(client, &discovery.jwks_uri)
        .await
        .map_err(|err| format!("could not fetch OpenAI's signing keys: {}", err.describe()))?;
    validate(id_token, &keys, &discovery.issuer, client_id, nonce)
}

/// Downloads the JWKS document.
async fn fetch_keys(client: &reqwest::Client, jwks_uri: &str) -> Result<JwkSet, OAuthError> {
    let response = client
        .get(jwks_uri)
        .send()
        .await
        .map_err(|err| OAuthError::Network(err.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(OAuthError::Rejected {
            status: status.as_u16(),
            code: format!("http_{}", status.as_u16()),
            description: None,
        });
    }
    response
        .json()
        .await
        .map_err(|err| OAuthError::Protocol(format!("unreadable key set: {err}")))
}

/// Checks the token against the keys and the expected values.
///
/// Kept separate from the network part so it can be tested on its own. The
/// error messages describe what failed, never the token.
pub(crate) fn validate(
    id_token: &Secret,
    keys: &JwkSet,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, String> {
    let token = id_token.expose();
    let header =
        jsonwebtoken::decode_header(token).map_err(|err| format!("unreadable ID token: {err}"))?;

    // Only public-key algorithms make sense here. Accepting a shared-secret
    // (HMAC) algorithm would let anyone who knows the public key forge a
    // token, a classic JWT mistake.
    if matches!(
        header.alg,
        Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512
    ) {
        return Err(format!(
            "the ID token uses {:?}, which is not a public-key algorithm",
            header.alg
        ));
    }

    // The key ID in the token's header says which published key signed it.
    // A key set with a single key may be used for a token without one.
    let jwk = match &header.kid {
        Some(kid) => keys.find(kid),
        None if keys.keys.len() == 1 => keys.keys.first(),
        None => None,
    }
    .ok_or_else(|| "the ID token was not signed with any of OpenAI's published keys".to_owned())?;
    let key = DecodingKey::from_jwk(jwk).map_err(|err| format!("unusable signing key: {err}"))?;

    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = CLOCK_SKEW_SECONDS;

    let claims = jsonwebtoken::decode::<Claims>(token, &key, &validation)
        .map_err(|err| format!("the ID token is not valid: {err}"))?
        .claims;

    if claims.nonce.as_deref() != Some(nonce) {
        return Err("the ID token's nonce does not match this sign-in attempt".to_owned());
    }
    if claims.sub.is_empty() {
        return Err("the ID token does not name an account".to_owned());
    }
    Ok(Identity {
        subject: claims.sub,
        email: claims.email.filter(|email| !email.is_empty()),
    })
}

//! Validating the ID token that comes back from a sign-in.
//!
//! Step 4 of
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in#4-validate-the-id-token-and-chatgpt-plan-permission>:
//! verify the signature against OpenAI's published keys (JWKS), then check
//! the issuer, the audience (the issued client ID), the expiry and the nonce
//! saved for this attempt. Only then is the token's `sub` trusted as the
//! account's identity.

use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

use super::oauth::{Discovery, OAuthError};
use super::store::Secret;

/// The only signature algorithms accepted for ID tokens.
///
/// OpenAI's discovery document advertises exactly `RS256` in
/// `id_token_signing_alg_values_supported`, and every key in its key set is
/// an RSA key marked `"alg": "RS256"` (checked on 2026-11-30). Anything else
/// is refused: an allow-list, rather than a list of known-bad algorithms,
/// also keeps out algorithms nobody thought of. Above all it keeps out the
/// shared-secret (HMAC) algorithms, with which anyone who knows the public
/// key could forge a token, and `none`, which has no signature at all.
const ALLOWED_ALGORITHMS: [Algorithm; 1] = [Algorithm::RS256];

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
///
/// `discovery` has been checked by `oauth::discover`: its issuer is the
/// expected one and its key set address is on the provider's own domain.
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
    let body = response
        .text()
        .await
        .map_err(|err| OAuthError::Network(err.to_string()))?;
    serde_json::from_str(&body)
        .map_err(|err| OAuthError::Protocol(super::json_error("the key set", &err)))
}

/// Checks the token against the keys and the expected values.
///
/// Kept separate from the network part so it can be tested on its own. The
/// error messages describe what failed, never the token or its claims.
pub(crate) fn validate(
    id_token: &Secret,
    keys: &JwkSet,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, String> {
    let token = id_token.expose();
    // An unknown algorithm such as `none` already fails here: the library
    // cannot even represent it.
    let header = jsonwebtoken::decode_header(token)
        .map_err(|err| format!("unreadable ID token ({})", describe(&err)))?;

    if !ALLOWED_ALGORITHMS.contains(&header.alg) {
        return Err(format!(
            "the ID token is signed with {:?}, which yular does not accept",
            header.alg
        ));
    }

    // The key ID in the token's header says which published key signed it.
    // OpenAI's key set holds several keys, each with an ID, so a token
    // without one is refused rather than tried against a guess.
    let kid = header
        .kid
        .as_deref()
        .ok_or_else(|| "the ID token does not say which key signed it".to_owned())?;
    let jwk = keys.find(kid).ok_or_else(|| {
        "the ID token was not signed with any of OpenAI's published keys".to_owned()
    })?;
    let key = DecodingKey::from_jwk(jwk)
        .map_err(|err| format!("unusable signing key ({})", describe(&err)))?;

    let mut validation = Validation::new(header.alg);
    // Only the allowed algorithms, whatever the header says. The library
    // also refuses a key of another kind than the algorithm (for example a
    // shared secret published in the key set for an RSA algorithm).
    validation.algorithms = ALLOWED_ALGORITHMS.to_vec();
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = CLOCK_SKEW_SECONDS;

    let claims = jsonwebtoken::decode::<Claims>(token, &key, &validation)
        .map_err(|err| format!("the ID token is not valid: {}", describe(&err)))?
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

/// Says what is wrong with a token, without quoting it. The library's own
/// messages can quote claim values, such as an email address in a claim of
/// the wrong type.
fn describe(err: &jsonwebtoken::errors::Error) -> String {
    match err.kind() {
        ErrorKind::InvalidSignature => "the signature does not match".to_owned(),
        ErrorKind::ExpiredSignature => "it has expired".to_owned(),
        ErrorKind::ImmatureSignature => "it is not valid yet".to_owned(),
        ErrorKind::InvalidIssuer => "it names another issuer".to_owned(),
        ErrorKind::InvalidAudience => "it was issued for another client".to_owned(),
        // The name is one of the claim names yular asks for, never a value.
        ErrorKind::MissingRequiredClaim(name) => format!("the {name} claim is missing"),
        ErrorKind::InvalidAlgorithm | ErrorKind::MissingAlgorithm => {
            "its algorithm does not match the key".to_owned()
        }
        ErrorKind::InvalidRsaKey(_)
        | ErrorKind::InvalidEcdsaKey
        | ErrorKind::InvalidEddsaKey
        | ErrorKind::InvalidKeyFormat => "the key is not usable".to_owned(),
        _ => "it is malformed or has a claim of the wrong type".to_owned(),
    }
}

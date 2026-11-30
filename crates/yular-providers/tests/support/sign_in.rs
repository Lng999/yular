//! A local imitation of OpenAI's sign-in server, for tests.
//!
//! It serves the discovery document, the signing keys (JWKS), the token
//! endpoint and the revocation endpoint at the paths the docs give, plus the
//! Responses API under `/v1`. The tests play the browser themselves: they
//! read the authorization URL yular builds and call yular's loopback
//! callback the way OpenAI's redirect would.
//!
//! This file is shared by the provider tests and the command line's
//! end-to-end tests (which include it with `#[path]`), so not every helper
//! is used by both.
#![allow(dead_code)]

use std::collections::HashMap;

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// An RSA private key (PKCS#1, DER-encoded) generated only for these tests.
/// It signs the fake ID tokens, and its public half is what the mock JWKS
/// publishes. It protects nothing. It is stored as DER rather than PEM
/// because reading PEM would need a `jsonwebtoken` feature that pulls in a
/// dependency newer than yular's minimum Rust version allows.
const TEST_KEY_DER: &[u8] = include_bytes!("../fixtures/id_token_test_key.der");

/// The public modulus of the test key, base64url-encoded, as a JWK carries
/// it.
pub const TEST_KEY_MODULUS: &str = "tlTdRSQCvcLwtBJ-uqSRZH-alzH_BvtDMLrMyN7Bsc9EGJusu3LSxHKUWT_4qUtLh5KKmYsVwqtjA_MotpGXNJAvJHigS46v021dPYzDuyyp5iT9CKETItunemyAHARfnrQ2GKOgv2c1jc31rI7UUxk1lrQ9pJKSy02vp8OY8xkHyAmJo8O-QO1jMcC3peH9h_pEPSPSbSpFtJJrHw2qIp_CDcs61SYrVbPbdXKorJ_D-o6bM_yAQr8y9eTdeMXD97eulpxJBrJ9bZEx-xbr0TfPE8ljfq6NjbAKk_bm_OS5UQN6BO6FOl4zIXO_AJElVVZ9VtfFVIGLVDw2JeHLXw";

/// The key ID the mock JWKS and the fake tokens use.
pub const KEY_ID: &str = "test-key-1";

/// The client ID the mock server "issues" on first registration.
pub const ISSUED_CLIENT_ID: &str = "oaiapp_test_client";
/// The account the fake ID tokens name.
pub const SUBJECT: &str = "user-subject-1";
/// That account's email address.
pub const EMAIL: &str = "user@example.com";

/// Every scope, as granted when the user allows everything.
pub const ALL_SCOPES: &str =
    "chatgpt.tokens.use.direct email offline_access openid profile resource.invoke";
/// The scopes granted when the user declines the ChatGPT plan permission.
pub const IDENTITY_SCOPES: &str = "email offline_access openid profile";

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The mock server.
pub struct MockSignIn {
    /// The underlying wiremock server, for mounting more mocks.
    pub server: MockServer,
}

impl MockSignIn {
    /// Starts the server with the discovery document, the JWKS and a
    /// revocation endpoint that accepts everything.
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(discovery_document(&server.uri())),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(key_set()))
            .mount(&server)
            .await;
        // The docs: an empty 200 is the revocation success response.
        Mock::given(method("POST"))
            .and(path("/oauth/revoke"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Self { server }
    }

    /// Answers discovery requests with `response` (instead of the default
    /// document).
    pub async fn on_discovery(&self, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(response)
            .with_priority(1)
            .mount(&self.server)
            .await;
    }

    /// Answers key set requests with `response` (instead of the default
    /// key set).
    pub async fn on_key_set(&self, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/.well-known/jwks.json"))
            .respond_with(response)
            .with_priority(1)
            .mount(&self.server)
            .await;
    }

    /// How many requests the server has received.
    pub async fn request_count(&self) -> usize {
        self.server.received_requests().await.unwrap().len()
    }

    /// The issuer, which stands in for `https://auth.openai.com`.
    pub fn issuer(&self) -> String {
        self.server.uri()
    }

    /// The API base, which stands in for `https://api.openai.com/v1`.
    pub fn api_base(&self) -> String {
        format!("{}/v1", self.server.uri())
    }

    /// Answers authorization-code exchanges with `response`.
    pub async fn on_code_exchange(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    /// Answers refreshes with `response`.
    pub async fn on_refresh(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    /// Answers revocations with `response` (instead of the default 200).
    pub async fn on_revoke(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/oauth/revoke"))
            .respond_with(response)
            .with_priority(1)
            .mount(&self.server)
            .await;
    }

    /// The form fields of every POST to `request_path`, in order.
    pub async fn forms(&self, request_path: &str) -> Vec<HashMap<String, String>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request.method.as_str() == "POST" && request.url.path() == request_path
            })
            .map(|request| {
                url_form(std::str::from_utf8(&request.body).expect("a form body is text"))
            })
            .collect()
    }

    /// The form fields of every request to the token endpoint.
    pub async fn token_forms(&self) -> Vec<HashMap<String, String>> {
        self.forms("/api/accounts/oauth/token").await
    }

    /// The requests to the Responses API.
    pub async fn responses_requests(&self) -> Vec<wiremock::Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == "/v1/responses")
            .collect()
    }
}

/// The discovery document the mock serves by default, shaped like
/// OpenAI's.
pub fn discovery_document(issuer: &str) -> Value {
    json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/api/accounts/authorize"),
        "token_endpoint": format!("{issuer}/api/accounts/oauth/token"),
        "jwks_uri": format!("{issuer}/.well-known/jwks.json"),
        "revocation_endpoint": format!("{issuer}/oauth/revoke"),
        "id_token_signing_alg_values_supported": ["RS256"],
    })
}

/// The key set the mock serves by default: the test key's public half.
pub fn key_set() -> Value {
    json!({
        "keys": [{
            "kty": "RSA", "use": "sig", "alg": "RS256", "kid": KEY_ID,
            "n": TEST_KEY_MODULUS, "e": "AQAB",
        }]
    })
}

/// Decodes a form body or a query string.
pub fn url_form(text: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://x/?{text}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// The query parameters of a URL.
pub fn query(url: &str) -> HashMap<String, String> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// A signed ID token with these claims.
pub fn sign(claims: &Value) -> String {
    let header = Header {
        alg: Algorithm::RS256,
        kid: Some(KEY_ID.to_owned()),
        ..Header::default()
    };
    sign_with(&header, claims)
}

/// A token with this header and these claims, signed with the test RSA key
/// (or, for an HMAC algorithm in the header, with the test key's public
/// modulus as the shared secret, the way an attacker would try it).
pub fn sign_with(header: &Header, claims: &Value) -> String {
    let key = match header.alg {
        Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => {
            EncodingKey::from_secret(TEST_KEY_MODULUS.as_bytes())
        }
        _ => EncodingKey::from_rsa_der(TEST_KEY_DER),
    };
    jsonwebtoken::encode(header, claims, &key).unwrap()
}

/// The claims of a valid ID token from `issuer` for `audience` and `nonce`.
pub fn id_claims(issuer: &str, audience: &str, nonce: &str) -> Value {
    json!({
        "iss": issuer,
        "sub": SUBJECT,
        "aud": [audience],
        "nonce": nonce,
        "email": EMAIL,
        "email_verified": true,
        "iat": now(),
        "exp": now() + 3600,
    })
}

/// A token-endpoint answer, as the docs' token reference describes it.
pub fn token_response(
    id_token: &str,
    access_token: &str,
    refresh_token: &str,
    scope: &str,
) -> Value {
    json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "id_token": id_token,
        "token_type": "Bearer",
        "expires_in": 3600,
        "scope": scope,
        "earliest_refresh_at": now() + 60,
    })
}

/// Plays the browser coming back from OpenAI: requests the loopback
/// `redirect_uri` with `params`. Returns the page yular shows.
pub async fn return_to(redirect_uri: &str, params: &[(&str, &str)]) -> (u16, String) {
    let url = reqwest::Url::parse_with_params(redirect_uri, params).unwrap();
    let response = reqwest::get(url).await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

/// A credentials file as yular writes it, for tests that start signed in.
/// `saved_at` decides whether the access token is still valid.
pub fn credentials_file(
    issuer: &str,
    access_token: &str,
    refresh_token: &str,
    saved_at: u64,
) -> Value {
    json!({
        "version": 1,
        "openai_chatgpt": {
            "issuer": issuer,
            "subject": SUBJECT,
            "email": EMAIL,
            "client_id": ISSUED_CLIENT_ID,
            "tokens": {
                "id_token": sign(&id_claims(issuer, ISSUED_CLIENT_ID, "n")),
                "access_token": access_token,
                "refresh_token": refresh_token,
                "token_type": "Bearer",
                "expires_in": 3600,
                "scopes": ALL_SCOPES.split(' ').collect::<Vec<_>>(),
                "saved_at": saved_at,
            }
        }
    })
}

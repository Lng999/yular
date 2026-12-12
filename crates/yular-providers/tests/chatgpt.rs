//! Tests for signing in with ChatGPT and using the sign-in, against a local
//! imitation of OpenAI's sign-in server and Responses API.
//!
//! No real OpenAI server is contacted, and no real account is involved.

#[path = "support/sign_in.rs"]
mod sign_in;

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use sign_in::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};
use yular_protocol::{ContentBlock, Message, Role, ToolResult, ToolSpec, ToolStatus};
use yular_providers::openai::OpenAiCredentials;
use yular_providers::openai::chatgpt::{
    BrowserPages, ChatGptSession, CredentialStore, Endpoints, SignInAttempt, SignInError,
    SignInOutcome, SignInState, SignOutOutcome, sign_out,
};
use yular_providers::{OpenAiProvider, Provider, ProviderError, Request, StreamEvent, Timeouts};

const SUCCESS_PAGE: &str = "signed in";
const FAILURE_PAGE: &str = "sign-in failed";
const WRONG_ATTEMPT_PAGE: &str = "not this sign-in";

fn pages() -> BrowserPages {
    BrowserPages {
        success: SUCCESS_PAGE.to_owned(),
        failure: FAILURE_PAGE.to_owned(),
        wrong_attempt: WRONG_ATTEMPT_PAGE.to_owned(),
    }
}

fn endpoints(mock: &MockSignIn) -> Endpoints {
    Endpoints::custom(mock.issuer(), mock.api_base())
}

/// Runs one sign-in: starts it, lets `browser` play the browser with the
/// authorization URL's parameters, and returns the outcome and what the
/// browser was shown.
async fn sign_in_with<F, Fut>(
    mock: &MockSignIn,
    store: &CredentialStore,
    browser: F,
) -> (
    Result<SignInOutcome, SignInError>,
    HashMap<String, String>,
    (u16, String),
)
where
    F: FnOnce(HashMap<String, String>) -> Fut,
    Fut: std::future::Future<Output = (u16, String)>,
{
    let attempt = SignInAttempt::start(store.clone(), endpoints(mock))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(30), &pages()).await });
    let page = browser(params.clone()).await;
    (waiting.await.unwrap(), params, page)
}

/// The usual happy path: OpenAI issues a client ID (on first registration)
/// and tokens for the nonce in the URL.
async fn successful_sign_in(
    mock: &MockSignIn,
    store: &CredentialStore,
    scope: &'static str,
) -> (
    Result<SignInOutcome, SignInError>,
    HashMap<String, String>,
    (u16, String),
) {
    sign_in_with(mock, store, |params| async move {
        answer_code_exchange(mock, &params["nonce"], scope).await;
        let mut back = vec![("code", "the-code"), ("state", params["state"].as_str())];
        if params["client_id"] == "dynamic_agent_client" {
            back.push(("client_id", ISSUED_CLIENT_ID));
        }
        back.push(("scope", scope));
        return_to(&params["redirect_uri"], &back).await
    })
    .await
}

/// Makes the mock answer the next code exchange with valid tokens for
/// `nonce`.
async fn answer_code_exchange(mock: &MockSignIn, nonce: &str, scope: &str) {
    let id_token = sign(&id_claims(&mock.issuer(), ISSUED_CLIENT_ID, nonce));
    let response = token_response(&id_token, "access-1", "refresh-1", scope);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        // Each sign-in gets a token for its own nonce.
        .up_to_n_times(1)
        .mount(&mock.server)
        .await;
}

/// The callback parameters OpenAI's redirect brings on a first sign-in.
fn real_callback(state: &str) -> Vec<(&str, &str)> {
    vec![
        ("code", "the-code"),
        ("state", state),
        ("client_id", ISSUED_CLIENT_ID),
        ("scope", ALL_SCOPES),
    ]
}

fn new_store() -> (tempfile::TempDir, CredentialStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path().join("yular"));
    (dir, store)
}

fn saved(store: &CredentialStore) -> Value {
    serde_json::from_str(&std::fs::read_to_string(store.credentials_path()).unwrap()).unwrap()
}

// ----- Signing in ------------------------------------------------------------

#[tokio::test]
async fn a_first_sign_in_registers_yular_and_saves_the_credentials() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();

    let (outcome, params, page) = successful_sign_in(&mock, &store, ALL_SCOPES).await;

    assert_eq!(
        outcome.unwrap(),
        SignInOutcome::SignedIn {
            email: Some(EMAIL.to_owned()),
            first_time: true
        }
    );
    assert_eq!(page, (200, SUCCESS_PAGE.to_owned()));

    // The authorization request, parameter by parameter.
    let host_id = std::fs::read_to_string(store.host_id_path()).unwrap();
    assert_eq!(params["client_id"], "dynamic_agent_client");
    assert_eq!(params["agent_name_hint"], "yular");
    assert_eq!(params["ext_agent_host_id"], host_id.trim());
    assert!(params["ext_agent_host_id"].starts_with("urn:uuid:"));
    assert_eq!(params["response_type"], "code");
    assert_eq!(
        params["scope"],
        "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
    );
    assert_eq!(params["resource"], "https://api.openai.com/v1");
    assert_eq!(params["code_challenge_method"], "S256");
    let redirect = reqwest::Url::parse(&params["redirect_uri"]).unwrap();
    assert_eq!(redirect.scheme(), "http");
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_eq!(redirect.path(), "/auth/callback");
    assert!(params["state"].len() >= 43 && params["nonce"].len() >= 43);
    assert!(!params.contains_key("login_hint") && !params.contains_key("id_token_hint"));

    // The code exchange: the issued client ID, never the dynamic one, the
    // same redirect URI and resource, a verifier matching the challenge, and
    // no secret.
    let forms = mock.token_forms().await;
    assert_eq!(forms.len(), 1);
    let form = &forms[0];
    let mut keys: Vec<&str> = form.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "client_id",
            "code",
            "code_verifier",
            "grant_type",
            "redirect_uri",
            "resource"
        ]
    );
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["client_id"], ISSUED_CLIENT_ID);
    assert_eq!(form["code"], "the-code");
    assert_eq!(form["redirect_uri"], params["redirect_uri"]);
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    use base64::Engine;
    use sha2::Digest;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(form["code_verifier"].as_bytes()));
    assert_eq!(challenge, params["code_challenge"]);

    // The saved record.
    let file = saved(&store);
    let record = &file["openai_chatgpt"];
    assert_eq!(record["client_id"], ISSUED_CLIENT_ID);
    assert_eq!(record["subject"], SUBJECT);
    assert_eq!(record["email"], EMAIL);
    assert_eq!(record["issuer"], mock.issuer());
    assert_eq!(record["tokens"]["access_token"], "access-1");
    assert_eq!(record["tokens"]["refresh_token"], "refresh-1");
    assert_eq!(record["tokens"]["expires_in"], 3600);
    assert!(
        record["tokens"]["scopes"]
            .as_array()
            .unwrap()
            .contains(&json!("chatgpt.tokens.use.direct"))
    );
    // The host ID is not in the credentials file.
    assert!(!file.to_string().contains("urn:uuid:"));
    let summary = store.summary().unwrap().unwrap();
    assert!(matches!(summary.state, SignInState::SignedIn { .. }));
}

#[tokio::test]
async fn signing_in_again_reuses_the_issued_client_id_and_host_id() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    let (_, first, _) = successful_sign_in(&mock, &store, ALL_SCOPES).await;

    let (outcome, params, _) = successful_sign_in(&mock, &store, ALL_SCOPES).await;

    assert_eq!(
        outcome.unwrap(),
        SignInOutcome::SignedIn {
            email: Some(EMAIL.to_owned()),
            first_time: false
        }
    );
    assert_eq!(params["client_id"], ISSUED_CLIENT_ID);
    assert_eq!(params["login_hint"], EMAIL);
    assert!(!params.contains_key("agent_name_hint"));
    assert!(!params.contains_key("prompt"));
    assert_eq!(params["ext_agent_host_id"], first["ext_agent_host_id"]);
    // Fresh values for every attempt.
    assert_ne!(params["state"], first["state"]);
    assert_ne!(params["nonce"], first["nonce"]);
    assert_ne!(params["code_challenge"], first["code_challenge"]);
    assert_eq!(mock.token_forms().await[1]["client_id"], ISSUED_CLIENT_ID);
}

#[tokio::test]
async fn without_the_plan_permission_the_sign_in_is_kept_but_not_usable() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();

    let (outcome, _, _) = successful_sign_in(&mock, &store, IDENTITY_SCOPES).await;

    assert_eq!(
        outcome.unwrap(),
        SignInOutcome::PlanUsageNotGranted {
            email: Some(EMAIL.to_owned())
        }
    );
    assert_eq!(
        store.summary().unwrap().unwrap().state,
        SignInState::PlanUsageNotGranted
    );
    assert!(
        ChatGptSession::load(store.clone(), endpoints(&mock))
            .unwrap()
            .is_none()
    );

    // The next sign-in asks for consent again, with every scope, so the user
    // can grant the permission this time.
    let (outcome, params, _) = successful_sign_in(&mock, &store, ALL_SCOPES).await;
    assert_eq!(params["prompt"], "consent");
    assert!(params["scope"].contains("chatgpt.tokens.use.direct"));
    assert_eq!(
        outcome.unwrap(),
        SignInOutcome::SignedIn {
            email: Some(EMAIL.to_owned()),
            first_time: true
        }
    );
}

#[tokio::test]
async fn a_declined_sign_in_exchanges_nothing_and_saves_nothing() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();

    let (outcome, _, page) = sign_in_with(&mock, &store, |params| async move {
        return_to(
            &params["redirect_uri"],
            &[("error", "access_denied"), ("state", &params["state"])],
        )
        .await
    })
    .await;

    assert!(matches!(outcome, Err(SignInError::Denied)), "{outcome:?}");
    assert_eq!(page, (200, FAILURE_PAGE.to_owned()));
    assert!(mock.token_forms().await.is_empty());
    assert!(!store.credentials_path().exists());
    // The host ID was saved before the attempt, as the docs require.
    assert!(store.host_id_path().exists());
}

#[tokio::test]
async fn a_callback_with_the_wrong_state_is_ignored_and_the_sign_in_continues() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    // The browser below borrows the mock; `async move` moves only this
    // reference into it.
    let mock_ref = &mock;

    let (outcome, _, page) = sign_in_with(&mock, &store, |params| async move {
        let redirect = params["redirect_uri"].as_str();
        let other = return_to(&redirect.replace("/auth/callback", "/favicon.ico"), &[]).await;
        assert_eq!(other.0, 404);
        // Another browser tab, a web page or a local process sends requests
        // to the callback address: a forged code, a forged cancellation and
        // one without any state. None of them may end the sign-in.
        for stray in [
            vec![
                ("code", "forged"),
                ("state", "forged"),
                ("client_id", ISSUED_CLIENT_ID),
            ],
            vec![("error", "access_denied"), ("state", "forged")],
            vec![("code", "forged")],
        ] {
            assert_eq!(
                return_to(redirect, &stray).await,
                (400, WRONG_ATTEMPT_PAGE.to_owned()),
                "{stray:?}"
            );
        }
        // Then the real browser comes back.
        answer_code_exchange(mock_ref, &params["nonce"], ALL_SCOPES).await;
        return_to(redirect, &real_callback(&params["state"])).await
    })
    .await;

    assert!(
        matches!(outcome, Ok(SignInOutcome::SignedIn { .. })),
        "{outcome:?}"
    );
    assert_eq!(page, (200, SUCCESS_PAGE.to_owned()));
    // Only the real code was exchanged.
    let forms = mock.token_forms().await;
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["code"], "the-code");
}

#[tokio::test]
async fn the_real_callback_is_handled_only_once() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    let attempt = SignInAttempt::start(store.clone(), endpoints(&mock))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    answer_code_exchange(&mock, &params["nonce"], ALL_SCOPES).await;
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(30), &pages()).await });

    let callback =
        reqwest::Url::parse_with_params(&params["redirect_uri"], &real_callback(&params["state"]))
            .unwrap();
    assert_eq!(reqwest::get(callback.clone()).await.unwrap().status(), 200);
    assert!(waiting.await.unwrap().is_ok());

    // The listener is gone once the sign-in is complete: the same callback
    // again reaches nothing, and nothing is exchanged a second time.
    assert!(reqwest::get(callback).await.is_err());
    assert_eq!(mock.token_forms().await.len(), 1);
}

/// Opens a raw connection to the listener and sends `bytes`, ignoring
/// errors: the listener may close the connection before reading it all.
async fn send_raw(redirect_uri: &str, bytes: &[u8]) -> tokio::net::TcpStream {
    use tokio::io::AsyncWriteExt;
    let url = reqwest::Url::parse(redirect_uri).unwrap();
    let address = (url.host_str().unwrap(), url.port().unwrap());
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let _ = stream.write_all(bytes).await;
    stream
}

#[tokio::test]
async fn broken_requests_neither_crash_nor_stop_the_listener() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    // The browser below borrows the mock; `async move` moves only this
    // reference into it.
    let mock_ref = &mock;

    let started = std::time::Instant::now();
    let (outcome, _, page) = sign_in_with(&mock, &store, |params| async move {
        let redirect = params["redirect_uri"].as_str();
        let state = params["state"].as_str();
        // A client that connects and sends nothing, kept open throughout.
        let _silent = send_raw(redirect, b"").await;
        // A request head far larger than the listener reads.
        let mut huge = b"GET /auth/callback?code=x&pad=".to_vec();
        huge.extend(std::iter::repeat_n(b'a', 200 * 1024));
        let _huge = send_raw(redirect, &huge).await;
        // Malformed request lines, including ones that carry the real state.
        let malformed: Vec<Vec<u8>> = vec![
            b"\r\n\r\n".to_vec(),
            b"NOT-HTTP\r\n\r\n".to_vec(),
            b"GET\r\n\r\n".to_vec(),
            format!("POST /auth/callback?code=x&state={state} HTTP/1.1\r\n\r\n").into_bytes(),
            format!("GET auth/callback?code=x&state={state} HTTP/1.1\r\n\r\n").into_bytes(),
            format!("GET http://evil.example/auth/callback?state={state} HTTP/1.1\r\n\r\n")
                .into_bytes(),
            b"GET /\xff\xfe%zz?state=\xc3 HTTP/1.1\r\n\r\n".to_vec(),
            b"GET /auth/callback?state=%ff%fe HTTP/1.1\r\n\r\n".to_vec(),
        ];
        let mut open = Vec::new();
        for request in &malformed {
            open.push(send_raw(redirect, request).await);
        }
        // The real callback still gets through, without waiting for the
        // silent client's read to time out.
        answer_code_exchange(mock_ref, &params["nonce"], ALL_SCOPES).await;
        return_to(redirect, &real_callback(state)).await
    })
    .await;

    assert!(
        matches!(outcome, Ok(SignInOutcome::SignedIn { .. })),
        "{outcome:?}"
    );
    assert_eq!(page, (200, SUCCESS_PAGE.to_owned()));
    // Well under the listener's 5-second read timeout for one connection.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    let forms = mock.token_forms().await;
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["code"], "the-code");
}

#[tokio::test]
async fn a_registration_without_an_issued_client_id_is_incomplete() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();

    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        return_to(
            &params["redirect_uri"],
            &[("code", "c"), ("state", &params["state"])],
        )
        .await
    })
    .await;

    assert!(
        matches!(outcome, Err(SignInError::RegistrationIncomplete)),
        "{outcome:?}"
    );
    assert!(mock.token_forms().await.is_empty());
}

#[tokio::test]
async fn a_registration_that_returns_the_dynamic_client_id_is_incomplete() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();

    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        return_to(
            &params["redirect_uri"],
            &[
                ("code", "c"),
                ("state", &params["state"]),
                ("client_id", "dynamic_agent_client"),
            ],
        )
        .await
    })
    .await;

    assert!(
        matches!(outcome, Err(SignInError::RegistrationIncomplete)),
        "{outcome:?}"
    );
    assert!(mock.token_forms().await.is_empty());
}

#[tokio::test]
async fn a_refused_code_is_reported_as_invalid_grant() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    mock.on_code_exchange(ResponseTemplate::new(400).set_body_json(json!({
        "error": "invalid_grant", "error_description": "code expired"
    })))
    .await;

    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        return_to(
            &params["redirect_uri"],
            &[
                ("code", "c"),
                ("state", &params["state"]),
                ("client_id", ISSUED_CLIENT_ID),
            ],
        )
        .await
    })
    .await;

    assert!(
        matches!(outcome, Err(SignInError::InvalidGrant)),
        "{outcome:?}"
    );
    assert!(!store.credentials_path().exists());
}

/// A change made to an ID token's claims before it is signed.
type ClaimChange = Box<dyn FnOnce(&mut Value) + Send>;

/// Signs in with an ID token whose claims `tamper` changed.
async fn sign_in_with_id_token(
    tamper: impl FnOnce(&mut Value) + Send + 'static,
    break_signature: bool,
) -> (
    Result<SignInOutcome, SignInError>,
    CredentialStore,
    tempfile::TempDir,
) {
    let mock = MockSignIn::start().await;
    let (dir, store) = new_store();
    let issuer = mock.issuer();
    let server = &mock.server;
    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        let mut claims = id_claims(&issuer, ISSUED_CLIENT_ID, &params["nonce"]);
        tamper(&mut claims);
        let mut id_token = sign(&claims);
        if break_signature {
            // Re-sign other claims' bytes: swap in another token's signature.
            let other = sign(&id_claims(&issuer, "someone-else", "x"));
            let signature = other.rsplit('.').next().unwrap();
            let head: Vec<&str> = id_token.rsplitn(2, '.').collect();
            id_token = format!("{}.{signature}", head[1]);
        }
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(token_response(&id_token, "a", "r", ALL_SCOPES)),
            )
            .mount(server)
            .await;
        return_to(
            &params["redirect_uri"],
            &[
                ("code", "c"),
                ("state", &params["state"]),
                ("client_id", ISSUED_CLIENT_ID),
            ],
        )
        .await
    })
    .await;
    (outcome, store, dir)
}

#[tokio::test]
async fn an_id_token_that_fails_validation_saves_nothing() {
    let cases: Vec<(&str, ClaimChange, bool)> = vec![
        (
            "wrong nonce",
            Box::new(|c| c["nonce"] = json!("other")),
            false,
        ),
        (
            "missing nonce",
            Box::new(|c| {
                c.as_object_mut().unwrap().remove("nonce");
            }),
            false,
        ),
        (
            "wrong audience",
            Box::new(|c| c["aud"] = json!(["oaiapp_other"])),
            false,
        ),
        (
            "wrong issuer",
            Box::new(|c| c["iss"] = json!("https://evil.example")),
            false,
        ),
        (
            "expired",
            Box::new(|c| {
                c["exp"] = json!(now() - 600);
            }),
            false,
        ),
        ("bad signature", Box::new(|_| {}), true),
        (
            "missing expiry",
            Box::new(|c| {
                c.as_object_mut().unwrap().remove("exp");
            }),
            false,
        ),
        (
            "missing issuer",
            Box::new(|c| {
                c.as_object_mut().unwrap().remove("iss");
            }),
            false,
        ),
        (
            "missing audience",
            Box::new(|c| {
                c.as_object_mut().unwrap().remove("aud");
            }),
            false,
        ),
        ("empty subject", Box::new(|c| c["sub"] = json!("")), false),
    ];
    for (name, tamper, break_signature) in cases {
        let (outcome, store, _dir) = sign_in_with_id_token(tamper, break_signature).await;
        assert!(
            matches!(outcome, Err(SignInError::IdToken(_))),
            "{name}: {outcome:?}"
        );
        assert!(!store.credentials_path().exists(), "{name}");
    }
}

/// Signs in once against `mock`, answering the code exchange with the ID
/// token that `id_token` makes from the attempt's nonce. Returns the
/// outcome and whether a credentials file was written.
async fn sign_in_returning(
    mock: &MockSignIn,
    id_token: impl FnOnce(&str) -> String + Send + 'static,
) -> (Result<SignInOutcome, SignInError>, bool) {
    let (_dir, store) = new_store();
    let server = &mock.server;
    let (outcome, _, _) = sign_in_with(mock, &store, |params| async move {
        let token = id_token(&params["nonce"]);
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(token_response(&token, "a", "r", ALL_SCOPES)),
            )
            .mount(server)
            .await;
        return_to(&params["redirect_uri"], &real_callback(&params["state"])).await
    })
    .await;
    (outcome, store.credentials_path().exists())
}

/// Base64url without padding, as JWTs encode their parts.
fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[tokio::test]
async fn only_the_advertised_signature_algorithm_is_accepted() {
    use jsonwebtoken::{Algorithm, Header};
    let header = |alg, kid: Option<&str>| Header {
        alg,
        kid: kid.map(str::to_owned),
        ..Header::default()
    };
    type MakeToken = Box<dyn FnOnce(&str, &str) -> String + Send>;
    let cases: Vec<(&str, MakeToken)> = vec![
        (
            "HS256 signed with the public key",
            Box::new(move |issuer, nonce| {
                sign_with(
                    &header(Algorithm::HS256, Some(KEY_ID)),
                    &id_claims(issuer, ISSUED_CLIENT_ID, nonce),
                )
            }),
        ),
        (
            "alg none",
            Box::new(|issuer, nonce| {
                let head = json!({ "alg": "none", "typ": "JWT", "kid": KEY_ID });
                let claims = id_claims(issuer, ISSUED_CLIENT_ID, nonce);
                format!(
                    "{}.{}.",
                    b64(head.to_string().as_bytes()),
                    b64(claims.to_string().as_bytes())
                )
            }),
        ),
        (
            // A real RSA signature with the right key, but not with the
            // algorithm OpenAI advertises.
            "RS512",
            Box::new(move |issuer, nonce| {
                sign_with(
                    &header(Algorithm::RS512, Some(KEY_ID)),
                    &id_claims(issuer, ISSUED_CLIENT_ID, nonce),
                )
            }),
        ),
        (
            // The key set holds a single key, so the old code used it.
            "missing key ID",
            Box::new(move |issuer, nonce| {
                sign_with(
                    &header(Algorithm::RS256, None),
                    &id_claims(issuer, ISSUED_CLIENT_ID, nonce),
                )
            }),
        ),
        (
            "unknown key ID",
            Box::new(move |issuer, nonce| {
                sign_with(
                    &header(Algorithm::RS256, Some("another-key")),
                    &id_claims(issuer, ISSUED_CLIENT_ID, nonce),
                )
            }),
        ),
    ];
    for (name, make_token) in cases {
        let mock = MockSignIn::start().await;
        let issuer = mock.issuer();
        let (outcome, stored) =
            sign_in_returning(&mock, move |nonce| make_token(&issuer, nonce)).await;
        assert!(
            matches!(outcome, Err(SignInError::IdToken(_))),
            "{name}: {outcome:?}"
        );
        assert!(!stored, "{name}");
        // A readable algorithm that is not allowed is named as the reason.
        if name.starts_with("HS256") || name == "RS512" {
            assert!(
                outcome
                    .unwrap_err()
                    .to_string()
                    .contains("yular does not accept"),
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn a_broken_or_hostile_key_set_or_discovery_document_stores_nothing() {
    let shared_secret_key_set = json!({ "keys": [{
        "kty": "oct", "kid": KEY_ID, "alg": "HS256",
        "k": b64(TEST_KEY_MODULUS.as_bytes()),
    }] });
    // (case, discovery answer, key set answer, whether the token uses HS256)
    let cases: Vec<(
        &str,
        Option<ResponseTemplate>,
        Option<ResponseTemplate>,
        bool,
    )> = vec![
        (
            "key set unreachable",
            None,
            Some(ResponseTemplate::new(503)),
            false,
        ),
        (
            "key set missing",
            None,
            Some(ResponseTemplate::new(404)),
            false,
        ),
        (
            "key set not JSON",
            None,
            Some(ResponseTemplate::new(200).set_body_string("<html>")),
            false,
        ),
        (
            "key set of the wrong shape",
            None,
            Some(ResponseTemplate::new(200).set_body_json(json!({ "keys": "none" }))),
            false,
        ),
        (
            "empty key set",
            None,
            Some(ResponseTemplate::new(200).set_body_json(json!({ "keys": [] }))),
            false,
        ),
        (
            // The key ID names a shared secret: an RSA-signed token must not
            // be checked with it...
            "shared secret in the key set, RS256 token",
            None,
            Some(ResponseTemplate::new(200).set_body_json(shared_secret_key_set.clone())),
            false,
        ),
        (
            // ...and an HMAC token signed with that secret must not pass.
            "shared secret in the key set, HS256 token",
            None,
            Some(ResponseTemplate::new(200).set_body_json(shared_secret_key_set)),
            true,
        ),
        (
            "discovery unreachable",
            Some(ResponseTemplate::new(500)),
            None,
            false,
        ),
        (
            "discovery not JSON",
            Some(ResponseTemplate::new(200).set_body_string("{")),
            None,
            false,
        ),
        (
            "discovery without a key set",
            Some(ResponseTemplate::new(200).set_body_json(json!({ "issuer": "x" }))),
            None,
            false,
        ),
    ];
    for (name, discovery, keys, hmac) in cases {
        let mock = MockSignIn::start().await;
        if let Some(response) = discovery {
            mock.on_discovery(response).await;
        }
        if let Some(response) = keys {
            mock.on_key_set(response).await;
        }
        let issuer = mock.issuer();
        let (outcome, stored) = sign_in_returning(&mock, move |nonce| {
            let alg = if hmac {
                jsonwebtoken::Algorithm::HS256
            } else {
                jsonwebtoken::Algorithm::RS256
            };
            let header = jsonwebtoken::Header {
                alg,
                kid: Some(KEY_ID.to_owned()),
                ..jsonwebtoken::Header::default()
            };
            sign_with(&header, &id_claims(&issuer, ISSUED_CLIENT_ID, nonce))
        })
        .await;
        assert!(
            matches!(
                outcome,
                Err(SignInError::IdToken(_)
                    | SignInError::Protocol(_)
                    | SignInError::TokenRequest(_))
            ),
            "{name}: {outcome:?}"
        );
        assert!(!stored, "{name}");
    }
}

/// Signs in once, answering the code exchange with `body` as it is.
async fn sign_in_with_token_response(
    body: impl FnOnce(&str, &str) -> Value + Send + 'static,
) -> (Result<SignInOutcome, SignInError>, bool) {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    let issuer = mock.issuer();
    let server = &mock.server;
    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        let id_token = sign(&id_claims(&issuer, ISSUED_CLIENT_ID, &params["nonce"]));
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body(&id_token, &issuer)))
            .mount(server)
            .await;
        return_to(&params["redirect_uri"], &real_callback(&params["state"])).await
    })
    .await;
    (outcome, store.credentials_path().exists())
}

#[tokio::test]
async fn an_absurd_expires_in_is_refused_not_a_panic() {
    let (outcome, stored) = sign_in_with_token_response(|id_token, _| {
        let mut body = token_response(id_token, "a", "r", ALL_SCOPES);
        body["expires_in"] = json!(u64::MAX);
        body
    })
    .await;
    assert!(
        matches!(&outcome, Err(SignInError::Protocol(reason)) if reason.contains("expires_in")),
        "{outcome:?}"
    );
    assert!(!stored);
}

#[tokio::test]
async fn a_token_in_a_wrongly_typed_field_is_not_quoted_in_the_error() {
    let (outcome, stored) = sign_in_with_token_response(|id_token, _| {
        let mut body = token_response(id_token, "a", "r", ALL_SCOPES);
        // A token where a number belongs.
        body["expires_in"] = json!("leaked-token-1");
        body
    })
    .await;
    let error = outcome.unwrap_err();
    assert!(matches!(error, SignInError::Protocol(_)), "{error:?}");
    assert!(!error.to_string().contains("leaked-token-1"), "{error}");
    assert!(!format!("{error:?}").contains("leaked-token-1"));
    assert!(!stored);

    let (outcome, _) = sign_in_with_token_response(|id_token, _| {
        let mut body = token_response(id_token, "a", "r", ALL_SCOPES);
        body["scope"] = json!(["leaked-token-2"]);
        body
    })
    .await;
    let error = outcome.unwrap_err();
    assert!(
        !format!("{error} {error:?}").contains("leaked-token-2"),
        "{error}"
    );
}

#[tokio::test]
async fn signing_in_again_as_another_account_is_rejected() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    successful_sign_in(&mock, &store, ALL_SCOPES)
        .await
        .0
        .unwrap();
    let before = saved(&store);

    let issuer = mock.issuer();
    let server = &mock.server;
    // A new mock with higher priority answers with another account's token.
    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        let mut claims = id_claims(&issuer, ISSUED_CLIENT_ID, &params["nonce"]);
        claims["sub"] = json!("another-user");
        Mock::given(method("POST"))
            .and(path("/api/accounts/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_response(
                &sign(&claims),
                "a2",
                "r2",
                ALL_SCOPES,
            )))
            .with_priority(1)
            .mount(server)
            .await;
        return_to(
            &params["redirect_uri"],
            &[("code", "c"), ("state", &params["state"])],
        )
        .await
    })
    .await;

    assert!(
        matches!(outcome, Err(SignInError::AccountMismatch)),
        "{outcome:?}"
    );
    assert_eq!(saved(&store), before);
}

#[tokio::test]
async fn a_returning_callback_with_another_client_id_is_rejected() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    successful_sign_in(&mock, &store, ALL_SCOPES)
        .await
        .0
        .unwrap();

    let (outcome, _, _) = sign_in_with(&mock, &store, |params| async move {
        return_to(
            &params["redirect_uri"],
            &[
                ("code", "c"),
                ("state", &params["state"]),
                ("client_id", "oaiapp_other"),
            ],
        )
        .await
    })
    .await;

    assert!(
        matches!(outcome, Err(SignInError::ClientIdMismatch)),
        "{outcome:?}"
    );
    assert_eq!(mock.token_forms().await.len(), 1);
}

#[tokio::test]
async fn no_answer_from_the_browser_times_out() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    let attempt = SignInAttempt::start(store, endpoints(&mock)).await.unwrap();
    let outcome = attempt.finish(Duration::from_millis(200), &pages()).await;
    assert!(matches!(outcome, Err(SignInError::TimedOut)), "{outcome:?}");
}

// ----- The discovery document --------------------------------------------------

#[tokio::test]
async fn a_key_set_address_off_the_issuer_is_never_contacted() {
    let mock = MockSignIn::start().await;
    // Another server that would serve perfectly good keys.
    let elsewhere = MockSignIn::start().await;
    let mut document = discovery_document(&mock.issuer());
    document["jwks_uri"] = json!(format!("{}/.well-known/jwks.json", elsewhere.issuer()));
    mock.on_discovery(ResponseTemplate::new(200).set_body_json(document))
        .await;
    let (_dir, store) = new_store();

    let (outcome, _, page) = successful_sign_in(&mock, &store, ALL_SCOPES).await;

    assert!(
        matches!(&outcome, Err(SignInError::Protocol(reason)) if reason.contains("key set address")),
        "{outcome:?}"
    );
    assert_eq!(page, (200, FAILURE_PAGE.to_owned()));
    assert!(!store.credentials_path().exists());
    assert_eq!(elsewhere.request_count().await, 0);
}

#[tokio::test]
async fn a_discovery_document_naming_another_issuer_is_refused() {
    let mock = MockSignIn::start().await;
    // The document, and an ID token that agrees with it, name another
    // issuer. Without the pin, the token's issuer would be checked against
    // the document's and pass.
    let other_issuer = "https://auth.evil.example";
    let mut document = discovery_document(&mock.issuer());
    document["issuer"] = json!(other_issuer);
    mock.on_discovery(ResponseTemplate::new(200).set_body_json(document))
        .await;

    let (outcome, stored) = sign_in_returning(&mock, move |nonce| {
        sign(&id_claims(other_issuer, ISSUED_CLIENT_ID, nonce))
    })
    .await;

    assert!(
        matches!(&outcome, Err(SignInError::Protocol(reason)) if reason.contains("issuer")),
        "{outcome:?}"
    );
    assert!(!stored);
}

#[tokio::test]
async fn a_revocation_endpoint_off_the_issuer_is_never_sent_the_token() {
    let mock = MockSignIn::start().await;
    let elsewhere = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    let mut document = discovery_document(&mock.issuer());
    document["revocation_endpoint"] = json!(format!("{}/oauth/revoke", elsewhere.issuer()));
    mock.on_discovery(ResponseTemplate::new(200).set_body_json(document))
        .await;

    let outcome = sign_out(&store, &endpoints(&mock), false).await.unwrap();

    assert!(
        matches!(
            &outcome,
            SignOutOutcome::SignedOut { revocation_error: Some(reason) }
                if reason.contains("revocation endpoint")
        ),
        "{outcome:?}"
    );
    assert_eq!(elsewhere.request_count().await, 0);
    assert!(mock.forms("/oauth/revoke").await.is_empty());
    // The tokens are removed locally all the same.
    let text = std::fs::read_to_string(store.credentials_path()).unwrap();
    assert!(!text.contains("refresh-old"));
}

// ----- Using the sign-in -----------------------------------------------------

fn write_credentials(store: &CredentialStore, mock: &MockSignIn, saved_at: u64) {
    std::fs::create_dir_all(store.credentials_path().parent().unwrap()).unwrap();
    std::fs::write(
        store.credentials_path(),
        credentials_file(&mock.issuer(), "access-old", "refresh-old", saved_at).to_string(),
    )
    .unwrap();
}

fn session(store: &CredentialStore, mock: &MockSignIn) -> ChatGptSession {
    ChatGptSession::load(store.clone(), endpoints(mock))
        .unwrap()
        .expect("a usable sign-in")
}

fn provider(session: ChatGptSession) -> OpenAiProvider {
    // The base URL applies to API keys only; the sign-in must ignore it.
    OpenAiProvider::with_credentials(OpenAiCredentials::ChatGpt(session))
        .with_base_url("http://127.0.0.1:9")
}

fn model_request() -> Request {
    Request {
        model: "gpt-test".to_owned(),
        system: Some("be brief".to_owned()),
        messages: vec![Message::user_text("hi")],
        tools: vec![ToolSpec {
            name: "read".to_owned(),
            description: "Reads a file.".to_owned(),
            input_schema: json!({ "type": "object" }),
        }],
        max_output_tokens: 1000,
    }
}

fn sse(events: &[Value]) -> ResponseTemplate {
    let body: String = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

fn completed_hello() -> ResponseTemplate {
    sse(&[
        json!({ "type": "response.output_text.delta", "delta": "Hello" }),
        json!({ "type": "response.completed", "response": { "status": "completed",
            "output": [{ "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": "Hello" }] }],
            "usage": { "input_tokens": 5, "output_tokens": 1 } } }),
    ])
}

async fn mount_responses(mock: &MockSignIn, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(response)
        .mount(&mock.server)
        .await;
}

async fn run(provider: &OpenAiProvider) -> Result<Vec<StreamEvent>, ProviderError> {
    let stream = provider.stream(model_request()).await?;
    stream.collect::<Vec<_>>().await.into_iter().collect()
}

#[tokio::test]
async fn requests_follow_the_documented_rules_for_this_route() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    mount_responses(&mock, completed_hello()).await;
    let provider = provider(session(&store, &mock));

    let events = run(&provider).await.unwrap();

    assert!(matches!(events.last(), Some(StreamEvent::Completed(_))));
    assert_eq!(provider.default_model(), "gpt-6.2-sol");
    // A valid access token is used as it is: no refresh.
    assert!(mock.token_forms().await.is_empty());

    let requests = mock.responses_requests().await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(
        request.headers.get("authorization").unwrap(),
        "Bearer access-old"
    );
    assert!(
        request
            .headers
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["instructions"], "be brief");
    assert!(body["input"].is_array());
    for forbidden in [
        "background",
        "conversation",
        "max_output_tokens",
        "max_tool_calls",
        "metadata",
        "moderation",
        "multi_agent",
        "prompt",
        "prompt_cache_retention",
        "safety_identifier",
        "temperature",
        "top_logprobs",
        "top_p",
        "truncation",
        "user",
        "previous_response_id",
    ] {
        assert!(body.get(forbidden).is_none(), "{forbidden} in {body:#}");
    }
    assert!(
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["role"] != "system")
    );
    assert_eq!(body["tools"][0]["type"], "namespace");
    assert_eq!(body["tools"][0]["tools"][0]["name"], "read");
}

#[tokio::test]
async fn tool_statuses_and_assistant_message_items_follow_the_api_key_rules() {
    // The route has no error flag either, and replays an assistant message
    // item the same way; only the namespace on function calls differs.
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    let answer = json!({ "id": "msg_9", "type": "message", "role": "assistant",
        "status": "completed", "phase": "commentary",
        "content": [{ "type": "output_text", "text": "Reading.", "annotations": [] }] });
    let call = json!({ "id": "fc_1", "type": "function_call", "status": "completed",
        "call_id": "call_1", "name": "read", "namespace": "yular", "arguments": "{}" });
    mount_responses(
        &mock,
        sse(&[
            json!({ "type": "response.output_text.delta", "delta": "Reading." }),
            json!({ "type": "response.completed", "response": { "status": "completed",
                "output": [answer, call], "usage": { "input_tokens": 5, "output_tokens": 1 } } }),
        ]),
    )
    .await;
    let provider = provider(session(&store, &mock));

    let mut request = model_request();
    let stream = provider.stream(request.clone()).await.unwrap();
    let events: Vec<StreamEvent> = stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    let Some(StreamEvent::Completed(completion)) = events.last() else {
        panic!("{events:?}");
    };

    request.messages.push(completion.message.clone());
    request.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult(ToolResult {
            tool_use_id: "call_1".to_owned(),
            content: "The user said no.".to_owned(),
            status: ToolStatus::Denied,
        })],
    });
    let stream = provider.stream(request).await.unwrap();
    stream.collect::<Vec<_>>().await;

    let requests = mock.responses_requests().await;
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        body["input"][1],
        json!({ "type": "message", "role": "assistant", "id": "msg_9",
                "status": "completed", "phase": "commentary",
                "content": [{ "type": "output_text", "text": "Reading.", "annotations": [] }] })
    );
    assert_eq!(body["input"][2]["namespace"], "yular");
    assert_eq!(
        body["input"][3],
        json!({ "type": "function_call_output", "call_id": "call_1",
                "output": "[tool call denied]\nThe user said no." })
    );
}

#[tokio::test]
async fn an_expired_access_token_is_refreshed_and_saved_first() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    mock.on_refresh(ResponseTemplate::new(200).set_body_json(json!({
        "access_token": "access-new", "refresh_token": "refresh-new",
        "token_type": "Bearer", "expires_in": 3600, "scope": ALL_SCOPES,
    })))
    .await;
    mount_responses(&mock, completed_hello()).await;
    let provider = provider(session(&store, &mock));

    run(&provider).await.unwrap();

    let forms = mock.token_forms().await;
    assert_eq!(forms.len(), 1);
    let mut keys: Vec<&str> = forms[0].keys().map(String::as_str).collect();
    keys.sort_unstable();
    // No `scope`, so the grant stays as it is.
    assert_eq!(
        keys,
        ["client_id", "grant_type", "refresh_token", "resource"]
    );
    assert_eq!(forms[0]["grant_type"], "refresh_token");
    assert_eq!(forms[0]["client_id"], ISSUED_CLIENT_ID);
    assert_eq!(forms[0]["refresh_token"], "refresh-old");
    assert_eq!(forms[0]["resource"], "https://api.openai.com/v1");

    let requests = mock.responses_requests().await;
    assert_eq!(
        requests[0].headers.get("authorization").unwrap(),
        "Bearer access-new"
    );
    let tokens = &saved(&store)["openai_chatgpt"]["tokens"];
    assert_eq!(tokens["access_token"], "access-new");
    assert_eq!(tokens["refresh_token"], "refresh-new");
    assert!(tokens["saved_at"].as_u64().unwrap() + 5 >= now());

    // The next request uses the saved token without refreshing again.
    run(&provider).await.unwrap();
    assert_eq!(mock.token_forms().await.len(), 1);
}

#[tokio::test]
async fn a_refresh_token_that_no_longer_works_clears_the_tokens() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    mock.on_refresh(ResponseTemplate::new(400).set_body_json(json!({
        "error": "invalid_grant", "error_description": "refresh token expired"
    })))
    .await;
    mount_responses(&mock, completed_hello()).await;
    let provider = provider(session(&store, &mock));

    let error = run(&provider).await.unwrap_err();

    assert!(
        matches!(&error, ProviderError::Auth(message) if message.contains("invalid_grant")),
        "{error:?}"
    );
    assert!(!format!("{error:?}").contains("refresh-old"));
    assert!(mock.responses_requests().await.is_empty());
    let record = &saved(&store)["openai_chatgpt"];
    assert!(
        record.get("tokens").is_none_or(Value::is_null),
        "{record:#}"
    );
    // The registration stays for the next sign-in.
    assert_eq!(record["client_id"], ISSUED_CLIENT_ID);
    assert_eq!(
        store.summary().unwrap().unwrap().state,
        SignInState::SignedOut
    );
}

#[tokio::test]
async fn a_temporary_refresh_failure_keeps_the_credentials() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    mock.on_refresh(ResponseTemplate::new(503)).await;
    let provider = provider(session(&store, &mock));

    let error = run(&provider).await.unwrap_err();

    assert!(matches!(error, ProviderError::Overloaded(_)), "{error:?}");
    assert_eq!(
        saved(&store)["openai_chatgpt"]["tokens"]["refresh_token"],
        "refresh-old"
    );
}

#[tokio::test]
async fn a_refresh_with_an_absurd_or_wrongly_typed_answer_keeps_the_old_tokens() {
    for (expires_in, secret) in [
        (json!(u64::MAX), None),
        (json!("leaked-access-token"), Some("leaked-access-token")),
    ] {
        let mock = MockSignIn::start().await;
        let (_dir, store) = new_store();
        write_credentials(&store, &mock, now() - 7200);
        mock.on_refresh(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-new", "refresh_token": "refresh-new",
            "token_type": "Bearer", "expires_in": expires_in, "scope": ALL_SCOPES,
        })))
        .await;
        mount_responses(&mock, completed_hello()).await;
        let provider = provider(session(&store, &mock));

        let error = run(&provider).await.unwrap_err();

        assert!(matches!(error, ProviderError::Protocol(_)), "{error:?}");
        if let Some(secret) = secret {
            assert!(!format!("{error} {error:?}").contains(secret), "{error}");
        }
        assert!(mock.responses_requests().await.is_empty());
        assert_eq!(
            saved(&store)["openai_chatgpt"]["tokens"]["refresh_token"],
            "refresh-old"
        );
    }
}

#[tokio::test]
async fn a_running_session_does_not_refresh_another_accounts_sign_in() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    let provider = provider(session(&store, &mock));
    // Meanwhile, another terminal signed in to another account.
    let mut other = credentials_file(
        &mock.issuer(),
        "access-other",
        "refresh-other",
        now() - 7200,
    );
    other["openai_chatgpt"]["subject"] = json!("another-user");
    std::fs::write(store.credentials_path(), other.to_string()).unwrap();
    mock.on_refresh(refreshed()).await;
    mount_responses(&mock, completed_hello()).await;

    let error = run(&provider).await.unwrap_err();

    assert!(matches!(error, ProviderError::Auth(_)), "{error:?}");
    assert!(mock.token_forms().await.is_empty());
    assert!(mock.responses_requests().await.is_empty());
    // The other account's sign-in is left as it was.
    assert_eq!(saved(&store), other);
}

#[tokio::test]
async fn a_sign_in_that_lost_the_plan_permission_is_not_used() {
    // Lost in another process (found when the file is read again before a
    // refresh), or lost in this process's own refresh.
    for in_refresh in [false, true] {
        let mock = MockSignIn::start().await;
        let (_dir, store) = new_store();
        write_credentials(&store, &mock, now() - 7200);
        let provider = provider(session(&store, &mock));
        if in_refresh {
            mock.on_refresh(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "access-new", "refresh_token": "refresh-new",
                "token_type": "Bearer", "expires_in": 3600, "scope": IDENTITY_SCOPES,
            })))
            .await;
        } else {
            let mut file =
                credentials_file(&mock.issuer(), "access-mid", "refresh-mid", now() - 7200);
            file["openai_chatgpt"]["tokens"]["scopes"] = json!(["openid", "email"]);
            std::fs::write(store.credentials_path(), file.to_string()).unwrap();
            mock.on_refresh(refreshed()).await;
        }
        mount_responses(&mock, completed_hello()).await;

        let error = run(&provider).await.unwrap_err();

        assert!(
            matches!(&error, ProviderError::Auth(m) if m.contains("ChatGPT plan")),
            "in refresh: {in_refresh}: {error:?}"
        );
        assert!(mock.responses_requests().await.is_empty(), "{in_refresh}");
        assert_eq!(mock.token_forms().await.len(), usize::from(in_refresh));
    }
}

/// A refresh that succeeds with `access-new` and `refresh-new`.
fn refreshed() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "access_token": "access-new", "refresh_token": "refresh-new",
        "token_type": "Bearer", "expires_in": 3600, "scope": ALL_SCOPES,
    }))
}

#[tokio::test]
async fn a_sign_out_in_another_process_is_not_undone_by_a_running_session() {
    for forget in [false, true] {
        let mock = MockSignIn::start().await;
        let (_dir, store) = new_store();
        write_credentials(&store, &mock, now() - 7200);
        mock.on_refresh(refreshed()).await;
        mount_responses(&mock, completed_hello()).await;
        // A long-running yular loaded the sign-in, then the user signed out
        // from another terminal.
        let provider = provider(session(&store, &mock));
        sign_out(&store, &endpoints(&mock), forget).await.unwrap();

        let error = run(&provider).await.unwrap_err();

        assert!(matches!(error, ProviderError::Auth(_)), "{error:?}");
        assert!(mock.token_forms().await.is_empty(), "forget: {forget}");
        assert!(mock.responses_requests().await.is_empty());
        if forget {
            assert!(!store.credentials_path().exists());
        } else {
            let record = &saved(&store)["openai_chatgpt"];
            assert!(record["tokens"].is_null(), "{record:#}");
        }
    }
}

#[tokio::test]
async fn a_refresh_token_rotated_by_another_process_is_the_one_used() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    let provider = provider(session(&store, &mock));
    // Another yular process refreshed since (rotating the refresh token),
    // and that access token has expired too by now.
    std::fs::write(
        store.credentials_path(),
        credentials_file(&mock.issuer(), "access-mid", "refresh-mid", now() - 3500).to_string(),
    )
    .unwrap();
    // The server refuses the replaced refresh token as reused, which would
    // end the sign-in.
    mock.on_refresh(ResponseTemplate::new(400).set_body_json(json!({
        "error": "refresh_token_reused"
    })))
    .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .and(wiremock::matchers::body_string_contains(
            "refresh_token=refresh-mid",
        ))
        .respond_with(refreshed())
        .with_priority(1)
        .mount(&mock.server)
        .await;
    mount_responses(&mock, completed_hello()).await;

    run(&provider).await.unwrap();

    let forms = mock.token_forms().await;
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["refresh_token"], "refresh-mid");
    assert_eq!(
        saved(&store)["openai_chatgpt"]["tokens"]["refresh_token"],
        "refresh-new"
    );
}

#[tokio::test]
async fn a_sign_out_waits_for_a_refresh_in_progress_and_revokes_its_result() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    mock.on_refresh(refreshed().set_delay(Duration::from_millis(1500)))
        .await;
    mount_responses(&mock, completed_hello()).await;
    let provider = provider(session(&store, &mock));

    // The refresh starts first and holds the lock while it waits.
    let running = tokio::spawn(async move { run(&provider).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    sign_out(&store, &endpoints(&mock), false).await.unwrap();
    running.await.unwrap().unwrap();

    // The refresh token revoked is the one the refresh received, and the
    // refreshed tokens did not survive the sign-out.
    let forms = mock.forms("/oauth/revoke").await;
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["token"], "refresh-new");
    let record = &saved(&store)["openai_chatgpt"];
    assert!(record["tokens"].is_null(), "{record:#}");
}

#[tokio::test]
async fn a_refresh_that_hangs_fails_instead_of_holding_the_lock() {
    let mock = MockSignIn::start().await;
    let (dir, store) = new_store();
    write_credentials(&store, &mock, now() - 7200);
    mock.on_refresh(refreshed().set_delay(Duration::from_secs(300)))
        .await;
    let provider = provider(session(&store, &mock));

    let outcome = tokio::time::timeout(Duration::from_secs(60), run(&provider))
        .await
        .expect("the refresh is given up within a minute");

    assert!(
        matches!(outcome, Err(ProviderError::Network(_))),
        "{outcome:?}"
    );
    // The lock was released and the old tokens kept.
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("yular"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        !leftovers
            .iter()
            .any(|name| name.to_string_lossy().ends_with(".lock")),
        "{leftovers:?}"
    );
    assert_eq!(
        saved(&store)["openai_chatgpt"]["tokens"]["refresh_token"],
        "refresh-old"
    );
}

#[tokio::test]
async fn a_responses_endpoint_that_stays_silent_fails_with_a_network_error() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    mount_responses(&mock, completed_hello().set_delay(Duration::from_secs(300))).await;
    let provider = provider(session(&store, &mock)).with_timeouts(Timeouts {
        connect: Duration::from_secs(5),
        idle: Duration::from_millis(500),
    });

    let outcome = tokio::time::timeout(Duration::from_secs(30), run(&provider))
        .await
        .expect("the client gives up on a silent server by itself");

    match outcome {
        Err(ProviderError::Network(message)) => assert!(
            message.contains("no data from the provider for 0.5 seconds"),
            "{message}"
        ),
        other => panic!("expected an idle-timeout network error, got {other:?}"),
    }
}

#[tokio::test]
async fn usage_limits_are_reported_as_rate_limits() {
    // Before the stream starts, as an HTTP error with the documented code.
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    mount_responses(
        &mock,
        ResponseTemplate::new(429)
            .insert_header("x-request-id", "req_abc")
            .set_body_json(json!({ "error": {
                "message": "Usage limit reached.", "type": "usage_limit",
                "code": "subscription_sharing_usage_limit_exceeded" } })),
    )
    .await;
    let error = run(&provider(session(&store, &mock))).await.unwrap_err();
    let ProviderError::RateLimited { message, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(message.contains("subscription_sharing_usage_limit_exceeded"));
    assert!(message.contains("req_abc"));
    assert!(!message.contains("access-old"));

    // After the stream started, as `response.failed`.
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    mount_responses(
        &mock,
        sse(&[
            json!({ "type": "response.failed", "response": { "status": "failed",
            "error": { "code": "subscription_sharing_usage_limit_exceeded",
                       "message": "Usage limit reached." } } }),
        ]),
    )
    .await;
    let error = run(&provider(session(&store, &mock))).await.unwrap_err();
    assert!(
        matches!(error, ProviderError::RateLimited { .. }),
        "{error:?}"
    );
}

// ----- Signing out -----------------------------------------------------------

#[tokio::test]
async fn signing_out_revokes_the_refresh_token_and_removes_the_tokens() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    let host_id = store_host_id(&store);

    let outcome = sign_out(&store, &endpoints(&mock), false).await.unwrap();

    assert_eq!(
        outcome,
        SignOutOutcome::SignedOut {
            revocation_error: None
        }
    );
    let forms = mock.forms("/oauth/revoke").await;
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["token"], "refresh-old");
    assert_eq!(forms[0]["token_type_hint"], "refresh_token");
    assert_eq!(forms[0]["client_id"], ISSUED_CLIENT_ID);
    let text = std::fs::read_to_string(store.credentials_path()).unwrap();
    assert!(!text.contains("access-old") && !text.contains("refresh-old"));
    assert!(text.contains(ISSUED_CLIENT_ID));
    assert_eq!(store_host_id(&store), host_id);
    assert_eq!(
        sign_out(&store, &endpoints(&mock), false).await.unwrap(),
        SignOutOutcome::NotSignedIn
    );
}

#[tokio::test]
async fn forgetting_deletes_the_credentials_file_but_not_the_host_id() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    let host_id = store_host_id(&store);

    sign_out(&store, &endpoints(&mock), true).await.unwrap();

    assert!(!store.credentials_path().exists());
    assert_eq!(store_host_id(&store), host_id);
}

#[tokio::test]
async fn an_unconfirmed_revocation_still_removes_the_tokens() {
    let mock = MockSignIn::start().await;
    let (_dir, store) = new_store();
    write_credentials(&store, &mock, now());
    mock.on_revoke(ResponseTemplate::new(400)).await;

    let outcome = sign_out(&store, &endpoints(&mock), false).await.unwrap();

    assert!(
        matches!(
            &outcome,
            SignOutOutcome::SignedOut { revocation_error: Some(reason) } if reason == "http_400"
        ),
        "{outcome:?}"
    );
    let text = std::fs::read_to_string(store.credentials_path()).unwrap();
    assert!(!text.contains("refresh-old"));
}

/// Creates (or reads) the host ID through a sign-in attempt's first step.
fn store_host_id(store: &CredentialStore) -> String {
    if !store.host_id_path().exists() {
        std::fs::create_dir_all(store.host_id_path().parent().unwrap()).unwrap();
        std::fs::write(
            store.host_id_path(),
            "urn:uuid:00000000-0000-4000-8000-000000000000\n",
        )
        .unwrap();
    }
    std::fs::read_to_string(store.host_id_path()).unwrap()
}

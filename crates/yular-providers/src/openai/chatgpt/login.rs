//! Signing in and out.
//!
//! A sign-in has two halves, so that the caller can show the URL and open the
//! browser in between:
//!
//! 1. [`SignInAttempt::start`] prepares everything (host ID, loopback
//!    listener, fresh `state`, `nonce` and PKCE values) and builds the
//!    authorization URL.
//! 2. [`SignInAttempt::finish`] waits for the browser to come back to the
//!    listener, exchanges the code for tokens, validates the ID token and
//!    the granted permission, and saves the result.
//!
//! The steps follow
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in>.

use std::fmt;
use std::time::Duration;

use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use super::id_token;
use super::oauth::{self, AuthorizationRequest, OAuthError};
use super::random;
use super::store::{CredentialStore, Secret, SignInRecord, StoreError, Tokens, now_unix};
use super::{AGENT_NAME, DEFAULT_ACCESS_TOKEN_LIFETIME, DYNAMIC_CLIENT_ID, Endpoints};

/// The path of the loopback callback. The docs use `/auth/callback` in their
/// examples and say the path must never change between sign-ins.
const CALLBACK_PATH: &str = "/auth/callback";

/// How long one connection to the listener may take to send its request.
/// Keeps a stray connection that sends nothing from blocking the real one.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest request head the listener reads. The callback's query string
/// is a few hundred bytes; this leaves plenty of room.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// How many connections the listener reads from at the same time. Each one
/// is read in its own task, so that a slow or silent client cannot hold up
/// the browser; the limit keeps a flood of connections from using up the
/// process's file handles.
const MAX_PENDING_CONNECTIONS: usize = 32;

/// The error for a token response whose `expires_in` cannot be turned into
/// a time.
pub(crate) const EXPIRY_OUT_OF_RANGE: &str = "the token response's expires_in is out of range";

/// How many times signing out tries to reach the revocation endpoint when
/// the network or the server fails, and how long it waits in between.
const REVOKE_ATTEMPTS: u32 = 3;
const REVOKE_BACKOFF: Duration = Duration::from_millis(500);

/// The plain-text pages the browser shows after coming back to yular.
///
/// They are passed in by the caller so that all user-facing text lives in
/// one place (the command line's `text` module).
#[derive(Debug, Clone)]
pub struct BrowserPages {
    /// Shown when the sign-in succeeded.
    pub success: String,
    /// Shown when it did not; the terminal says why.
    pub failure: String,
    /// Shown for a request to the callback address that does not carry
    /// this attempt's `state`. Such a request is ignored, and the sign-in
    /// keeps waiting for the real one.
    pub wrong_attempt: String,
}

/// How a sign-in ended, when it did not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInOutcome {
    /// Signed in, with permission to use the ChatGPT plan.
    SignedIn {
        /// The account's email address, if known.
        email: Option<String>,
        /// Whether this was the first sign-in from yular for this account,
        /// which is when the docs ask to explain that the ChatGPT plan is now
        /// in use.
        first_time: bool,
    },
    /// Signed in, but the user did not allow yular to use their ChatGPT
    /// plan. The sign-in is kept, but it cannot be used for model requests.
    PlanUsageNotGranted {
        /// The account's email address, if known.
        email: Option<String>,
    },
}

/// Why a sign-in failed.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// The credentials or host ID file could not be used.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The local listener for the browser's return could not be started.
    #[error("could not listen for the browser on 127.0.0.1: {0}")]
    Listener(String),
    /// No answer came back from the browser in time.
    #[error("the sign-in timed out")]
    TimedOut,
    /// The user declined in the browser.
    #[error("the sign-in was declined")]
    Denied,
    /// OpenAI reported another error in the browser.
    #[error("OpenAI reported an error: {0}")]
    Authorization(String),
    /// The answer had no authorization code.
    #[error("the browser returned no authorization code")]
    MissingCode,
    /// A first registration came back without the issued client ID.
    #[error("the registration did not complete: no client ID was issued")]
    RegistrationIncomplete,
    /// A returning sign-in came back with a different client ID than the one
    /// saved for the account.
    #[error("the sign-in returned a different client ID than the one registered")]
    ClientIdMismatch,
    /// The authorization code was refused, typically because it expired.
    #[error("the authorization code was not accepted (invalid_grant)")]
    InvalidGrant,
    /// The token endpoint refused the exchange for another reason.
    #[error("the token request was refused: {0}")]
    TokenRequest(String),
    /// OpenAI could not be reached.
    #[error("could not reach OpenAI: {0}")]
    Network(String),
    /// OpenAI's answer did not have the expected shape.
    #[error("unexpected answer from OpenAI: {0}")]
    Protocol(String),
    /// The ID token did not pass validation.
    #[error("the ID token failed validation: {0}")]
    IdToken(String),
    /// The browser signed in to a different account than the one yular is
    /// registered for.
    #[error("the browser signed in to a different ChatGPT account than the registered one")]
    AccountMismatch,
}

impl From<OAuthError> for SignInError {
    fn from(error: OAuthError) -> Self {
        match error {
            OAuthError::Rejected { ref code, .. } if code == "invalid_grant" => {
                SignInError::InvalidGrant
            }
            OAuthError::Rejected { .. } => SignInError::TokenRequest(error.describe()),
            OAuthError::Network(message) => SignInError::Network(message),
            OAuthError::Protocol(message) => SignInError::Protocol(message),
        }
    }
}

/// A sign-in that has been prepared and waits for the browser.
pub struct SignInAttempt {
    store: CredentialStore,
    endpoints: Endpoints,
    client: reqwest::Client,
    listener: TcpListener,
    redirect_uri: String,
    url: String,
    state: String,
    nonce: String,
    code_verifier: Secret,
    /// The saved registration being signed in again, or `None` for a first
    /// registration.
    existing: Option<SignInRecord>,
}

impl fmt::Debug for SignInAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInAttempt")
            .field("redirect_uri", &self.redirect_uri)
            .field("returning", &self.existing.is_some())
            .finish_non_exhaustive()
    }
}

impl SignInAttempt {
    /// Prepares a sign-in: steps 1 and 2 of the docs, up to (not including)
    /// opening the browser.
    pub async fn start(store: CredentialStore, endpoints: Endpoints) -> Result<Self, SignInError> {
        // Step 1: the host ID must exist before the first sign-in.
        let host_id = store.host_id()?;
        let existing = store.load()?;

        // Step 2: listener first, then fresh random values for this attempt.
        // Port 0 lets the system pick a free port; the docs allow any port,
        // as long as scheme, host and path stay the same.
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| SignInError::Listener(err.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|err| SignInError::Listener(err.to_string()))?
            .port();
        // `127.0.0.1`, never `localhost`, as the docs insist.
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let random_error = |err: std::io::Error| SignInError::Listener(err.to_string());
        let state = random::url_safe_token().map_err(random_error)?;
        let nonce = random::url_safe_token().map_err(random_error)?;
        let code_verifier = Secret::new(random::url_safe_token().map_err(random_error)?);
        let code_challenge = random::pkce_challenge(code_verifier.expose());

        let (client_id, agent_name_hint, login_hint, prompt_consent) = match &existing {
            // A first registration: the dynamic registration entry point,
            // with yular's name.
            None => (DYNAMIC_CLIENT_ID, Some(AGENT_NAME), None, false),
            // Signing in again: the issued client ID, no name, and the saved
            // email as a hint. `id_token_hint` is left out on purpose: the URL
            // is printed in the terminal, and the docs ask to keep URLs that
            // carry the ID token out of logs.
            Some(record) => {
                // If the user earlier declined the ChatGPT plan permission,
                // ask for consent again so they get the chance to grant it.
                let declined_before = record
                    .tokens
                    .as_ref()
                    .is_some_and(|tokens| !tokens.grants_plan_usage());
                (
                    record.client_id.as_str(),
                    None,
                    record.email.as_deref(),
                    declined_before,
                )
            }
        };
        let url = oauth::authorization_url(
            &endpoints,
            &AuthorizationRequest {
                client_id,
                redirect_uri: &redirect_uri,
                state: &state,
                nonce: &nonce,
                code_challenge: &code_challenge,
                host_id: &host_id,
                agent_name_hint,
                login_hint,
                prompt_consent,
            },
        )
        .to_string();

        Ok(Self {
            store,
            endpoints,
            client: oauth::http_client(),
            listener,
            redirect_uri,
            url,
            state,
            nonce,
            code_verifier,
            existing,
        })
    }

    /// The URL to open in the browser.
    pub fn authorization_url(&self) -> &str {
        &self.url
    }

    /// Waits for the browser (at most `timeout`) and completes the sign-in:
    /// steps 3 to 5 of the docs. The browser is shown one of `pages`.
    pub async fn finish(
        self,
        timeout: Duration,
        pages: &BrowserPages,
    ) -> Result<SignInOutcome, SignInError> {
        let (mut connection, query) = tokio::time::timeout(
            timeout,
            wait_for_callback(&self.listener, &self.state, pages),
        )
        .await
        .map_err(|_| SignInError::TimedOut)??;
        let result = self.complete(&query).await;
        let page = if result.is_ok() {
            &pages.success
        } else {
            &pages.failure
        };
        // The browser only shows a courtesy page; if it went away, the
        // sign-in's result is still what counts.
        let _ = respond(&mut connection, "200 OK", page).await;
        result
    }

    /// Steps 3 to 5, once the browser has come back with `query`, whose
    /// `state` the listener has already checked.
    async fn complete(&self, query: &[(String, String)]) -> Result<SignInOutcome, SignInError> {
        let param = |name: &str| {
            query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };

        // Step 3: `state` was checked first, by `wait_for_callback`; then
        // OAuth errors.
        if let Some(error) = param("error") {
            if error == "access_denied" {
                return Err(SignInError::Denied);
            }
            let detail = match param("error_description") {
                Some(description) => format!("{error}: {description}"),
                None => error.to_owned(),
            };
            return Err(SignInError::Authorization(detail));
        }
        let code = param("code").ok_or(SignInError::MissingCode)?;

        // The client ID for the exchange: the one issued in this callback for
        // a first registration, the saved one otherwise.
        let returned_client_id = param("client_id").filter(|id| !id.is_empty());
        let client_id = match &self.existing {
            None => match returned_client_id {
                Some(id) if id != DYNAMIC_CLIENT_ID => id.to_owned(),
                _ => return Err(SignInError::RegistrationIncomplete),
            },
            Some(record) => {
                if returned_client_id.is_some_and(|id| id != record.client_id) {
                    return Err(SignInError::ClientIdMismatch);
                }
                record.client_id.clone()
            }
        };

        let response = oauth::exchange_code(
            &self.client,
            &self.endpoints,
            &client_id,
            code,
            &self.code_verifier,
            &self.redirect_uri,
        )
        .await?;
        let saved_at = now_unix();

        // Step 4: validate the ID token before trusting anything in it.
        let id_token = response.id_token.clone().ok_or_else(|| {
            SignInError::Protocol("the token response has no ID token".to_owned())
        })?;
        let discovery = oauth::discover(&self.client, &self.endpoints).await?;
        let identity =
            id_token::verify(&self.client, &discovery, &id_token, &client_id, &self.nonce)
                .await
                .map_err(SignInError::IdToken)?;
        if let Some(record) = &self.existing {
            if record.subject != identity.subject {
                return Err(SignInError::AccountMismatch);
            }
        }

        // The granted scopes come from the token response, as the docs say.
        let tokens = Tokens {
            id_token,
            access_token: response.access_token.clone(),
            refresh_token: response.refresh_token.clone(),
            token_type: response
                .token_type
                .clone()
                .unwrap_or_else(|| "Bearer".to_owned()),
            expires_in: response.expires_in.unwrap_or(DEFAULT_ACCESS_TOKEN_LIFETIME),
            scopes: response.scopes().unwrap_or_default(),
            saved_at,
        };
        if !tokens.times_in_range() {
            return Err(SignInError::Protocol(EXPIRY_OUT_OF_RANGE.to_owned()));
        }
        let grants_plan_usage = tokens.grants_plan_usage();
        let email = identity
            .email
            .clone()
            .or_else(|| self.existing.as_ref().and_then(|r| r.email.clone()));

        // Step 5: save. Without the plan permission the sign-in is still
        // kept, marked by its scopes as not usable for model requests, as the
        // docs' "ChatGPT plan use isn't enabled" section asks.
        let record = SignInRecord {
            issuer: discovery.issuer,
            subject: identity.subject,
            email: email.clone(),
            client_id,
            tokens: Some(tokens),
        };
        self.store.save(&record)?;

        if grants_plan_usage {
            // "First time" in the docs' sense: the first sign-in with plan
            // usage enabled. A registration whose last tokens lacked the
            // permission has never used the plan either.
            let used_plan_before = self
                .existing
                .as_ref()
                .is_some_and(|record| record.tokens.as_ref().is_none_or(Tokens::grants_plan_usage));
            Ok(SignInOutcome::SignedIn {
                email,
                first_time: !used_plan_before,
            })
        } else {
            Ok(SignInOutcome::PlanUsageNotGranted { email })
        }
    }
}

/// Accepts connections until one is a request for the callback path with
/// this attempt's `state`, and returns it with its query parameters.
///
/// Anything else is answered and ignored, and the listener keeps waiting:
/// a browser asking for `/favicon.ico` gets a 404, and a callback with
/// another `state` (or none) gets the `wrong_attempt` page. Any local
/// process or web page can send requests to this address, so none of them
/// may end the sign-in; only the overall timeout does. Checking `state`
/// here, before the request counts as the callback, is what step 3 of the
/// docs asks for.
async fn wait_for_callback(
    listener: &TcpListener,
    state: &str,
    pages: &BrowserPages,
) -> Result<(TcpStream, Vec<(String, String)>), SignInError> {
    // Requests are read in separate tasks, so a client that connects and
    // sends nothing cannot keep the real callback waiting. Dropping the set
    // when this function returns stops the tasks still running.
    let mut reading = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if reading.len() < MAX_PENDING_CONNECTIONS => {
                let (connection, _) =
                    accepted.map_err(|err| SignInError::Listener(err.to_string()))?;
                reading.spawn(read_request(connection));
            }
            // `join_next` gives `None` when no read is running; the branch
            // is then skipped and only `accept` is waited for.
            Some(read) = reading.join_next() => {
                // A read that timed out, failed or was not a `GET` (`None`),
                // or a task that panicked (`Err`), is simply dropped.
                let Ok(Some((mut connection, target))) = read else {
                    continue;
                };
                // The target is a path with a query; a base makes it a full
                // URL that `Url` can split into parts and decode.
                let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
                    continue;
                };
                if url.path() != CALLBACK_PATH {
                    let _ = respond(&mut connection, "404 Not Found", "Not found").await;
                    continue;
                }
                let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
                let returned_state = query
                    .iter()
                    .find(|(key, _)| key == "state")
                    .map(|(_, value)| value.as_str());
                if returned_state != Some(state) {
                    let _ = respond(&mut connection, "400 Bad Request", &pages.wrong_attempt).await;
                    continue;
                }
                return Ok((connection, query));
            }
        }
    }
}

/// Reads one connection's request, giving up after [`REQUEST_READ_TIMEOUT`].
/// Returns the connection, to answer on, with the request's target.
async fn read_request(mut connection: TcpStream) -> Option<(TcpStream, String)> {
    let target = tokio::time::timeout(REQUEST_READ_TIMEOUT, request_target(&mut connection))
        .await
        .ok()??;
    Some((connection, target))
}

/// Reads an HTTP request's head and returns the target of a `GET`, such as
/// `/auth/callback?code=...`. Returns `None` for anything else.
///
/// Parsing this much HTTP by hand avoids a web server dependency: the
/// listener only ever needs the first line of one request.
async fn request_target(connection: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = connection.read(&mut chunk).await.ok()?;
        if read == 0 || head.len() > MAX_REQUEST_BYTES {
            break;
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&head);
    let mut parts = head.lines().next()?.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    (method == "GET" && target.starts_with('/')).then(|| target.to_owned())
}

/// Sends a minimal plain-text HTTP response and closes the connection.
async fn respond(connection: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(response.as_bytes()).await?;
    connection.shutdown().await
}

/// How signing out ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignOutOutcome {
    /// There was no stored sign-in with tokens.
    NotSignedIn,
    /// The tokens were removed. `revocation_error` is `None` if OpenAI
    /// confirmed that the renewable session is over; otherwise it says why
    /// that could not be confirmed, and the user can disconnect yular in
    /// their ChatGPT settings.
    SignedOut {
        /// Why the revocation was not confirmed, or `None` if it was.
        revocation_error: Option<String>,
    },
}

/// Signs out: revokes the refresh token, then removes the tokens.
///
/// Follows "Sign out" and "End the renewable session" in
/// <https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions>.
/// The registration (issued client ID and account) is kept, so the next
/// sign-in reuses it instead of registering yular again, unless `forget` is
/// set, in which case the whole credentials file is deleted. The host ID is
/// always kept.
pub async fn sign_out(
    store: &CredentialStore,
    endpoints: &Endpoints,
    forget: bool,
) -> Result<SignOutOutcome, StoreError> {
    // Hold the refresh lock throughout, so that a refresh running in
    // another yular process finishes first. Otherwise this would revoke the
    // refresh token that refresh is replacing, and the refresh would then
    // save fresh, unrevoked tokens after the sign-out.
    let _lock = store.lock().await?;
    let Some(mut record) = store.load()? else {
        return Ok(SignOutOutcome::NotSignedIn);
    };
    let outcome = match record.tokens.take() {
        None => SignOutOutcome::NotSignedIn,
        Some(tokens) => {
            let revocation = match &tokens.refresh_token {
                Some(refresh_token) => {
                    revoke_with_retries(endpoints, &record.client_id, refresh_token).await
                }
                // Without a refresh token there is no renewable session.
                None => Ok(()),
            };
            SignOutOutcome::SignedOut {
                revocation_error: revocation.err(),
            }
        }
    };
    if forget {
        store.delete()?;
    } else {
        store.save(&record)?;
    }
    Ok(outcome)
}

/// Tries to revoke the refresh token, retrying temporary failures with a
/// growing pause, as the docs ask. Returns `Ok` if the revocation was
/// confirmed, or a description of the last failure.
async fn revoke_with_retries(
    endpoints: &Endpoints,
    client_id: &str,
    refresh_token: &Secret,
) -> Result<(), String> {
    let client = oauth::http_client();
    let mut last_error = String::new();
    for attempt in 0..REVOKE_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(REVOKE_BACKOFF * attempt).await;
        }
        let result = async {
            let discovery = oauth::discover(&client, endpoints).await?;
            let endpoint = discovery.revocation_endpoint.ok_or_else(|| {
                OAuthError::Protocol("no revocation endpoint is published".to_owned())
            })?;
            oauth::revoke(&client, &endpoint, client_id, refresh_token).await
        }
        .await;
        match result {
            Ok(()) => return Ok(()),
            Err(error) if error.is_temporary() => last_error = error.describe(),
            Err(error) => return Err(error.describe()),
        }
    }
    Err(last_error)
}

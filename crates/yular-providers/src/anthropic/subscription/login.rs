//! Loopback and pasted-code sign-ins share PKCE, exchange and persistence.
//! omp catalog compat/rules/auth/anthropic.kdl:17-20 uses `/callback`;
//! registry/oauth/callback-server.ts:394-448,533-598 binds both loopback
//! families and falls back from the preferred port only on a collision.

use super::store::{CredentialStore, SignInRecord};
use super::{Endpoints, oauth};
pub use crate::sign_in::callback::BrowserPages;
use crate::sign_in::files::Secret;
use crate::sign_in::files::StoreError;
use crate::sign_in::{
    callback::{LocalhostListeners, respond},
    random,
};
use std::fmt;
use std::time::Duration;

const CALLBACK_PATH: &str = "/callback";
/// omp catalog compat/rules/auth/anthropic.kdl:18 and callback-server.ts:23.
const PREFERRED_PORT: u16 = 54545;
const CALLBACK_HOST: &str = "localhost";
/// Hermes agent/anthropic_credentials.py:44,978-996 uses a pasted code#state.
const PASTE_REDIRECT: &str = "https://console.anthropic.com/oauth/code/callback";
/// Sign-in failures contain no authorization codes, tokens or response bodies.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// Local storage failure.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Cannot prepare or read the loopback listener.
    #[error("could not use the callback listener: {0}")]
    Listener(String),
    /// User did not complete the browser flow in time.
    #[error("the sign-in timed out")]
    TimedOut,
    /// The browser returned an OAuth error.
    #[error("authorization was declined or failed")]
    Denied,
    /// No usable code, or an embedded state from another login.
    #[error("the callback has no code or belongs to another sign-in")]
    WrongAttempt,
    /// Pasted input is malformed or does not carry this attempt's state.
    #[error("expected code#state from this sign-in; the pasted value was not used")]
    InvalidPaste,
    /// Code exchange failure, with safe protocol details only.
    #[error("{0}")]
    TokenRequest(String),
}
/// A successful sign-in; no account identity is inferred from opaque tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInOutcome {
    /// Whether no previous successful sign-in is stored.
    pub first_time: bool,
}
/// A prepared attempt. Debug deliberately omits the URL, state and verifier.
pub struct SignInAttempt {
    store: CredentialStore,
    endpoints: Endpoints,
    listener: Option<LocalhostListeners>,
    redirect: String,
    url: String,
    state: String,
    verifier: Secret,
}
impl fmt::Debug for SignInAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInAttempt").finish_non_exhaustive()
    }
}
impl SignInAttempt {
    /// Binds before opening the browser, and generates independent state/PKCE.
    pub async fn start(store: CredentialStore, endpoints: Endpoints) -> Result<Self, SignInError> {
        let listener = LocalhostListeners::bind(PREFERRED_PORT)
            .await
            .map_err(|e| SignInError::Listener(e.to_string()))?;
        let redirect = format!("http://{CALLBACK_HOST}:{}{CALLBACK_PATH}", listener.port());
        Self::prepare(store, endpoints, Some(listener), redirect)
    }

    /// Prepares Hermes' manual flow without opening a local listener.
    pub fn start_paste(store: CredentialStore, endpoints: Endpoints) -> Result<Self, SignInError> {
        Self::prepare(store, endpoints, None, PASTE_REDIRECT.into())
    }

    fn prepare(
        store: CredentialStore,
        endpoints: Endpoints,
        listener: Option<LocalhostListeners>,
        redirect: String,
    ) -> Result<Self, SignInError> {
        let state = random::url_safe_token().map_err(|e| SignInError::Listener(e.to_string()))?;
        let verifier = Secret::new(
            random::url_safe_token().map_err(|e| SignInError::Listener(e.to_string()))?,
        );
        let url = oauth::authorization_url(
            &endpoints,
            &redirect,
            &state,
            &random::pkce_challenge(verifier.expose()),
        )
        .to_string();
        Ok(Self {
            store,
            endpoints,
            listener,
            redirect,
            url,
            state,
            verifier,
        })
    }
    /// The URL to show and open in the user's browser.
    pub fn authorization_url(&self) -> &str {
        &self.url
    }
    /// Waits for this attempt only, exchanges the code and atomically saves it.
    pub async fn finish(
        self,
        timeout: Duration,
        pages: &BrowserPages,
    ) -> Result<SignInOutcome, SignInError> {
        let listener = self.listener.as_ref().ok_or(SignInError::WrongAttempt)?;
        let (mut connection, query) =
            tokio::time::timeout(timeout, listener.wait(CALLBACK_PATH, &self.state, pages))
                .await
                .map_err(|_| SignInError::TimedOut)?
                .map_err(|e| SignInError::Listener(e.to_string()))?;
        let outcome = self.complete(&query).await;
        let page = if outcome.is_ok() {
            &pages.success
        } else {
            &pages.failure
        };
        let _ = respond(&mut connection, "200 OK", page).await;
        outcome
    }
    /// Checks the pasted code#state before exchanging anything. Neither the
    /// input nor token response bodies are ever part of an error or Debug.
    pub async fn finish_paste(self, pasted: &str) -> Result<SignInOutcome, SignInError> {
        let (code, state) = pasted
            .trim()
            .split_once('#')
            .ok_or(SignInError::InvalidPaste)?;
        if self.listener.is_some()
            || code.is_empty()
            || code.chars().any(char::is_whitespace)
            || state != self.state
        {
            return Err(SignInError::InvalidPaste);
        }
        self.exchange_and_save(code).await
    }

    async fn complete(&self, query: &[(String, String)]) -> Result<SignInOutcome, SignInError> {
        let param = |key: &str| {
            query
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        if param("error").is_some() {
            return Err(SignInError::Denied);
        }
        let code = param("code")
            .filter(|s| !s.is_empty())
            .ok_or(SignInError::WrongAttempt)?;
        // omp oauth-code.ts:209-224 handles servers returning code#state.
        let code = match code.split_once('#') {
            Some((code, state)) if state == self.state && !code.is_empty() => code,
            Some(_) => return Err(SignInError::WrongAttempt),
            None => code,
        };
        self.exchange_and_save(code).await
    }

    async fn exchange_and_save(&self, code: &str) -> Result<SignInOutcome, SignInError> {
        let tokens = oauth::exchange(
            &oauth::http_client(),
            &self.endpoints,
            code,
            &self.state,
            &self.verifier,
            &self.redirect,
        )
        .await
        .map_err(|e| SignInError::TokenRequest(e.to_string()))?;
        let login_id =
            random::url_safe_token().map_err(|e| SignInError::Listener(e.to_string()))?;
        // All writers take the same lock, including login and logout.
        let _lock = self.store.lock().await?;
        // A successful fresh authorization may replace damaged or unreadable
        // credentials. The atomic write still reports actual write failures.
        let first_time = self.store.load().ok().flatten().is_none();
        self.store.save(&SignInRecord {
            version: 1,
            login_id,
            tokens,
        })?;
        Ok(SignInOutcome { first_time })
    }
}
/// Removes only yular's tokens. Neither reference publishes a revocation endpoint.
/// Returns false if there was no saved sign-in; corrupt files can also be removed.
pub async fn sign_out(store: &CredentialStore) -> Result<bool, StoreError> {
    let _lock = store.lock().await?;
    store.delete()
}

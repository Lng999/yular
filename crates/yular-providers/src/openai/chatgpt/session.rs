//! A stored sign-in in use: hands out a valid access token for each model
//! request, refreshing it when it is about to expire.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::Mutex;

use super::oauth::{self, OAuthError};
use super::store::{CredentialStore, Secret, SignInRecord, StoreError, Tokens, now_unix};
use super::{DEFAULT_ACCESS_TOKEN_LIFETIME, Endpoints};
use crate::ProviderError;

/// Access tokens that expire within this many seconds are refreshed before
/// use, so a token cannot run out halfway through a long streamed response.
const REFRESH_MARGIN_SECONDS: u64 = 5 * 60;

/// A ChatGPT sign-in that can be used for model requests.
///
/// Cloning it is cheap, and all clones share the same tokens.
#[derive(Clone)]
pub struct ChatGptSession {
    inner: Arc<Inner>,
}

struct Inner {
    store: CredentialStore,
    endpoints: Endpoints,
    client: reqwest::Client,
    email: Option<String>,
    /// The record as last read or written. The lock makes concurrent
    /// requests within this process wait for one refresh instead of each
    /// starting their own.
    record: Mutex<SignInRecord>,
}

impl fmt::Debug for ChatGptSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatGptSession")
            .field("store", &self.inner.store)
            .field("endpoints", &self.inner.endpoints)
            .finish_non_exhaustive()
    }
}

impl ChatGptSession {
    /// Loads the stored sign-in. Returns `None` unless the user is signed in
    /// and allowed yular to use their ChatGPT plan: the docs forbid using a
    /// sign-in without that permission for model requests.
    pub fn load(store: CredentialStore, endpoints: Endpoints) -> Result<Option<Self>, StoreError> {
        let Some(record) = store.load()? else {
            return Ok(None);
        };
        let usable = record
            .tokens
            .as_ref()
            .is_some_and(Tokens::grants_plan_usage);
        if !usable {
            return Ok(None);
        }
        Ok(Some(Self {
            inner: Arc::new(Inner {
                store,
                endpoints,
                client: oauth::http_client(),
                email: record.email.clone(),
                record: Mutex::new(record),
            }),
        }))
    }

    /// The signed-in account's email address, if known.
    pub fn email(&self) -> Option<&str> {
        self.inner.email.as_deref()
    }

    /// Where requests made with this sign-in go.
    pub(crate) fn endpoints(&self) -> &Endpoints {
        &self.inner.endpoints
    }

    /// A valid access token, refreshed first if it is about to expire.
    ///
    /// A refresh that the server refuses for good clears the stored tokens
    /// (as the docs ask) and fails with [`ProviderError::Auth`], which the
    /// command line turns into "sign in again".
    pub(crate) async fn access_token(&self) -> Result<Secret, ProviderError> {
        let mut record = self.inner.record.lock().await;
        // A copy, because `record` may be replaced below.
        let tokens = current_tokens(&record)?.clone();
        if !needs_refresh(&tokens) {
            return Ok(tokens.access_token.clone());
        }

        // Another yular process may be refreshing the same tokens; wait for
        // it. While the lock is held, the file is the truth, not the copy
        // this process read at startup: since then another process may have
        // refreshed (which rotates the refresh token, so the old one would be
        // refused as reused), signed out, or signed in to another account.
        let _lock = self.inner.store.lock().await.map_err(store_failure)?;
        match self.inner.store.load().map_err(store_failure)? {
            Some(saved)
                if saved.client_id == record.client_id && saved.subject == record.subject =>
            {
                *record = saved;
            }
            // Signed out with `--forget`, or replaced by another account's
            // sign-in: this process must not bring its old tokens back.
            _ => record.tokens = None,
        }
        // Signed out elsewhere: missing tokens fail here, before any refresh
        // could write the old ones back to the file.
        let tokens = current_tokens(&record)?.clone();
        if !tokens.grants_plan_usage() {
            return Err(ProviderError::Auth(
                "the ChatGPT sign-in no longer allows yular to use your ChatGPT plan".to_owned(),
            ));
        }
        if !needs_refresh(&tokens) {
            // Another process refreshed or signed in again meanwhile.
            return Ok(tokens.access_token.clone());
        }

        let Some(refresh_token) = tokens.refresh_token.clone() else {
            return Err(ProviderError::Auth(
                "the ChatGPT sign-in has expired and cannot be renewed".to_owned(),
            ));
        };
        let response = match oauth::refresh(
            &self.inner.client,
            &self.inner.endpoints,
            &record.client_id,
            &refresh_token,
        )
        .await
        {
            Ok(response) => response,
            Err(error) if error.is_unusable_refresh_token() => {
                // The docs: clear unusable tokens and sign in again. The
                // registration stays, so the next sign-in reuses it.
                record.tokens = None;
                self.inner.store.save(&record).map_err(store_failure)?;
                return Err(ProviderError::Auth(format!(
                    "the ChatGPT sign-in can no longer be renewed ({})",
                    error.describe()
                )));
            }
            Err(error) => return Err(refresh_failure(error)),
        };

        // The docs: replace the access token, expiry, scopes and the rotated
        // refresh token together. The ID token from the full sign-in is kept
        // for later sign-ins.
        let new_tokens = Tokens {
            id_token: tokens.id_token.clone(),
            access_token: response.access_token.clone(),
            refresh_token: response.refresh_token.clone().or(Some(refresh_token)),
            token_type: response
                .token_type
                .clone()
                .unwrap_or_else(|| tokens.token_type.clone()),
            expires_in: response.expires_in.unwrap_or(DEFAULT_ACCESS_TOKEN_LIFETIME),
            scopes: response.scopes().unwrap_or_else(|| tokens.scopes.clone()),
            saved_at: now_unix(),
        };
        if !new_tokens.times_in_range() {
            // Not saved: the old tokens stay, and the next request tries
            // again.
            return Err(ProviderError::Protocol(format!(
                "could not renew the ChatGPT sign-in: {}",
                super::login::EXPIRY_OUT_OF_RANGE
            )));
        }
        let grants_plan_usage = new_tokens.grants_plan_usage();
        record.tokens = Some(new_tokens);
        self.inner.store.save(&record).map_err(store_failure)?;
        if !grants_plan_usage {
            return Err(ProviderError::Auth(
                "the ChatGPT sign-in no longer allows yular to use your ChatGPT plan".to_owned(),
            ));
        }
        Ok(response.access_token)
    }
}

/// The tokens of a record that is in use. They can only be missing if the
/// user signed out in another process while this one was running.
fn current_tokens(record: &SignInRecord) -> Result<&Tokens, ProviderError> {
    record.tokens.as_ref().ok_or_else(|| {
        ProviderError::Auth("the ChatGPT sign-in was removed while yular was running".to_owned())
    })
}

/// Whether an access token expires soon enough to be refreshed now.
///
/// An expiry that cannot be represented counts as expired. (The store
/// refuses such tokens, so this is only a safe default.)
fn needs_refresh(tokens: &Tokens) -> bool {
    let soon = SystemTime::now().checked_add(Duration::from_secs(REFRESH_MARGIN_SECONDS));
    match (soon, tokens.expires_at()) {
        (Some(soon), Some(expires_at)) => soon >= expires_at,
        _ => true,
    }
}

/// Maps a refresh failure that does not mean "sign in again".
fn refresh_failure(error: OAuthError) -> ProviderError {
    let message = format!("could not renew the ChatGPT sign-in: {}", error.describe());
    match error {
        // The docs: do not erase credentials because of a temporary network
        // or server failure. They stay, and the next attempt tries again.
        OAuthError::Network(_) => ProviderError::Network(message),
        OAuthError::Rejected { status, .. } if status >= 500 => ProviderError::Overloaded(message),
        // `invalid_client` and anything else the server refuses: the
        // registration itself is not accepted.
        OAuthError::Rejected { .. } => ProviderError::Auth(message),
        OAuthError::Protocol(_) => ProviderError::Protocol(message),
    }
}

/// Reports a credentials file that could not be read or written. The
/// message names the file, never its content.
fn store_failure(error: StoreError) -> ProviderError {
    ProviderError::Auth(format!("could not use the stored ChatGPT sign-in: {error}"))
}

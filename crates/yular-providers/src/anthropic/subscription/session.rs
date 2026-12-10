//! A stored login in use, with single-flight refresh within and across processes.

use super::store::{CredentialStore, SignInRecord, Tokens};
use super::{Endpoints, oauth};
use crate::ProviderError;
use crate::sign_in::files::{Secret, StoreError};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Mutex;

/// omp auth/anthropic.kdl:60-61 renews within five minutes of expiry.
const REFRESH_MARGIN: Duration = Duration::from_secs(300);
/// A login that can supply bearer tokens, refreshed before they expire.
#[derive(Clone)]
pub struct SubscriptionSession {
    inner: Arc<Inner>,
}
struct Inner {
    store: CredentialStore,
    endpoints: Endpoints,
    client: reqwest::Client,
    record: Mutex<SignInRecord>,
}
impl fmt::Debug for SubscriptionSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionSession")
            .field("store", &self.inner.store)
            .finish_non_exhaustive()
    }
}
impl SubscriptionSession {
    /// Loads only yular's own credentials; does not refresh during inspection.
    pub fn load(store: CredentialStore, endpoints: Endpoints) -> Result<Option<Self>, StoreError> {
        Ok(store.load()?.map(|record| Self {
            inner: Arc::new(Inner {
                store,
                endpoints,
                client: oauth::http_client(),
                record: Mutex::new(record),
            }),
        }))
    }
    pub(crate) fn endpoints(&self) -> &Endpoints {
        &self.inner.endpoints
    }
    pub(crate) async fn access_token(&self) -> Result<Secret, ProviderError> {
        let mut record = self.inner.record.lock().await;
        if !needs_refresh(&record.tokens) {
            return Ok(record.tokens.access_token.clone());
        }
        let _lock = self.inner.store.lock().await.map_err(store_failure)?;
        let saved = self.inner.store.load().map_err(store_failure)?;
        match saved {
            // The locked file is authoritative, including a fresh sign-in
            // from another terminal. Do not restore this process's old login.
            Some(saved) => *record = saved,
            None => return Err(ProviderError::Auth(
                "the Claude subscription sign-in was removed; run `yular login anthropic` again"
                    .into(),
            )),
        }
        if !needs_refresh(&record.tokens) {
            return Ok(record.tokens.access_token.clone());
        }
        if record.tokens.refresh_token.is_none() {
            return Err(ProviderError::Auth("the Claude subscription sign-in has expired without a refresh token; run `yular login anthropic` again".into()));
        }
        let tokens = match oauth::refresh(&self.inner.client, &self.inner.endpoints, &record.tokens)
            .await
        {
            Ok(tokens) => tokens,
            Err(error) if error.is_unusable_refresh_token() => {
                // A native subscription has no registration to keep. Removing
                // dead tokens prevents other sessions from replaying them;
                // a later successful login is picked up under this same lock.
                self.inner.store.delete().map_err(store_failure)?;
                return Err(ProviderError::Auth(format!(
                    "the Claude subscription sign-in can no longer be renewed ({error}); run `yular login anthropic` again"
                )));
            }
            Err(error) => return Err(refresh_failure(error)),
        };
        record.tokens = tokens;
        self.inner.store.save(&record).map_err(store_failure)?;
        Ok(record.tokens.access_token.clone())
    }
}
fn needs_refresh(tokens: &Tokens) -> bool {
    match (
        SystemTime::now().checked_add(REFRESH_MARGIN),
        tokens.expires_at(),
    ) {
        (Some(soon), Some(expiry)) => soon >= expiry,
        _ => true,
    }
}
fn store_failure(error: StoreError) -> ProviderError {
    ProviderError::Auth(format!(
        "could not use the stored Claude subscription sign-in: {error}; run `yular login anthropic` again"
    ))
}

/// Temporary failures preserve the stored pair and never latch the session.
fn refresh_failure(error: oauth::OAuthError) -> ProviderError {
    match error {
        oauth::OAuthError::Network => ProviderError::Network(
            "could not reach the service to renew the Claude subscription sign-in; renewal will be retried on the next request".into()),
        oauth::OAuthError::Rejected { status, .. } if status >= 500 => ProviderError::Overloaded(
            format!("could not complete renewal of the Claude subscription sign-in with the service (HTTP {status}); renewal will be retried on the next request")),
        oauth::OAuthError::Rejected { status, .. } => ProviderError::Api {
            status, message: "the service refused to renew the Claude subscription sign-in; renewal will be retried on the next request".into(),
        },
        oauth::OAuthError::Protocol(message) => ProviderError::Protocol(
            format!("could not understand the Claude subscription renewal response ({message}); renewal will be retried on the next request")),
    }
}

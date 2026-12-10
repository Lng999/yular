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
    // A failed refresh is sticky for this session, so concurrent waiters
    // cannot replay a possibly consumed refresh token. Re-login is explicit.
    failure: Mutex<Option<String>>,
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
                failure: Mutex::new(None),
            }),
        }))
    }
    pub(crate) fn endpoints(&self) -> &Endpoints {
        &self.inner.endpoints
    }
    pub(crate) async fn access_token(&self) -> Result<Secret, ProviderError> {
        let mut record = self.inner.record.lock().await;
        if let Some(message) = self.inner.failure.lock().await.as_ref() {
            return Err(ProviderError::Auth(message.clone()));
        }
        if !needs_refresh(&record.tokens) {
            return Ok(record.tokens.access_token.clone());
        }
        let _lock = self.inner.store.lock().await.map_err(store_failure)?;
        let saved = self.inner.store.load().map_err(store_failure)?;
        match saved {
            Some(saved) if saved.login_id == record.login_id => *record = saved,
            _ => return Err(ProviderError::Auth("the Claude subscription sign-in was removed or replaced; run `yular login anthropic` again".into())),
        }
        if !needs_refresh(&record.tokens) {
            return Ok(record.tokens.access_token.clone());
        }
        let tokens = match oauth::refresh(&self.inner.client, &self.inner.endpoints, &record.tokens)
            .await
        {
            Ok(tokens) => tokens,
            Err(error) => {
                let message = format!(
                    "could not renew the Claude subscription sign-in ({error}); run `yular login anthropic` again"
                );
                *self.inner.failure.lock().await = Some(message.clone());
                return Err(ProviderError::Auth(message));
            }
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

//! yular-owned subscription tokens; never reads Claude Code's storage.
//!
//! A separate file and lock keep provider credentials independent. Atomic
//! replacement and permissions use the same primitives as ChatGPT sign-in.

use crate::sign_in::files::{PrivateFiles, Secret, StoreError, StoreLock};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CREDENTIALS_FILE: &str = "anthropic-subscription.json";
const LOCK_FILE: &str = "anthropic-subscription.json.lock";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SignInRecord {
    pub(crate) version: u32,
    // A fresh ID per login prevents an old running process from overwriting
    // a replacement login, even when both accounts omit identity fields.
    pub(crate) login_id: String,
    pub(crate) tokens: Tokens,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tokens {
    pub(crate) access_token: Secret,
    pub(crate) refresh_token: Option<Secret>,
    pub(crate) saved_at: u64,
    pub(crate) expires_in: u64,
    pub(crate) scopes: Vec<String>,
}
impl Tokens {
    pub(crate) fn expires_at(&self) -> Option<SystemTime> {
        UNIX_EPOCH.checked_add(Duration::from_secs(
            self.saved_at.checked_add(self.expires_in)?,
        ))
    }
    pub(crate) fn valid(&self) -> bool {
        !self.access_token.expose().is_empty()
            && self
                .refresh_token
                .as_ref()
                .is_none_or(|t| !t.expose().is_empty())
            && self.expires_at().is_some()
            && self.scopes.iter().any(|s| s == "user:inference")
    }
}
/// No tokens, account identity or other secrets in the status summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInSummary {
    /// Expired access tokens are refreshed at the next request.
    pub access_token_expires_at: SystemTime,
    /// Whether this login can be refreshed.
    pub renewable: bool,
}
/// The subscription's own file in yular's credentials directory.
#[derive(Debug, Clone)]
pub struct CredentialStore {
    dir: PathBuf,
}
impl CredentialStore {
    /// Nothing is created until the sign-in is saved or locked.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
    /// A separate file from ChatGPT and from any other application's store.
    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join(CREDENTIALS_FILE)
    }
    pub(crate) fn load(&self) -> Result<Option<SignInRecord>, StoreError> {
        let path = self.credentials_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let record: SignInRecord =
            serde_json::from_str(&text).map_err(|e| StoreError::Corrupt {
                path: path.clone(),
                reason: crate::sign_in::json_error("the file", &e),
            })?;
        if record.version != FORMAT_VERSION || record.login_id.is_empty() || !record.tokens.valid()
        {
            return Err(StoreError::Corrupt {
                path,
                reason: "unsupported version or invalid subscription tokens".into(),
            });
        }
        Ok(Some(record))
    }
    pub(crate) fn save(&self, record: &SignInRecord) -> Result<(), StoreError> {
        let mut text = serde_json::to_string_pretty(record).expect("serialisable credentials");
        text.push('\n');
        PrivateFiles::new(&self.dir).write_atomically(&self.credentials_path(), text.as_bytes())
    }
    pub(crate) fn delete(&self) -> Result<bool, StoreError> {
        let path = self.credentials_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }
    pub(crate) async fn lock(&self) -> Result<StoreLock, StoreError> {
        PrivateFiles::new(&self.dir).lock(LOCK_FILE).await
    }
    /// Reads a status without refreshing or exposing a token.
    pub fn summary(&self) -> Result<Option<SignInSummary>, StoreError> {
        Ok(self.load()?.map(|r| SignInSummary {
            access_token_expires_at: r.tokens.expires_at().expect("validated expiry"),
            renewable: r.tokens.refresh_token.is_some(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_types_that_actually_hold_tokens() {
        let tokens = Tokens {
            access_token: Secret::new("access-debug-secret"),
            refresh_token: Some(Secret::new("refresh-debug-secret")),
            saved_at: 0,
            expires_in: 3600,
            scopes: vec!["user:inference".into()],
        };
        let record = SignInRecord {
            version: 1,
            login_id: "login".into(),
            tokens: tokens.clone(),
        };
        for debug in [format!("{tokens:?}"), format!("{record:?}")] {
            assert!(debug.contains("[redacted]"));
            assert!(!debug.contains("access-debug-secret"));
            assert!(!debug.contains("refresh-debug-secret"));
        }
    }
}

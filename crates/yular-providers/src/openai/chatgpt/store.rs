//! The files that keep a ChatGPT sign-in between runs.
//!
//! Two files live in the directory the caller chooses (the command line uses
//! the per-user configuration directory):
//!
//! - `credentials.json` holds the registration (the issued client ID and the
//!   account it belongs to) and the tokens. The tokens are stored in plain
//!   text, readable only by the user on Unix; an OS keychain is a later stage.
//! - `host-id` holds this computer's host ID. It is not a credential, and it
//!   is kept apart from the credentials so that copying `credentials.json` to
//!   another machine never copies the host ID with it, as the docs' guide for
//!   self-hosted VMs requires.
//!
//! The docs ask for credential files to be written atomically with
//! owner-only permissions:
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in#5-store-credentials-in-a-local-file>.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{PLAN_USAGE_SCOPE, random};

/// The name of the file that holds the credentials.
const CREDENTIALS_FILE: &str = "credentials.json";
/// The name of the file that holds this host's ID.
const HOST_ID_FILE: &str = "host-id";
/// The name of the lock file that makes token refreshes take turns.
const LOCK_FILE: &str = "credentials.json.lock";

/// The version of the credentials file format, so that a later yular can
/// recognise and convert files written by this one.
const FORMAT_VERSION: u32 = 1;

/// How long refresh tokens stay valid, according to the docs' token
/// reference. Each refresh starts a fresh period. Used only to tell the user
/// until when a sign-in can be renewed; the server has the final word.
const REFRESH_TOKEN_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long to wait for another yular process that is refreshing the tokens.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// A lock file older than this was left behind by a process that crashed.
///
/// It must be longer than any holder can keep the lock, or a slow holder
/// would be taken over while it still works. The longest holder is a
/// sign-out: up to three attempts of two requests of at most ten seconds
/// each (see `oauth::REQUEST_TIMEOUT`), plus the pauses in between.
const STALE_LOCK_AGE: Duration = Duration::from_secs(120);

/// A string that must never be shown: a token or a PKCE verifier.
///
/// Its `Debug` output is a placeholder, so a secret cannot reach a log line
/// or a panic message by accident. It is written to the credentials file as
/// a plain string.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Secret(String);

impl Secret {
    /// Wraps a secret value.
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for the few places that must send it.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Everything stored about one ChatGPT sign-in.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SignInRecord {
    /// The issuer of the ID token, `https://auth.openai.com` in production.
    pub(crate) issuer: String,
    /// The validated `sub` of the ID token: the account's identity.
    pub(crate) subject: String,
    /// The account's email address, if the ID token had one. Shown to the
    /// user and sent as `login_hint` when signing in again.
    pub(crate) email: Option<String>,
    /// The client ID OpenAI issued when yular was registered for this
    /// account. Reused for every later sign-in and refresh.
    pub(crate) client_id: String,
    /// The tokens. `None` after signing out, when only the registration is
    /// kept so that the next sign-in reuses the client ID, as the docs ask.
    pub(crate) tokens: Option<Tokens>,
}

// Written by hand, like every `Debug` of a type that holds a token, so that
// no secret can be printed. (The tokens print as "[redacted]" anyway.)
impl fmt::Debug for SignInRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInRecord")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("tokens", &self.tokens)
            .finish_non_exhaustive()
    }
}

/// The tokens of a sign-in and what they allow.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tokens {
    /// The ID token from the last full sign-in.
    pub(crate) id_token: Secret,
    /// The bearer token sent with model requests.
    pub(crate) access_token: Secret,
    /// The token that gets a new access token. Rotated on every refresh.
    pub(crate) refresh_token: Option<Secret>,
    /// The kind of access token; always `Bearer` in practice.
    pub(crate) token_type: String,
    /// How many seconds after `saved_at` the access token expires.
    pub(crate) expires_in: u64,
    /// The scopes the user granted.
    pub(crate) scopes: Vec<String>,
    /// When these tokens were received, in seconds since the Unix epoch
    /// (UTC).
    pub(crate) saved_at: u64,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("scopes", &self.scopes)
            .field("saved_at", &self.saved_at)
            .finish_non_exhaustive()
    }
}

impl Tokens {
    /// When the access token expires, or `None` if `saved_at` and
    /// `expires_in` add up to a time this computer cannot represent. Both
    /// numbers come from outside (the server and the credentials file), so
    /// the sum is checked rather than trusted.
    pub(crate) fn expires_at(&self) -> Option<SystemTime> {
        unix_time(self.saved_at.checked_add(self.expires_in)?)
    }

    /// Until when the refresh token can be used, estimated from the
    /// documented lifetime; `None` if that time is out of range.
    fn renewable_until(&self) -> Option<SystemTime> {
        unix_time(self.saved_at)?.checked_add(REFRESH_TOKEN_LIFETIME)
    }

    /// Whether every time derived from these tokens can be represented.
    /// Tokens for which it cannot are invalid data: they are neither saved
    /// nor used, so no later time calculation can overflow and panic.
    pub(crate) fn times_in_range(&self) -> bool {
        self.expires_at().is_some() && self.renewable_until().is_some()
    }

    /// Whether the user allowed yular to use their ChatGPT plan. Without
    /// this scope a valid sign-in must not be used for model requests.
    pub(crate) fn grants_plan_usage(&self) -> bool {
        self.scopes.iter().any(|scope| scope == PLAN_USAGE_SCOPE)
    }
}

/// A number of seconds since the Unix epoch as a time, or `None` if it is
/// beyond what `SystemTime` can hold on this platform.
fn unix_time(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// The current time in seconds since the Unix epoch.
pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        // A clock set before 1970 is broken; treating it as 1970 makes every
        // token look expired, which leads to a refresh, not to a wrong answer.
        .unwrap_or(0)
}

/// The whole credentials file.
#[derive(Serialize, Deserialize)]
struct CredentialFile {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    openai_chatgpt: Option<SignInRecord>,
}

/// What `yular auth` shows about a stored sign-in. Holds no secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInSummary {
    /// The account's email address, if known.
    pub email: Option<String>,
    /// Where the sign-in stands.
    pub state: SignInState,
}

/// Where a stored sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInState {
    /// yular is registered for this account, but its tokens were removed by
    /// signing out.
    SignedOut,
    /// The user signed in but did not allow yular to use their ChatGPT plan,
    /// so the sign-in cannot be used for model requests.
    PlanUsageNotGranted,
    /// Signed in and allowed to use the ChatGPT plan.
    SignedIn {
        /// When the current access token expires. An expired access token is
        /// renewed automatically on the next request.
        access_token_expires_at: SystemTime,
        /// Until when the sign-in can be renewed without signing in again, if
        /// a refresh token was issued. Estimated from the documented 30-day
        /// lifetime.
        renewable_until: Option<SystemTime>,
    },
}

/// Why the credentials could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A file could not be read, written or removed.
    #[error("{path}: {source}")]
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// What went wrong.
        source: io::Error,
    },
    /// The credentials file exists but is not in the expected format.
    #[error("{path} is not a valid credentials file: {reason}")]
    Corrupt {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// Another yular process kept the refresh lock for too long.
    #[error("{path} is locked by another yular process")]
    Locked {
        /// The lock file.
        path: PathBuf,
    },
}

/// The directory that holds the sign-in files, and the operations on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialStore {
    dir: PathBuf,
}

impl CredentialStore {
    /// A store in `dir`. Nothing is created until something is saved.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The path of the credentials file.
    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join(CREDENTIALS_FILE)
    }

    /// The path of the host ID file.
    pub fn host_id_path(&self) -> PathBuf {
        self.dir.join(HOST_ID_FILE)
    }

    /// Reads the stored sign-in, if there is one.
    pub(crate) fn load(&self) -> Result<Option<SignInRecord>, StoreError> {
        let path = self.credentials_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let file: CredentialFile =
            serde_json::from_str(&text).map_err(|err| StoreError::Corrupt {
                path: path.clone(),
                // The file holds tokens, so the reason says what is wrong and
                // where, never what the file contains.
                reason: super::json_error("the file", &err),
            })?;
        if file.version != FORMAT_VERSION {
            return Err(StoreError::Corrupt {
                path,
                reason: format!("unknown format version {}", file.version),
            });
        }
        let tokens = file.openai_chatgpt.as_ref().and_then(|r| r.tokens.as_ref());
        if tokens.is_some_and(|tokens| !tokens.times_in_range()) {
            return Err(StoreError::Corrupt {
                path,
                reason: "a token's expiry time is out of range".to_owned(),
            });
        }
        Ok(file.openai_chatgpt)
    }

    /// Replaces the stored sign-in.
    pub(crate) fn save(&self, record: &SignInRecord) -> Result<(), StoreError> {
        let file = CredentialFile {
            version: FORMAT_VERSION,
            openai_chatgpt: Some(record.clone()),
        };
        // Serialising plain structs of strings and numbers cannot fail.
        let mut text = serde_json::to_string_pretty(&file).expect("serialisable credentials");
        text.push('\n');
        self.write_atomically(&self.credentials_path(), text.as_bytes())
    }

    /// Removes the credentials file. Returns whether there was one.
    pub(crate) fn delete(&self) -> Result<bool, StoreError> {
        let path = self.credentials_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    /// This host's ID, created and saved the first time it is needed.
    ///
    /// The docs require a stable, opaque host ID that is saved before the
    /// first sign-in and reused for every later one from the same host. It
    /// is never deleted, not even by signing out.
    pub(crate) fn host_id(&self) -> Result<String, StoreError> {
        let path = self.host_id_path();
        match std::fs::read_to_string(&path) {
            Ok(text) if !text.trim().is_empty() => return Ok(text.trim().to_owned()),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(StoreError::Io { path, source }),
        }
        let id = random::uuid_v4_urn().map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        self.write_atomically(&path, format!("{id}\n").as_bytes())?;
        Ok(id)
    }

    /// A summary of the stored sign-in, without any secret, for display.
    pub fn summary(&self) -> Result<Option<SignInSummary>, StoreError> {
        let Some(record) = self.load()? else {
            return Ok(None);
        };
        let state = match &record.tokens {
            None => SignInState::SignedOut,
            Some(tokens) if !tokens.grants_plan_usage() => SignInState::PlanUsageNotGranted,
            Some(tokens) => {
                // `load` has checked that these times are in range; should
                // that ever change, this is an error, not a panic.
                let out_of_range = || StoreError::Corrupt {
                    path: self.credentials_path(),
                    reason: "a token's expiry time is out of range".to_owned(),
                };
                SignInState::SignedIn {
                    access_token_expires_at: tokens.expires_at().ok_or_else(out_of_range)?,
                    renewable_until: match tokens.refresh_token {
                        Some(_) => Some(tokens.renewable_until().ok_or_else(out_of_range)?),
                        None => None,
                    },
                }
            }
        };
        Ok(Some(SignInSummary {
            email: record.email,
            state,
        }))
    }

    /// Waits until no other yular process is refreshing the tokens, then
    /// holds the lock until the returned guard is dropped.
    ///
    /// The refresh token changes with every refresh and the old one stops
    /// working, so two processes refreshing at once would lock each other
    /// out. The docs ask to serialise refreshes for this reason. The lock is
    /// a file that only one process can create; it is removed when the
    /// guard is dropped, or treated as abandoned once it is two minutes old.
    pub(crate) async fn lock(&self) -> Result<StoreLock, StoreError> {
        let path = self.dir.join(LOCK_FILE);
        self.create_dir()?;
        let started = std::time::Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(StoreLock { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if is_stale(&path) {
                        // Another process may remove it at the same moment;
                        // either way it is gone, so the error is ignored.
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if started.elapsed() > LOCK_WAIT {
                        return Err(StoreError::Locked { path });
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(source) => return Err(StoreError::Io { path, source }),
            }
        }
    }

    /// Creates the directory if needed, readable only by the user on Unix.
    fn create_dir(&self) -> Result<(), StoreError> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.dir).map_err(|source| StoreError::Io {
            path: self.dir.clone(),
            source,
        })
    }

    /// Writes `contents` to `path` so that the file is either completely the
    /// old version or completely the new one, never half-written.
    ///
    /// The data goes to a temporary file in the same directory first, which
    /// is then renamed over the target. A rename within one directory is
    /// atomic on every supported platform, and `tempfile` replaces an
    /// existing target on Windows too.
    fn write_atomically(&self, path: &Path, contents: &[u8]) -> Result<(), StoreError> {
        self.create_dir()?;
        let io_error = |source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir).map_err(io_error)?;
        // `tempfile` already creates files that only the owner can read and
        // write on Unix; setting it explicitly documents the requirement and
        // keeps it if that default ever changes.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(io_error)?;
        }
        temp.write_all(contents).map_err(io_error)?;
        // Make sure the data is on disk before the rename makes it visible.
        temp.as_file().sync_all().map_err(io_error)?;
        temp.persist(path).map_err(|err| io_error(err.error))?;
        Ok(())
    }
}

/// Whether a lock file was left behind by a process that crashed.
fn is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_LOCK_AGE)
}

/// Holds the refresh lock; dropping it releases the lock.
#[derive(Debug)]
pub(crate) struct StoreLock {
    path: PathBuf,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        // If removal fails the lock goes stale and is ignored after two minutes.
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(access_token: &str) -> SignInRecord {
        SignInRecord {
            issuer: "https://auth.example".to_owned(),
            subject: "user-1".to_owned(),
            email: Some("user@example.com".to_owned()),
            client_id: "oaiapp_test".to_owned(),
            tokens: Some(Tokens {
                id_token: Secret::new("id-token-secret"),
                access_token: Secret::new(access_token),
                refresh_token: Some(Secret::new("refresh-token-secret")),
                token_type: "Bearer".to_owned(),
                expires_in: 3600,
                scopes: vec![PLAN_USAGE_SCOPE.to_owned(), "openid".to_owned()],
                saved_at: 1_000,
            }),
        }
    }

    #[test]
    fn a_missing_file_means_no_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path().join("yular"));
        assert_eq!(store.load().unwrap(), None);
        assert_eq!(store.summary().unwrap(), None);
        assert!(!store.delete().unwrap());
    }

    #[test]
    fn saving_creates_the_directory_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path().join("nested").join("yular"));
        store.save(&record("access-1")).unwrap();
        assert_eq!(store.load().unwrap(), Some(record("access-1")));
    }

    #[test]
    fn saving_replaces_the_whole_file_and_leaves_no_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.save(&record("access-1")).unwrap();
        store.save(&record("access-2")).unwrap();
        assert_eq!(store.load().unwrap(), Some(record("access-2")));
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [CREDENTIALS_FILE]);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path().join("yular"));
        store.save(&record("access-1")).unwrap();
        store.host_id().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.credentials_path()), 0o600);
        assert_eq!(mode(&store.host_id_path()), 0o600);
        assert_eq!(mode(&dir.path().join("yular")), 0o700);
    }

    #[test]
    fn deleting_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.save(&record("access-1")).unwrap();
        assert!(store.delete().unwrap());
        assert!(!store.credentials_path().exists());
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn the_host_id_is_created_once_and_then_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        let first = store.host_id().unwrap();
        assert!(first.starts_with("urn:uuid:"));
        assert_eq!(store.host_id().unwrap(), first);
        // Removing the credentials does not touch the host ID.
        store.save(&record("a")).unwrap();
        store.delete().unwrap();
        assert_eq!(store.host_id().unwrap(), first);
    }

    #[test]
    fn a_corrupt_file_is_reported_without_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        std::fs::write(store.credentials_path(), "{\"access_token\": \"leak-me\"").unwrap();
        let error = store.load().unwrap_err();
        assert!(matches!(error, StoreError::Corrupt { .. }));
        assert!(!error.to_string().contains("leak-me"));
    }

    #[test]
    fn a_file_of_another_format_version_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.save(&record("a")).unwrap();
        let text = std::fs::read_to_string(store.credentials_path())
            .unwrap()
            .replace("\"version\": 1", "\"version\": 2");
        std::fs::write(store.credentials_path(), text).unwrap();
        let error = store.load().unwrap_err();
        assert!(error.to_string().contains("version 2"), "{error}");
    }

    #[test]
    fn a_wrongly_typed_field_is_reported_without_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.save(&record("a")).unwrap();
        // A token where a number belongs: serde_json would quote it.
        let text = std::fs::read_to_string(store.credentials_path())
            .unwrap()
            .replace("\"expires_in\": 3600", "\"expires_in\": \"leak-me-token\"");
        std::fs::write(store.credentials_path(), text).unwrap();
        let error = store.load().unwrap_err();
        assert!(matches!(error, StoreError::Corrupt { .. }));
        assert!(!error.to_string().contains("leak-me-token"), "{error}");
        assert!(store.summary().is_err());
    }

    #[test]
    fn absurd_expiry_times_are_invalid_data_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        for (saved_at, expires_in) in [
            (1_000, u64::MAX),
            (u64::MAX, 1),
            (1_000, u64::MAX / 2),
            (u64::MAX - REFRESH_TOKEN_LIFETIME.as_secs() / 2, 0),
        ] {
            let mut absurd = record("a");
            let tokens = absurd.tokens.as_mut().unwrap();
            tokens.saved_at = saved_at;
            tokens.expires_in = expires_in;
            assert!(!tokens.times_in_range(), "{saved_at} + {expires_in}");
            store.save(&absurd).unwrap();
            assert!(
                matches!(store.load(), Err(StoreError::Corrupt { .. })),
                "{saved_at} + {expires_in}"
            );
            assert!(store.summary().is_err());
        }
    }

    #[test]
    fn debug_output_never_shows_tokens() {
        let text = format!("{:?}", record("access-secret"));
        assert!(!text.contains("access-secret"));
        assert!(!text.contains("refresh-token-secret"));
        assert!(!text.contains("id-token-secret"));
    }

    #[test]
    fn the_summary_reflects_the_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.save(&record("a")).unwrap();
        let summary = store.summary().unwrap().unwrap();
        assert_eq!(summary.email.as_deref(), Some("user@example.com"));
        assert_eq!(
            summary.state,
            SignInState::SignedIn {
                access_token_expires_at: UNIX_EPOCH + Duration::from_secs(4_600),
                renewable_until: Some(
                    UNIX_EPOCH + Duration::from_secs(1_000) + REFRESH_TOKEN_LIFETIME
                ),
            }
        );

        let mut without_plan = record("a");
        without_plan.tokens.as_mut().unwrap().scopes = vec!["openid".to_owned()];
        store.save(&without_plan).unwrap();
        assert_eq!(
            store.summary().unwrap().unwrap().state,
            SignInState::PlanUsageNotGranted
        );

        let mut signed_out = record("a");
        signed_out.tokens = None;
        store.save(&signed_out).unwrap();
        assert_eq!(
            store.summary().unwrap().unwrap().state,
            SignInState::SignedOut
        );
    }

    #[tokio::test]
    async fn the_lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        let lock = store.lock().await.unwrap();
        let lock_path = dir.path().join(LOCK_FILE);
        assert!(lock_path.exists());
        // A second taker has to wait until the first lets go.
        let waiting = {
            let store = store.clone();
            tokio::spawn(async move { store.lock().await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(!waiting.is_finished());
        drop(lock);
        waiting.await.unwrap().unwrap();
        assert!(!lock_path.exists());
    }
}

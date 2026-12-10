//! Private, atomic sign-in files and cross-process refresh locks.
//! Windows inherits the configuration directory ACLs; Unix files are 0600.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// The current time in seconds since the Unix epoch.
pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        // A clock set before 1970 is broken; treating it as 1970 makes every
        // token look expired, which leads to a refresh, not to a wrong answer.
        .unwrap_or(0)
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

/// Files belonging to one provider in yular's credentials directory.
#[derive(Debug, Clone)]
pub(crate) struct PrivateFiles {
    dir: PathBuf,
}
impl PrivateFiles {
    pub(crate) fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
    /// Waits until no other yular process is refreshing the tokens, then
    /// holds the lock until the returned guard is dropped.
    ///
    /// The refresh token changes with every refresh and the old one stops
    /// working, so two processes refreshing at once would lock each other
    /// out. The docs ask to serialise refreshes for this reason. The lock is
    /// a file that only one process can create; it is removed when the
    /// guard is dropped, or treated as abandoned once it is two minutes old.
    pub(crate) async fn lock(&self, name: &str) -> Result<StoreLock, StoreError> {
        let path = self.dir.join(name);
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
    pub(crate) fn write_atomically(&self, path: &Path, contents: &[u8]) -> Result<(), StoreError> {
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

//! Appending to the grants file safely.
//!
//! Several yular processes may work on the same project and remember a
//! choice at the same moment. Each one reads the file, adds its rule and
//! writes the result back; without coordination the second write would drop
//! the first rule. A lock file that only one process can create makes them
//! take turns, and the write itself goes to a temporary file that is renamed
//! over the old one, so a crash never leaves half a file behind.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::PermissionError;
use crate::rules::{self, Rule};

/// How long to wait for another process that holds the lock. Holders only
/// read and write one small file, so this is generous.
const LOCK_WAIT: Duration = Duration::from_secs(10);
/// A lock file older than this was left behind by a process that crashed.
/// It must be longer than any holder keeps the lock.
const STALE_LOCK_AGE: Duration = Duration::from_secs(30);
/// How long to sleep between attempts to take the lock.
const LOCK_RETRY: Duration = Duration::from_millis(10);

/// The lock file next to a grants file.
pub(crate) fn lock_path(grants_file: &Path) -> PathBuf {
    let mut name = grants_file.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// Adds `rule` to the grants file unless it is already there. `check`
/// validates the current contents first: a file that cannot be parsed is
/// left alone rather than overwritten.
pub(crate) fn append(
    grants_file: &Path,
    rule: &Rule,
    check: impl Fn(&str) -> Result<Vec<Rule>, PermissionError>,
) -> Result<(), PermissionError> {
    let dir = grants_file
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    create_dir(dir)?;
    let _lock = Lock::acquire(&lock_path(grants_file))?;
    let existing = rules::read_text(grants_file)?.unwrap_or_default();
    if check(&existing)?.contains(rule) {
        return Ok(());
    }
    let mut text = existing;
    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(&rules::to_toml(rule));
    write_atomically(dir, grants_file, text.as_bytes())
}

/// Creates a directory and its parents, readable only by the user on Unix.
fn create_dir(dir: &Path) -> Result<(), PermissionError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|source| PermissionError::Io {
        path: dir.to_path_buf(),
        source,
    })
}

/// Writes `contents` to `path` so that the file is either completely the
/// old version or completely the new one: the data goes to a temporary file
/// in the same directory, which is then renamed over the target.
fn write_atomically(dir: &Path, path: &Path, contents: &[u8]) -> Result<(), PermissionError> {
    let io_error = |source| PermissionError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    // `tempfile` already creates files only the owner can read on Unix;
    // setting it explicitly documents the requirement.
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

/// Holds the grants lock; dropping it releases the lock.
#[derive(Debug)]
struct Lock {
    path: PathBuf,
}

impl Lock {
    /// Waits until no other process holds the lock, then takes it.
    fn acquire(path: &Path) -> Result<Lock, PermissionError> {
        let started = Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => {
                    return Ok(Lock {
                        path: path.to_path_buf(),
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if is_stale(path) {
                        // Another process may remove it at the same moment;
                        // either way it is gone.
                        let _ = std::fs::remove_file(path);
                        continue;
                    }
                    if started.elapsed() > LOCK_WAIT {
                        return Err(PermissionError::Locked {
                            path: path.to_path_buf(),
                        });
                    }
                    std::thread::sleep(LOCK_RETRY);
                }
                // On Windows, a file that is being deleted cannot be opened
                // for a moment; that is the same as "still locked".
                Err(err)
                    if cfg!(windows)
                        && err.kind() == io::ErrorKind::PermissionDenied
                        && started.elapsed() <= LOCK_WAIT =>
                {
                    std::thread::sleep(LOCK_RETRY);
                }
                Err(source) => {
                    return Err(PermissionError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // If removal fails the lock goes stale and is ignored later.
        let _ = std::fs::remove_file(&self.path);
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

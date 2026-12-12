//! Saved-session selection and listing, without constructing a model client.

use std::path::Path;
use std::sync::Arc;

use yular_core::{OpenMode, YularDirs, normalise_canonical_path};
use yular_protocol::{Message, SessionId};
use yular_store::{
    MemoryStore, SessionFilter, SessionRecord, SessionStore, SqliteStore, StoreError,
};

use crate::{args::Args, setup::Environment, text};

/// Open the production database, or an explicitly isolated debug-test database.
pub async fn open_store(
    env: &Environment,
    dirs: &YularDirs,
    ephemeral: bool,
) -> Result<Arc<dyn SessionStore>, StoreError> {
    if ephemeral {
        return Ok(Arc::new(MemoryStore::new()));
    }
    #[cfg(debug_assertions)]
    let overridden = env.get(crate::setup::test_overrides::DATA_DIR).is_some();
    #[cfg(not(debug_assertions))]
    let overridden = {
        let _ = env;
        false
    };
    let path = dirs.data_dir.join("sessions.db");
    tokio::task::spawn_blocking(move || {
        let store = if overridden {
            SqliteStore::open(path)?
        } else {
            SqliteStore::open_default()?
        };
        Ok(Arc::new(store) as Arc<dyn SessionStore>)
    })
    .await
    .map_err(|error| StoreError::Io(error.to_string()))?
}

/// Which session to open, before anything has been looked up.
#[derive(Debug, Clone)]
pub enum Selection {
    /// A new, empty session.
    New,
    /// A saved session named by a unique part of its id (`--resume`).
    Fragment(String),
    /// The most recently used session in the working directory (`--continue`).
    Newest,
    /// A saved session whose full id is already known.
    Exact(SessionId),
}

impl Selection {
    /// What the resume flags ask for.
    pub fn from_args(args: &Args) -> Self {
        if let Some(fragment) = &args.resume {
            Selection::Fragment(fragment.clone())
        } else if args.continue_session {
            Selection::Newest
        } else {
            Selection::New
        }
    }
}

/// Resolve resume flags and read only the selected session's record.
pub async fn select(
    store: Arc<dyn SessionStore>,
    args: &Args,
    cwd: &Path,
) -> Result<(OpenMode, Option<SessionRecord>), String> {
    resolve(store, Selection::from_args(args), cwd).await
}

/// Find the selected session and read only its record.
pub async fn resolve(
    store: Arc<dyn SessionStore>,
    selection: Selection,
    cwd: &Path,
) -> Result<(OpenMode, Option<SessionRecord>), String> {
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let id = match selection {
            Selection::New => None,
            Selection::Fragment(fragment) => {
                Some(store.resolve_id(&fragment).map_err(text::start_error)?)
            }
            Selection::Newest => Some(
                matching_records(store.as_ref(), &cwd, false)
                    .map_err(text::start_error)?
                    .first()
                    .ok_or_else(|| text::NO_SESSION.to_owned())?
                    .id
                    .clone(),
            ),
            Selection::Exact(id) => Some(id),
        };
        match id {
            Some(id) => {
                let mut record = store.session_record(&id).map_err(text::start_error)?;
                record.cwd = normalise_canonical_path(&record.cwd);
                Ok((OpenMode::Resume(id), Some(record)))
            }
            None => Ok((OpenMode::New, None)),
        }
    })
    .await
    .map_err(text::start_error)?
}

/// The saved messages of one session, oldest first.
pub async fn history(store: Arc<dyn SessionStore>, id: SessionId) -> Result<Vec<Message>, String> {
    tokio::task::spawn_blocking(move || store.load_session(&id).map(|stored| stored.messages))
        .await
        .map_err(text::start_error)?
        .map_err(text::start_error)
}

/// List records newest first.
pub async fn list(
    store: Arc<dyn SessionStore>,
    cwd: &Path,
    all: bool,
) -> Result<Vec<SessionRecord>, StoreError> {
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || matching_records(store.as_ref(), &cwd, all))
        .await
        .map_err(|error| StoreError::Io(error.to_string()))?
}

/// Compare normalised spellings so sessions saved before path normalisation
/// still appear in their directory, including when selecting with --continue.
fn matching_records(
    store: &dyn SessionStore,
    cwd: &Path,
    all: bool,
) -> Result<Vec<SessionRecord>, StoreError> {
    let cwd = normalise_canonical_path(cwd);
    Ok(store
        .list_sessions(&SessionFilter::default())?
        .into_iter()
        .map(|mut record| {
            record.cwd = normalise_canonical_path(&record.cwd);
            record
        })
        .filter(|record| all || record.cwd == cwd)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use yular_store::NewSession;

    #[tokio::test]
    async fn normalised_directories_match_old_and_new_windows_sessions() {
        let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
        let saved = store
            .create_session(NewSession {
                cwd: r"\\?\C:\work\project".into(),
                provider: "test".into(),
                model: "test-model".into(),
                system_prompt: "test prompt".into(),
                title: None,
                parent: None,
            })
            .unwrap();
        let cwd = Path::new(r"C:\work\project");
        let records = list(store.clone(), cwd, false).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].cwd, cwd);
        let args = Args::parse_from(["yular", "--continue"]);
        let (open, record) = select(store, &args, cwd).await.unwrap();
        assert!(matches!(open, OpenMode::Resume(id) if id == saved.id));
        assert_eq!(normalise_canonical_path(&record.unwrap().cwd), cwd);
    }
}

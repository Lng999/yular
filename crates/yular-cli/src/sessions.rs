//! Saved-session selection and listing, without constructing a model client.

use std::path::Path;
use std::sync::Arc;

use yular_core::{OpenMode, YularDirs};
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

/// Resolve resume flags and read only the selected session's record.
pub async fn select(
    store: Arc<dyn SessionStore>,
    args: &Args,
    cwd: &Path,
) -> Result<(OpenMode, Option<SessionRecord>), String> {
    let fragment = args.resume.clone();
    let continue_session = args.continue_session;
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let id = if let Some(fragment) = fragment {
            Some(store.resolve_id(&fragment).map_err(text::start_error)?)
        } else if continue_session {
            Some(
                store
                    .list_sessions(&SessionFilter {
                        cwd: Some(cwd),
                        limit: Some(1),
                    })
                    .map_err(text::start_error)?
                    .first()
                    .ok_or_else(|| text::NO_SESSION.to_owned())?
                    .id
                    .clone(),
            )
        } else {
            None
        };
        match id {
            Some(id) => {
                let record = store.session_record(&id).map_err(text::start_error)?;
                Ok((OpenMode::Resume(id), Some(record)))
            }
            None => Ok((OpenMode::New, None)),
        }
    })
    .await
    .map_err(text::start_error)?
}

/// List records newest first.
pub async fn list(
    store: Arc<dyn SessionStore>,
    cwd: &Path,
    all: bool,
) -> Result<Vec<SessionRecord>, StoreError> {
    let filter = SessionFilter {
        cwd: (!all).then(|| cwd.to_path_buf()),
        limit: None,
    };
    tokio::task::spawn_blocking(move || store.list_sessions(&filter))
        .await
        .map_err(|error| StoreError::Io(error.to_string()))?
}

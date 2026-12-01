//! Translate tool effects and wire the existing permission engine.

use std::path::Path;

use sha2::{Digest, Sha256};
use yular_permissions::{Access, Engine, EngineConfig, PermissionError, Scope};
use yular_protocol::{AccessInfo, GrantScope, RememberOption};

use crate::YularDirs;

pub(crate) fn load(
    root: &Path,
    dirs: &YularDirs,
    allow_all: bool,
) -> Result<(Engine, Vec<String>), PermissionError> {
    // Hashing the canonical root keeps repository text out of filenames and
    // makes each project use its own stable grants file across restarts.
    let hash = Sha256::digest(root.to_string_lossy().as_bytes());
    let name = format!("{hash:x}.toml");
    let grants = dirs.data_dir.join("grants").join(name);
    // A grants file inside the project could be supplied by the repository
    // itself. Any other repository is fine: refusing every data directory
    // under a `.git` would lock out users who keep their home directory in
    // git. Both paths are already resolved, so links cannot hide the overlap.
    if grants.starts_with(root) {
        return Err(PermissionError::InvalidConfig(
            "the grants file must be outside the project; choose a data directory outside it"
                .into(),
        ));
    }
    let (engine, warnings) = Engine::load(EngineConfig {
        project_root: root.to_path_buf(),
        user_rules_file: Some(dirs.config_dir.join("permissions.toml")),
        project_rules_file: Some(root.join(".yular").join("permissions.toml")),
        grants_file: Some(grants),
        protected_paths: vec![dirs.config_dir.clone(), dirs.data_dir.clone()],
        allow_all,
    })?;
    Ok((
        engine,
        warnings
            .into_iter()
            .map(|warning| warning.to_string())
            .collect(),
    ))
}

pub(crate) fn access(value: yular_tools::Access) -> (Access, AccessInfo) {
    match value {
        yular_tools::Access::Read { path } => {
            let info = AccessInfo::Read {
                path: path.to_string_lossy().into_owned(),
            };
            (Access::Read { path }, info)
        }
        yular_tools::Access::Write { path } => {
            let info = AccessInfo::Write {
                path: path.to_string_lossy().into_owned(),
            };
            (Access::Write { path }, info)
        }
        yular_tools::Access::Execute { command } => {
            let info = AccessInfo::Execute {
                command: command.clone(),
            };
            (Access::Execute { command }, info)
        }
        yular_tools::Access::Unknown => (Access::Unknown, AccessInfo::Unknown),
    }
}

pub(crate) fn option(value: &yular_permissions::RememberOption) -> RememberOption {
    RememberOption {
        id: value.id.clone(),
        label: value.label.clone(),
        scope: match value.scope {
            Scope::Session => GrantScope::Session,
            Scope::Project => GrantScope::Project,
        },
    }
}

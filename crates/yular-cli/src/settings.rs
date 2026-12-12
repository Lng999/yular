//! The user's own preferences, kept in `<config>/settings.toml`.
//!
//! Reading never creates anything: a session in memory only (`--ephemeral`)
//! must leave the configuration directory untouched, so the directory and the
//! file appear only when a setting is saved on purpose.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::text;

/// The file name inside the configuration directory.
const FILE_NAME: &str = "settings.toml";

/// The languages the interface can be shown in.
pub const LANGUAGES: [&str; 2] = ["en", "tr"];

/// The saved preferences. A missing value means "let the interface decide".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// The interface language, one of [`LANGUAGES`]. `None` leaves the choice
    /// to the interface, which defaults to English.
    pub language: Option<String>,
}

/// The fields this build reads. Unknown fields are ignored rather than
/// rejected, so a file written by a newer yular still works here.
#[derive(Deserialize)]
struct File {
    language: Option<String>,
}

impl Settings {
    /// Reads the settings, falling back to the defaults. A file that cannot be
    /// read or understood is not an error, because yular works fine without
    /// it; the second value is then a warning, ready to show.
    pub fn load(config_dir: &Path) -> (Settings, Option<String>) {
        let path = settings_path(config_dir);
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return (Settings::default(), None);
            }
            Err(error) => {
                let warning = text::settings_unreadable(&path, &error.to_string());
                return (Settings::default(), Some(warning));
            }
        };
        let file: File = match toml::from_str(&contents) {
            Ok(file) => file,
            Err(error) => {
                let warning = text::settings_unreadable(&path, error.message());
                return (Settings::default(), Some(warning));
            }
        };
        match file.language {
            Some(language) if !LANGUAGES.contains(&language.as_str()) => (
                Settings::default(),
                Some(text::settings_unknown_language(&path, &language)),
            ),
            language => (Settings { language }, None),
        }
    }

    /// Writes the settings, creating the configuration directory if needed.
    ///
    /// Keys this build does not know are kept, so saving here never throws
    /// away what a newer yular wrote. For the same reason a file that cannot
    /// be read or parsed is left alone and the save fails: overwriting it
    /// would lose whatever the user had in it. The new file is written next to
    /// the old one and then renamed over it, so a crash halfway leaves either
    /// the old or the new file, never a mix.
    pub fn save(&self, config_dir: &Path) -> Result<(), String> {
        let path = settings_path(config_dir);
        let fail = |reason: String| text::settings_save_error(&path, &reason);
        let mut table = match std::fs::read_to_string(&path) {
            Ok(contents) => contents
                .parse::<toml::Table>()
                .map_err(|error| fail(error.message().to_owned()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => toml::Table::new(),
            Err(error) => return Err(fail(error.to_string())),
        };
        match &self.language {
            Some(language) => {
                table.insert("language".to_owned(), language.clone().into());
            }
            None => {
                table.remove("language");
            }
        }
        let contents = toml::to_string(&table).map_err(|error| fail(error.to_string()))?;
        std::fs::create_dir_all(config_dir).map_err(|error| fail(error.to_string()))?;
        // The process id keeps two yular processes saving at once from
        // writing into the same temporary file.
        let temporary = config_dir.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
        let written =
            std::fs::write(&temporary, contents).and_then(|()| std::fs::rename(&temporary, &path));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temporary);
            return Err(fail(error.to_string()));
        }
        Ok(())
    }
}

/// Where the settings live.
pub fn settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join(FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_gives_the_defaults_and_creates_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        assert_eq!(Settings::load(&config), (Settings::default(), None));
        assert!(!config.exists());
    }

    #[test]
    fn saved_settings_are_read_back() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("nested").join("config");
        let settings = Settings {
            language: Some("tr".into()),
        };
        settings.save(&config).unwrap();
        assert_eq!(Settings::load(&config), (settings, None));
        // Only the settings file is left behind, not the temporary one.
        let names: Vec<_> = std::fs::read_dir(&config)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE_NAME]);

        Settings::default().save(&config).unwrap();
        assert_eq!(Settings::load(&config), (Settings::default(), None));
    }

    #[test]
    fn a_broken_file_gives_the_defaults_and_a_warning() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(temp.path()), "language = \"tr").unwrap();
        let (settings, warning) = Settings::load(temp.path());
        assert_eq!(settings, Settings::default());
        let warning = warning.unwrap();
        assert!(warning.starts_with("warning: "), "{warning}");
        assert!(warning.contains(FILE_NAME), "{warning}");

        std::fs::write(settings_path(temp.path()), "language = 5").unwrap();
        let (settings, warning) = Settings::load(temp.path());
        assert_eq!(settings, Settings::default());
        assert!(warning.is_some());
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(temp.path()), "language = \"tr").unwrap();
        let settings = Settings {
            language: Some("en".into()),
        };
        let error = settings.save(temp.path()).unwrap_err();
        assert!(error.starts_with("error: "), "{error}");
        assert_eq!(
            std::fs::read_to_string(settings_path(temp.path())).unwrap(),
            "language = \"tr"
        );
    }

    #[test]
    fn an_unknown_language_gives_the_default_and_a_warning() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(temp.path()), "language = \"xx\"\n").unwrap();
        let (settings, warning) = Settings::load(temp.path());
        assert_eq!(settings, Settings::default());
        assert!(warning.unwrap().contains("\"xx\""));
    }

    #[test]
    fn unknown_keys_are_tolerated_and_kept_when_saving() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            settings_path(temp.path()),
            "language = \"en\"\ntheme = \"dark\"\n\n[future]\nlevel = 3\n",
        )
        .unwrap();
        let (settings, warning) = Settings::load(temp.path());
        assert_eq!(settings.language.as_deref(), Some("en"));
        assert_eq!(warning, None);

        Settings {
            language: Some("tr".into()),
        }
        .save(temp.path())
        .unwrap();
        let saved: toml::Table = std::fs::read_to_string(settings_path(temp.path()))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(saved["language"].as_str(), Some("tr"));
        assert_eq!(saved["theme"].as_str(), Some("dark"));
        assert_eq!(saved["future"]["level"].as_integer(), Some(3));
    }
}

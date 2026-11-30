//! Identifiers of saved sessions.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The identifier of a saved session.
///
/// New ids are lowercase UUIDs of version 7, for example
/// `0192f0c4-6b1e-7c3a-9d2f-5e8a1b4c7d90`. Version 7 starts with the creation
/// time in milliseconds, so ids sort in the order the sessions were created,
/// and a list ordered by id is ordered by age.
///
/// In JSON an id is a plain string. Deserialising does not check the format,
/// so that an id written by a future version of yular in a different format
/// can still be read and passed around.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    /// A new, unique id for a session created now.
    pub fn generate() -> Self {
        // `now_v7` keeps ids generated within the same millisecond in order
        // too, using a counter in the bits after the timestamp.
        Self(uuid::Uuid::now_v7().hyphenated().to_string())
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SessionId {
    type Err = ParseSessionIdError;

    /// Parses a complete id, as typed by a user or read from a file.
    ///
    /// Any UUID spelling is accepted (upper case, with or without hyphens)
    /// and turned into the lowercase hyphenated form that yular stores, so
    /// that the same session never has two spellings. A shortened id is not
    /// an id; the session store resolves those.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let uuid = uuid::Uuid::try_parse(text.trim()).map_err(|_| ParseSessionIdError {
            input: text.to_owned(),
        })?;
        Ok(Self(uuid.hyphenated().to_string()))
    }
}

/// The text given to [`SessionId::from_str`] is not a session id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSessionIdError {
    input: String,
}

impl fmt::Display for ParseSessionIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a session id (expected a UUID such as 0192f0c4-6b1e-7c3a-9d2f-5e8a1b4c7d90)",
            self.input
        )
    }
}

impl std::error::Error for ParseSessionIdError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_lowercase_version_7_uuids() {
        let id = SessionId::generate();
        let uuid = uuid::Uuid::parse_str(id.as_str()).unwrap();
        assert_eq!(uuid.get_version_num(), 7);
        assert_eq!(id.as_str(), id.as_str().to_lowercase());
        assert_eq!(id.as_str().len(), 36);
    }

    #[test]
    fn generated_ids_sort_by_creation_time() {
        let ids: Vec<SessionId> = (0..1000).map(|_| SessionId::generate()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn parsing_normalises_the_spelling() {
        let id: SessionId = "0192F0C46B1E7C3A9D2F5E8A1B4C7D90".parse().unwrap();
        assert_eq!(id.as_str(), "0192f0c4-6b1e-7c3a-9d2f-5e8a1b4c7d90");
        assert_eq!(id.to_string(), id.as_str());
        assert!("0192f0c4".parse::<SessionId>().is_err());
        assert!("".parse::<SessionId>().is_err());
    }

    #[test]
    fn ids_are_plain_strings_in_json() {
        let id: SessionId = "0192f0c4-6b1e-7c3a-9d2f-5e8a1b4c7d90".parse().unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"0192f0c4-6b1e-7c3a-9d2f-5e8a1b4c7d90\"");
        assert_eq!(serde_json::from_str::<SessionId>(&json).unwrap(), id);
    }
}

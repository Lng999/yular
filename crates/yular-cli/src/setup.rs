//! Turning the command line and the environment into a provider and a
//! working directory.
//!
//! Nothing here reads the process environment directly: it is passed in as an
//! [`Environment`] value. That keeps these functions easy to test, and tests
//! cannot interfere with each other by changing shared global state.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use yular_providers::{AnthropicProvider, OpenAiProvider, Provider};

/// The model providers yular can talk to.
// The variants have plain comments, not doc comments, because clap would show
// doc comments in `--help`, and all help text lives in the `text` module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ProviderKind {
    // Anthropic's Messages API.
    Anthropic,
    // OpenAI's Responses API.
    #[value(name = "openai")]
    OpenAi,
}

impl ProviderKind {
    /// The name used on the command line.
    pub fn name(self) -> &'static str {
        match self {
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::OpenAi => "openai",
        }
    }

    /// The environment variable that holds this provider's API key.
    pub fn api_key_var(self) -> &'static str {
        match self {
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            ProviderKind::OpenAi => "OPENAI_API_KEY",
        }
    }

    /// The environment variable that can point this provider at another server.
    pub fn base_url_var(self) -> &'static str {
        match self {
            ProviderKind::Anthropic => "ANTHROPIC_BASE_URL",
            ProviderKind::OpenAi => "OPENAI_BASE_URL",
        }
    }
}

/// The environment variables yular cares about, captured once at startup.
#[derive(Default)]
pub struct Environment {
    variables: HashMap<String, String>,
}

impl Environment {
    /// Reads the relevant variables from the real process environment.
    pub fn from_process() -> Self {
        let names = [ProviderKind::Anthropic, ProviderKind::OpenAi]
            .into_iter()
            .flat_map(|kind| [kind.api_key_var(), kind.base_url_var()]);
        let variables = names
            .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
            .collect();
        Self { variables }
    }

    /// Builds an environment from name/value pairs, for tests.
    #[cfg(test)]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let variables = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Self { variables }
    }

    /// The value of a variable. A variable set to an empty string counts as
    /// not set, because `export ANTHROPIC_API_KEY=` almost always means
    /// "turn this off", not "use an empty key".
    fn get(&self, name: &str) -> Option<&str> {
        self.variables
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }
}

/// Which provider to use and how to reach it.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderChoice {
    /// The provider.
    pub kind: ProviderKind,
    /// The API key. Never printed: see the `Debug` implementation below.
    pub api_key: String,
    /// Another server to talk to instead of the public API, if set.
    pub base_url: Option<String>,
}

// Written by hand instead of derived, so that a debug print or a failing test
// can never show the API key.
impl fmt::Debug for ProviderChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderChoice")
            .field("kind", &self.kind)
            .field("api_key", &"<hidden>")
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// Why yular could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    /// No provider was requested and no API key is set at all.
    NoApiKey,
    /// The requested provider has no API key set.
    MissingApiKey(ProviderKind),
    /// The current directory could not be read (for example, it was deleted).
    NoCurrentDirectory(String),
    /// The directory given with `--cwd` does not exist or is not a directory.
    NotADirectory(PathBuf),
}

/// Picks the provider: the one requested, or else the first whose key is set.
pub fn choose_provider(
    requested: Option<ProviderKind>,
    env: &Environment,
) -> Result<ProviderChoice, SetupError> {
    let kind = match requested {
        Some(kind) => kind,
        None => [ProviderKind::Anthropic, ProviderKind::OpenAi]
            .into_iter()
            .find(|kind| env.get(kind.api_key_var()).is_some())
            .ok_or(SetupError::NoApiKey)?,
    };
    let api_key = env
        .get(kind.api_key_var())
        .ok_or(SetupError::MissingApiKey(kind))?;
    Ok(ProviderChoice {
        kind,
        api_key: api_key.to_owned(),
        base_url: env.get(kind.base_url_var()).map(normalize_base_url),
    })
}

/// Brings a base URL from the environment into the form the provider clients
/// expect: no trailing slash and no `/v1` at the end (they add `/v1/...`
/// themselves).
///
/// OpenAI's own tools document `OPENAI_BASE_URL` with the `/v1` included
/// (`https://api.openai.com/v1`), while Anthropic's leave it out. Accepting
/// both spellings means a value copied from either provider's documentation
/// works, instead of producing requests to `/v1/v1/...`.
fn normalize_base_url(url: &str) -> String {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix("/v1").unwrap_or(url);
    url.trim_end_matches('/').to_owned()
}

/// Creates the client for the chosen provider.
pub fn build_provider(choice: &ProviderChoice) -> Arc<dyn Provider> {
    match choice.kind {
        ProviderKind::Anthropic => {
            let mut provider = AnthropicProvider::new(choice.api_key.clone());
            if let Some(url) = &choice.base_url {
                provider = provider.with_base_url(url.clone());
            }
            Arc::new(provider)
        }
        ProviderKind::OpenAi => {
            let mut provider = OpenAiProvider::new(choice.api_key.clone());
            if let Some(url) = &choice.base_url {
                provider = provider.with_base_url(url.clone());
            }
            Arc::new(provider)
        }
    }
}

/// Works out the absolute working directory from `--cwd` (if given), relative
/// to `current_dir`, and checks that it is a directory.
pub fn resolve_cwd(requested: Option<&Path>, current_dir: &Path) -> Result<PathBuf, SetupError> {
    let path = match requested {
        // `join` keeps an absolute `requested` path as it is.
        Some(requested) => current_dir.join(requested),
        None => current_dir.to_path_buf(),
    };
    if !path.is_dir() {
        return Err(SetupError::NotADirectory(path));
    }
    // Rebuilding the path from its components drops `.` parts, so `-C .`
    // gives `/home/me/project` rather than `/home/me/project/.`. `..` is kept:
    // removing it correctly would require following symbolic links.
    Ok(path.components().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_is_preferred_when_both_keys_are_set() {
        let env =
            Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key"), ("OPENAI_API_KEY", "o-key")]);
        let choice = choose_provider(None, &env).unwrap();
        assert_eq!(choice.kind, ProviderKind::Anthropic);
        assert_eq!(choice.api_key, "a-key");
        assert_eq!(choice.base_url, None);
    }

    #[test]
    fn openai_is_used_when_only_its_key_is_set() {
        let env = Environment::from_pairs(&[("OPENAI_API_KEY", "o-key")]);
        assert_eq!(
            choose_provider(None, &env).unwrap().kind,
            ProviderKind::OpenAi
        );
    }

    #[test]
    fn an_empty_key_counts_as_not_set() {
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", ""), ("OPENAI_API_KEY", "o")]);
        assert_eq!(
            choose_provider(None, &env).unwrap().kind,
            ProviderKind::OpenAi
        );
    }

    #[test]
    fn no_keys_at_all_is_an_error() {
        let env = Environment::from_pairs(&[]);
        assert_eq!(choose_provider(None, &env), Err(SetupError::NoApiKey));
    }

    #[test]
    fn the_requested_provider_wins_over_the_default_order() {
        let env =
            Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key"), ("OPENAI_API_KEY", "o-key")]);
        let choice = choose_provider(Some(ProviderKind::OpenAi), &env).unwrap();
        assert_eq!(choice.kind, ProviderKind::OpenAi);
        assert_eq!(choice.api_key, "o-key");
    }

    #[test]
    fn a_requested_provider_without_a_key_is_an_error() {
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key")]);
        assert_eq!(
            choose_provider(Some(ProviderKind::OpenAi), &env),
            Err(SetupError::MissingApiKey(ProviderKind::OpenAi))
        );
    }

    #[test]
    fn the_base_url_of_the_chosen_provider_is_used() {
        let env = Environment::from_pairs(&[
            ("OPENAI_API_KEY", "o-key"),
            ("OPENAI_BASE_URL", "http://localhost:8080"),
            ("ANTHROPIC_BASE_URL", "http://elsewhere"),
        ]);
        let choice = choose_provider(None, &env).unwrap();
        assert_eq!(choice.base_url.as_deref(), Some("http://localhost:8080"));
    }

    #[test]
    fn a_base_url_may_end_in_v1_or_a_slash() {
        for url in [
            "http://localhost:8080",
            "http://localhost:8080/",
            "http://localhost:8080/v1",
            "http://localhost:8080/v1/",
        ] {
            let env = Environment::from_pairs(&[("OPENAI_API_KEY", "k"), ("OPENAI_BASE_URL", url)]);
            let choice = choose_provider(None, &env).unwrap();
            assert_eq!(
                choice.base_url.as_deref(),
                Some("http://localhost:8080"),
                "{url}"
            );
        }
        // Only a final `/v1` is removed; a proxy path before it is kept.
        assert_eq!(
            normalize_base_url("https://proxy.example/openai/v1"),
            "https://proxy.example/openai"
        );
    }

    #[test]
    fn the_api_key_never_appears_in_debug_output() {
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "super-secret")]);
        let choice = choose_provider(None, &env).unwrap();
        assert!(!format!("{choice:?}").contains("super-secret"));
    }

    #[test]
    fn the_built_provider_matches_the_choice() {
        let choice = ProviderChoice {
            kind: ProviderKind::OpenAi,
            api_key: "k".into(),
            base_url: Some("http://localhost:1".into()),
        };
        assert_eq!(build_provider(&choice).id(), "openai");
    }

    #[test]
    fn without_cwd_the_current_directory_is_used() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve_cwd(None, dir.path()).unwrap(), dir.path());
    }

    #[test]
    fn a_relative_cwd_is_resolved_against_the_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let resolved = resolve_cwd(Some(Path::new("./sub/.")), dir.path()).unwrap();
        assert_eq!(resolved, dir.path().join("sub"));
        assert!(resolved.is_absolute());
    }

    #[test]
    fn an_absolute_cwd_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_cwd(Some(other.path()), dir.path()).unwrap(),
            other.path()
        );
    }

    #[test]
    fn a_missing_directory_or_a_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "x").unwrap();
        assert!(matches!(
            resolve_cwd(Some(Path::new("missing")), dir.path()),
            Err(SetupError::NotADirectory(_))
        ));
        assert!(matches!(
            resolve_cwd(Some(Path::new("file.txt")), dir.path()),
            Err(SetupError::NotADirectory(_))
        ));
    }
}

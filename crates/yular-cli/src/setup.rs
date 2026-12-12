//! Turning the command line and the environment into a provider and a
//! working directory.
//!
//! Nothing here reads the process environment directly: it is passed in as an
//! [`Environment`] value. That keeps these functions easy to test, and tests
//! cannot interfere with each other by changing shared global state. The
//! stored ChatGPT sign-in is passed in the same way, as a [`StoredSignIn`].

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use yular_providers::anthropic::subscription;
use yular_providers::openai::OpenAiCredentials;
use yular_providers::openai::chatgpt::{
    ChatGptSession, CredentialStore, Endpoints, SignInState, StoreError,
};
use yular_providers::{AnthropicProvider, OpenAiProvider, Provider};

use crate::text;

/// Environment variables that only debug builds read, so the end-to-end
/// tests can point the sign-in at a local mock server and keep it away from
/// the real configuration directory and browser.
///
/// The module, and every line that reads these variables, is compiled only
/// into debug builds (`#[cfg(debug_assertions)]`). A release binary does not
/// contain the code at all, so setting the variables cannot redirect a real
/// user's sign-in: they are a testing aid, not a feature.
#[cfg(debug_assertions)]
pub mod test_overrides {
    /// Replaces the per-user configuration directory.
    pub const CONFIG_DIR: &str = "YULAR_TEST_CONFIG_DIR";
    /// Replaces the per-user data directory.
    pub const DATA_DIR: &str = "YULAR_TEST_DATA_DIR";
    /// Replaces `https://auth.openai.com`.
    pub const OPENAI_ISSUER: &str = "YULAR_TEST_OPENAI_ISSUER";
    /// Replaces `https://api.openai.com/v1` for requests made with a sign-in.
    pub const OPENAI_API_BASE: &str = "YULAR_TEST_OPENAI_API_BASE";
    /// Replaces all Claude subscription endpoints with one local mock base.
    pub const ANTHROPIC_OAUTH_BASE: &str = "YULAR_TEST_ANTHROPIC_OAUTH_BASE";
    /// When set, `yular login` does not open a browser.
    pub const NO_BROWSER: &str = "YULAR_TEST_NO_BROWSER";
    /// Replaces the first wait before retrying a failed model call, in
    /// milliseconds, so tests of temporary errors do not wait for seconds.
    pub const RETRY_DELAY_MS: &str = "YULAR_TEST_RETRY_DELAY_MS";

    /// All of them.
    pub const ALL: [&str; 7] = [
        CONFIG_DIR,
        DATA_DIR,
        ANTHROPIC_OAUTH_BASE,
        OPENAI_ISSUER,
        OPENAI_API_BASE,
        NO_BROWSER,
        RETRY_DELAY_MS,
    ];
}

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
        let read = |name: &str| Some((name.to_owned(), std::env::var(name).ok()?));
        let names = [ProviderKind::Anthropic, ProviderKind::OpenAi]
            .into_iter()
            .flat_map(|kind| [kind.api_key_var(), kind.base_url_var()]);
        // Release builds do not contain this line, so they never even read
        // the testing variables.
        #[cfg(debug_assertions)]
        let names = names.chain(test_overrides::ALL);
        let variables = names.filter_map(read).collect();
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
    pub fn get(&self, name: &str) -> Option<&str> {
        self.variables
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }
}

/// Where the ChatGPT sign-in is stored: the per-user configuration
/// directory for yular, such as `~/.config/yular` on Linux,
/// `~/Library/Application Support/yular` on macOS and
/// `%APPDATA%\\yular` on Windows. `None` if the system has no such directory.
pub fn credential_store(env: &Environment) -> Option<CredentialStore> {
    #[cfg(debug_assertions)]
    if let Some(dir) = env.get(test_overrides::CONFIG_DIR) {
        return Some(CredentialStore::new(dir));
    }
    // Release builds have no test overrides, so they do not look at `env`.
    #[cfg(not(debug_assertions))]
    let _ = env;
    Some(CredentialStore::new(dirs::config_dir()?.join("yular")))
}

/// Where the sign-in and its model requests go: OpenAI's real servers,
/// except in the end-to-end tests of a debug build.
pub fn sign_in_endpoints(env: &Environment) -> Endpoints {
    #[cfg(debug_assertions)]
    if let (Some(issuer), Some(api_base)) = (
        env.get(test_overrides::OPENAI_ISSUER),
        env.get(test_overrides::OPENAI_API_BASE),
    ) {
        return Endpoints::custom(issuer, api_base);
    }
    #[cfg(not(debug_assertions))]
    let _ = env;
    Endpoints::production()
}

/// The subscription uses its own file alongside ChatGPT's credentials.
pub fn subscription_store(env: &Environment) -> Option<subscription::CredentialStore> {
    Some(subscription::CredentialStore::new(
        credential_store(env)?.credentials_path().parent()?,
    ))
}

/// Production endpoints except for debug-only loopback test overrides.
pub fn subscription_endpoints(env: &Environment) -> subscription::Endpoints {
    #[cfg(debug_assertions)]
    if let Some(base) = env.get(test_overrides::ANTHROPIC_OAUTH_BASE) {
        return subscription::Endpoints::custom(
            format!("{base}/authorize"),
            format!("{base}/token"),
            base,
        );
    }
    #[cfg(not(debug_assertions))]
    let _ = env;
    subscription::Endpoints::production()
}

/// Subscription state, read without contacting the service or refreshing.
#[derive(Debug, Clone)]
pub enum StoredSubscription {
    /// No yular-owned login is stored.
    Missing,
    /// A login which can supply refreshed tokens.
    Usable(subscription::SubscriptionSession),
    /// Only reported if these credentials would be used.
    Unreadable(String),
}
impl StoredSubscription {
    pub fn load(env: &Environment) -> Self {
        let Some(store) = subscription_store(env) else {
            return Self::Missing;
        };
        match subscription::SubscriptionSession::load(store, subscription_endpoints(env)) {
            Ok(Some(session)) => Self::Usable(session),
            Ok(None) => Self::Missing,
            Err(error) => Self::Unreadable(text::subscription_store_error(&error)),
        }
    }
}

/// How model calls are retried: the core's defaults, except that the
/// end-to-end tests of a debug build shorten the waits.
pub fn retry_policy(env: &Environment) -> yular_core::RetryPolicy {
    #[cfg(debug_assertions)]
    if let Some(millis) = env
        .get(test_overrides::RETRY_DELAY_MS)
        .and_then(|value| value.parse::<u64>().ok())
    {
        let delay = std::time::Duration::from_millis(millis);
        return yular_core::RetryPolicy {
            base_delay: delay,
            max_delay: delay,
            ..yular_core::RetryPolicy::default()
        };
    }
    #[cfg(not(debug_assertions))]
    let _ = env;
    yular_core::RetryPolicy::default()
}

/// Whether `yular login` should open the browser. Always, except in the
/// end-to-end tests of a debug build, which play the browser themselves.
#[cfg(debug_assertions)]
pub fn opens_browser(env: &Environment) -> bool {
    env.get(test_overrides::NO_BROWSER).is_none()
}

/// Whether `yular login` should open the browser: always, in a release
/// build.
#[cfg(not(debug_assertions))]
pub fn opens_browser(_env: &Environment) -> bool {
    true
}

/// What is stored of a ChatGPT sign-in, as far as choosing credentials is
/// concerned.
#[derive(Debug, Clone)]
pub enum StoredSignIn {
    /// Nothing usable is stored: never signed in, or signed out.
    Missing,
    /// Signed in, but yular was not allowed to use the ChatGPT plan.
    PlanUsageNotGranted,
    /// The credentials file could not be read.
    Unreadable(String),
    /// A sign-in that can be used.
    Usable(ChatGptSession),
}

impl StoredSignIn {
    /// Looks at the stored sign-in. Reading a small file is cheap, and any
    /// problem is only reported if the sign-in turns out to be needed.
    pub fn load(store: Option<&CredentialStore>, endpoints: Endpoints) -> Self {
        let Some(store) = store else {
            return StoredSignIn::Missing;
        };
        // `store_error` shows the file's path with `~` for the home
        // directory, like every other line yular prints.
        let unreadable = |error: StoreError| StoredSignIn::Unreadable(text::store_error(&error));
        match store.summary() {
            Err(error) => return unreadable(error),
            Ok(Some(summary)) if summary.state == SignInState::PlanUsageNotGranted => {
                return StoredSignIn::PlanUsageNotGranted;
            }
            Ok(_) => {}
        }
        match ChatGptSession::load(store.clone(), endpoints) {
            Ok(Some(session)) => StoredSignIn::Usable(session),
            Ok(None) => StoredSignIn::Missing,
            Err(error) => unreadable(error),
        }
    }
}

/// How the chosen provider is authenticated.
#[derive(Clone)]
pub enum Credentials {
    /// An API key from the environment.
    ApiKey(String),
    /// The stored ChatGPT sign-in (OpenAI only).
    ChatGptSignIn(ChatGptSession),
    /// A yular-owned Claude subscription sign-in.
    ClaudeSignIn(subscription::SubscriptionSession),
}

// Written by hand instead of derived, so that a debug print or a failing test
// can never show the API key.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Credentials::ClaudeSignIn(session) => {
                f.debug_tuple("ClaudeSignIn").field(session).finish()
            }
            Credentials::ApiKey(_) => f.write_str("ApiKey(<hidden>)"),
            Credentials::ChatGptSignIn(session) => {
                f.debug_tuple("ChatGptSignIn").field(session).finish()
            }
        }
    }
}

/// The kind of credentials in use, for choosing the wording of messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// The API key of this provider.
    ApiKey(ProviderKind),
    /// A ChatGPT sign-in.
    ChatGptSignIn,
    /// An unsanctioned Claude subscription sign-in.
    ClaudeSignIn,
}

impl From<ProviderKind> for CredentialKind {
    fn from(kind: ProviderKind) -> Self {
        CredentialKind::ApiKey(kind)
    }
}

/// Which provider to use and how to reach it.
#[derive(Clone, Debug)]
pub struct ProviderChoice {
    /// The provider.
    pub kind: ProviderKind,
    /// How to authenticate. Never printed: see the `Debug` implementation of
    /// [`Credentials`].
    pub credentials: Credentials,
    /// Another server to talk to instead of the public API, if set. Applies
    /// to API keys only.
    pub base_url: Option<String>,
}

impl ProviderChoice {
    /// The API key, if the credentials are one. Only the tests need it.
    #[cfg(test)]
    pub fn api_key(&self) -> Option<&str> {
        match &self.credentials {
            Credentials::ApiKey(key) => Some(key),
            Credentials::ChatGptSignIn(_) | Credentials::ClaudeSignIn(_) => None,
        }
    }

    /// The kind of credentials, for messages.
    pub fn credential_kind(&self) -> CredentialKind {
        match self.credentials {
            Credentials::ApiKey(_) => CredentialKind::ApiKey(self.kind),
            Credentials::ChatGptSignIn(_) => CredentialKind::ChatGptSignIn,
            Credentials::ClaudeSignIn(_) => CredentialKind::ClaudeSignIn,
        }
    }
}

/// Why yular could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    /// No provider was requested and there are no credentials at all.
    NoApiKey,
    /// The requested provider has neither an API key nor a usable sign-in.
    MissingApiKey(ProviderKind),
    /// The stored ChatGPT sign-in does not allow using the ChatGPT plan.
    SignInNotUsable,
    /// The stored ChatGPT sign-in could not be read.
    SignInUnreadable(String),
    /// The stored Claude subscription sign-in could not be read.
    SubscriptionUnreadable(String),
    /// There is no per-user configuration directory to keep a sign-in in.
    NoConfigDirectory,
    /// The current directory could not be read (for example, it was deleted).
    NoCurrentDirectory(String),
    /// The directory given with `--cwd` does not exist or is not a directory.
    NotADirectory(PathBuf),
}

/// Picks the provider and its credentials.
///
/// With `--provider`, its API key wins over its stored sign-in. Without it,
/// the order is Anthropic key, OpenAI key, ChatGPT sign-in, Claude sign-in;
/// adding the Claude route preserves the previous defaults.
pub fn choose_provider(
    requested: Option<ProviderKind>,
    env: &Environment,
    sign_in: &StoredSignIn,
    subscription: &StoredSubscription,
) -> Result<ProviderChoice, SetupError> {
    let kind = match requested {
        Some(kind) => kind,
        None => [ProviderKind::Anthropic, ProviderKind::OpenAi]
            .into_iter()
            .find(|kind| env.get(kind.api_key_var()).is_some())
            .map(Ok)
            .unwrap_or_else(|| match sign_in {
                StoredSignIn::Missing => match subscription {
                    StoredSubscription::Missing => Err(SetupError::NoApiKey),
                    _ => Ok(ProviderKind::Anthropic),
                },
                // A sign-in exists, so the user meant to use it: say what is
                // wrong with it rather than "no API key".
                _ => Ok(ProviderKind::OpenAi),
            })?,
    };
    let credentials = match (env.get(kind.api_key_var()), kind) {
        (Some(key), _) => Credentials::ApiKey(key.to_owned()),
        (None, ProviderKind::Anthropic) => match subscription {
            StoredSubscription::Usable(session) => Credentials::ClaudeSignIn(session.clone()),
            StoredSubscription::Missing => return Err(SetupError::MissingApiKey(kind)),
            StoredSubscription::Unreadable(reason) => {
                return Err(SetupError::SubscriptionUnreadable(reason.clone()));
            }
        },
        (None, ProviderKind::OpenAi) => match sign_in {
            StoredSignIn::Usable(session) => Credentials::ChatGptSignIn(session.clone()),
            StoredSignIn::Missing => return Err(SetupError::MissingApiKey(kind)),
            StoredSignIn::PlanUsageNotGranted => return Err(SetupError::SignInNotUsable),
            StoredSignIn::Unreadable(reason) => {
                return Err(SetupError::SignInUnreadable(reason.clone()));
            }
        },
    };
    Ok(ProviderChoice {
        kind,
        credentials,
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
    match (choice.kind, &choice.credentials) {
        (ProviderKind::Anthropic, Credentials::ApiKey(key)) => {
            let mut provider = AnthropicProvider::new(key.clone());
            if let Some(url) = &choice.base_url {
                provider = provider.with_base_url(url.clone());
            }
            Arc::new(provider)
        }
        (ProviderKind::OpenAi, Credentials::ApiKey(key)) => {
            let mut provider = OpenAiProvider::new(key.clone());
            if let Some(url) = &choice.base_url {
                provider = provider.with_base_url(url.clone());
            }
            Arc::new(provider)
        }
        (_, Credentials::ClaudeSignIn(session)) => {
            Arc::new(AnthropicProvider::with_subscription(session.clone()))
        }
        // `choose_provider` only picks a ChatGPT sign-in for OpenAI. The sign-in
        // always talks to the endpoint its docs prescribe, so
        // `OPENAI_BASE_URL` does not apply.
        (_, Credentials::ChatGptSignIn(session)) => Arc::new(OpenAiProvider::with_credentials(
            OpenAiCredentials::ChatGpt(session.clone()),
        )),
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

/// Explicit directories for the session, sharing the auth testing boundary.
pub fn yular_dirs(env: &Environment) -> Option<yular_core::YularDirs> {
    #[cfg(debug_assertions)]
    let config_dir = env.get(test_overrides::CONFIG_DIR).map(PathBuf::from);
    #[cfg(not(debug_assertions))]
    let config_dir: Option<PathBuf> = None;
    #[cfg(debug_assertions)]
    let data_dir = env.get(test_overrides::DATA_DIR).map(PathBuf::from);
    #[cfg(not(debug_assertions))]
    let data_dir: Option<PathBuf> = None;
    #[cfg(not(debug_assertions))]
    let _ = env;
    Some(yular_core::YularDirs {
        config_dir: config_dir.or_else(|| Some(dirs::config_dir()?.join("yular")))?,
        data_dir: data_dir.or_else(|| Some(dirs::data_local_dir()?.join("yular")))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_is_preferred_when_both_keys_are_set() {
        let env =
            Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key"), ("OPENAI_API_KEY", "o-key")]);
        let choice = choose_provider(
            None,
            &env,
            &StoredSignIn::Missing,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert_eq!(choice.kind, ProviderKind::Anthropic);
        assert_eq!(choice.api_key(), Some("a-key"));
        assert_eq!(choice.base_url, None);
    }

    #[test]
    fn openai_is_used_when_only_its_key_is_set() {
        let env = Environment::from_pairs(&[("OPENAI_API_KEY", "o-key")]);
        assert_eq!(
            choose_provider(
                None,
                &env,
                &StoredSignIn::Missing,
                &StoredSubscription::Missing
            )
            .unwrap()
            .kind,
            ProviderKind::OpenAi
        );
    }

    #[test]
    fn an_empty_key_counts_as_not_set() {
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", ""), ("OPENAI_API_KEY", "o")]);
        assert_eq!(
            choose_provider(
                None,
                &env,
                &StoredSignIn::Missing,
                &StoredSubscription::Missing
            )
            .unwrap()
            .kind,
            ProviderKind::OpenAi
        );
    }

    #[test]
    fn no_keys_at_all_is_an_error() {
        let env = Environment::from_pairs(&[]);
        assert_eq!(
            choose_provider(
                None,
                &env,
                &StoredSignIn::Missing,
                &StoredSubscription::Missing
            )
            .unwrap_err(),
            SetupError::NoApiKey
        );
    }

    #[test]
    fn the_requested_provider_wins_over_the_default_order() {
        let env =
            Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key"), ("OPENAI_API_KEY", "o-key")]);
        let choice = choose_provider(
            Some(ProviderKind::OpenAi),
            &env,
            &StoredSignIn::Missing,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert_eq!(choice.kind, ProviderKind::OpenAi);
        assert_eq!(choice.api_key(), Some("o-key"));
    }

    #[test]
    fn a_requested_provider_without_a_key_is_an_error() {
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key")]);
        assert_eq!(
            choose_provider(
                Some(ProviderKind::OpenAi),
                &env,
                &StoredSignIn::Missing,
                &StoredSubscription::Missing
            )
            .unwrap_err(),
            SetupError::MissingApiKey(ProviderKind::OpenAi)
        );
    }

    #[test]
    fn the_base_url_of_the_chosen_provider_is_used() {
        let env = Environment::from_pairs(&[
            ("OPENAI_API_KEY", "o-key"),
            ("OPENAI_BASE_URL", "http://localhost:8080"),
            ("ANTHROPIC_BASE_URL", "http://elsewhere"),
        ]);
        let choice = choose_provider(
            None,
            &env,
            &StoredSignIn::Missing,
            &StoredSubscription::Missing,
        )
        .unwrap();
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
            let choice = choose_provider(
                None,
                &env,
                &StoredSignIn::Missing,
                &StoredSubscription::Missing,
            )
            .unwrap();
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
        let choice = choose_provider(
            None,
            &env,
            &StoredSignIn::Missing,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert!(!format!("{choice:?}").contains("super-secret"));
    }

    #[test]
    fn the_built_provider_matches_the_choice() {
        let choice = ProviderChoice {
            kind: ProviderKind::OpenAi,
            credentials: Credentials::ApiKey("k".into()),
            base_url: Some("http://localhost:1".into()),
        };
        assert_eq!(build_provider(&choice).id(), "openai");
    }

    /// A store holding a sign-in, written the way yular writes it, with or
    /// without the ChatGPT plan permission.
    fn stored_sign_in(dir: &Path, plan_usage: bool) -> StoredSignIn {
        let scopes = if plan_usage {
            vec!["openid", "chatgpt.tokens.use.direct"]
        } else {
            vec!["openid"]
        };
        let file = serde_json::json!({
            "version": 1,
            "openai_chatgpt": {
                "issuer": "https://auth.example", "subject": "s",
                "email": "user@example.com", "client_id": "oaiapp_x",
                "tokens": {
                    "id_token": "i", "access_token": "a", "refresh_token": "r",
                    "token_type": "Bearer", "expires_in": 3600,
                    "scopes": scopes, "saved_at": 0,
                }
            }
        });
        let store = CredentialStore::new(dir);
        std::fs::write(store.credentials_path(), file.to_string()).unwrap();
        StoredSignIn::load(Some(&store), Endpoints::production())
    }

    #[test]
    fn without_keys_a_stored_sign_in_selects_openai() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = stored_sign_in(dir.path(), true);
        let choice = choose_provider(
            None,
            &Environment::from_pairs(&[]),
            &sign_in,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert_eq!(choice.kind, ProviderKind::OpenAi);
        assert_eq!(choice.credential_kind(), CredentialKind::ChatGptSignIn);
        assert_eq!(choice.api_key(), None);
        assert_eq!(build_provider(&choice).default_model(), "gpt-6.2-sol");
    }

    #[test]
    fn api_keys_come_before_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = stored_sign_in(dir.path(), true);

        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key")]);
        let choice = choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).unwrap();
        assert_eq!(
            choice.credential_kind(),
            CredentialKind::ApiKey(ProviderKind::Anthropic)
        );

        let env = Environment::from_pairs(&[("OPENAI_API_KEY", "o-key")]);
        let choice = choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).unwrap();
        assert_eq!(
            choice.credential_kind(),
            CredentialKind::ApiKey(ProviderKind::OpenAi)
        );
        assert_eq!(choice.api_key(), Some("o-key"));

        // Also when OpenAI is requested explicitly.
        let choice = choose_provider(
            Some(ProviderKind::OpenAi),
            &env,
            &sign_in,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert_eq!(choice.api_key(), Some("o-key"));
    }

    #[test]
    fn requesting_openai_without_a_key_uses_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = stored_sign_in(dir.path(), true);
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a-key")]);
        let choice = choose_provider(
            Some(ProviderKind::OpenAi),
            &env,
            &sign_in,
            &StoredSubscription::Missing,
        )
        .unwrap();
        assert_eq!(choice.credential_kind(), CredentialKind::ChatGptSignIn);
        // The sign-in never makes Anthropic usable.
        let env = Environment::from_pairs(&[]);
        assert_eq!(
            choose_provider(
                Some(ProviderKind::Anthropic),
                &env,
                &sign_in,
                &StoredSubscription::Missing
            )
            .unwrap_err(),
            SetupError::MissingApiKey(ProviderKind::Anthropic)
        );
    }

    #[test]
    fn a_sign_in_without_the_plan_permission_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = stored_sign_in(dir.path(), false);
        assert!(matches!(sign_in, StoredSignIn::PlanUsageNotGranted));
        let env = Environment::from_pairs(&[]);
        assert_eq!(
            choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).unwrap_err(),
            SetupError::SignInNotUsable
        );
        assert_eq!(
            choose_provider(
                Some(ProviderKind::OpenAi),
                &env,
                &sign_in,
                &StoredSubscription::Missing
            )
            .unwrap_err(),
            SetupError::SignInNotUsable
        );
        // An API key still works.
        let env = Environment::from_pairs(&[("OPENAI_API_KEY", "o")]);
        assert!(choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).is_ok());
    }

    #[test]
    fn an_unreadable_sign_in_is_reported_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        std::fs::write(store.credentials_path(), "not json").unwrap();
        let sign_in = StoredSignIn::load(Some(&store), Endpoints::production());
        let env = Environment::from_pairs(&[("ANTHROPIC_API_KEY", "a")]);
        assert!(choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).is_ok());
        let env = Environment::from_pairs(&[]);
        assert!(matches!(
            choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).unwrap_err(),
            SetupError::SignInUnreadable(_)
        ));
    }

    #[test]
    fn the_sign_in_ignores_the_base_url_variable() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = stored_sign_in(dir.path(), true);
        let env = Environment::from_pairs(&[("OPENAI_BASE_URL", "http://proxy.example")]);
        let choice = choose_provider(None, &env, &sign_in, &StoredSubscription::Missing).unwrap();
        // Recorded, but `build_provider` does not use it for a sign-in.
        assert_eq!(choice.base_url.as_deref(), Some("http://proxy.example"));
        assert_eq!(build_provider(&choice).id(), "openai");
    }

    /// Release builds have no test overrides. This test only runs in a
    /// release build (`cargo test --release`), where the variables must
    /// change nothing.
    #[cfg(not(debug_assertions))]
    #[test]
    fn release_builds_ignore_the_test_variables() {
        let env = Environment::from_pairs(&[
            ("YULAR_TEST_CONFIG_DIR", "/tmp/yular-test"),
            ("YULAR_TEST_OPENAI_ISSUER", "http://127.0.0.1:1"),
            ("YULAR_TEST_OPENAI_API_BASE", "http://127.0.0.1:1/v1"),
            ("YULAR_TEST_NO_BROWSER", "1"),
        ]);
        assert_eq!(sign_in_endpoints(&env), Endpoints::production());
        assert!(opens_browser(&env));
        // Only the path is computed; nothing is read.
        assert_ne!(
            credential_store(&env).unwrap().credentials_path(),
            PathBuf::from("/tmp/yular-test").join("credentials.json")
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_test_overrides_choose_the_store_and_endpoints() {
        let env = Environment::from_pairs(&[
            (test_overrides::CONFIG_DIR, "/tmp/yular-test"),
            (test_overrides::OPENAI_ISSUER, "http://127.0.0.1:1"),
            (test_overrides::OPENAI_API_BASE, "http://127.0.0.1:1/v1"),
        ]);
        assert_eq!(
            credential_store(&env).unwrap().credentials_path(),
            PathBuf::from("/tmp/yular-test").join("credentials.json")
        );
        assert_ne!(sign_in_endpoints(&env), Endpoints::production());
        assert!(opens_browser(&env));
        let env = Environment::from_pairs(&[(test_overrides::NO_BROWSER, "1")]);
        assert!(!opens_browser(&env));
        let env = Environment::from_pairs(&[]);
        assert_eq!(sign_in_endpoints(&env), Endpoints::production());
        assert!(
            credential_store(&env)
                .unwrap()
                .credentials_path()
                .ends_with(Path::new("yular").join("credentials.json"))
        );
    }

    #[test]
    fn retries_use_the_core_defaults_unless_a_debug_test_shortens_the_wait() {
        let env = Environment::from_pairs(&[]);
        assert_eq!(retry_policy(&env), yular_core::RetryPolicy::default());
        let env = Environment::from_pairs(&[("YULAR_TEST_RETRY_DELAY_MS", "0")]);
        let policy = retry_policy(&env);
        assert_eq!(
            policy.max_attempts,
            yular_core::RetryPolicy::DEFAULT_MAX_ATTEMPTS
        );
        if cfg!(debug_assertions) {
            assert_eq!(policy.base_delay, std::time::Duration::ZERO);
            assert_eq!(policy.max_delay, std::time::Duration::ZERO);
        } else {
            assert_eq!(policy, yular_core::RetryPolicy::default());
        }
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

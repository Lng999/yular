//! Everything a front end needs besides the session itself: opening and
//! reopening sessions, listing them, signing in and out, and settings.
//!
//! The line mode opens one session and exits, but the terminal interface
//! lives longer: it may sign in, switch the model or open another session
//! while it runs. So the work is done by a [`CliHost`] whose methods can be
//! called again and again, return their results instead of printing them,
//! and read credentials afresh on every call.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use yular_core::{OpenMode, SessionHandle, SessionSetup, YularDirs, start_session};
use yular_protocol::{Message, SessionId};
use yular_store::{SessionRecord, SessionStore};
use yular_tools::builtin_tools;

use crate::args::{Args, SignInProvider};
use crate::mcp::McpServers;
use crate::output::Printer;
use crate::sessions::{self, Selection};
use crate::settings::{LANGUAGES, Settings};
use crate::setup::{
    CredentialKind, Credentials, Environment, ProviderKind, SetupError, StoredSignIn,
    StoredSubscription, build_provider, choose_provider, credential_store, sign_in_endpoints,
};
use crate::{auth, text};

/// Output-token limit per model call.
const MAX_OUTPUT_TOKENS: u32 = 32_000;

/// What is settled once at startup and stays the same while the process runs.
pub struct HostSetup {
    /// The environment variables yular reads.
    pub env: Environment,
    /// Yular's own directories.
    pub dirs: YularDirs,
    /// Where sessions are saved, or kept in memory with `--ephemeral`.
    pub store: Arc<dyn SessionStore>,
    /// The canonical working directory for new sessions.
    pub cwd: PathBuf,
    /// `--max-steps`.
    pub max_steps: u32,
    /// `--yes`.
    pub allow_all: bool,
    /// `--provider`, used for new sessions that do not ask for one.
    pub provider: Option<ProviderKind>,
    /// `--model`, used for new sessions that do not ask for one.
    pub model: Option<String>,
    /// The MCP servers, started once for the whole run. Every session gets
    /// their tools, so reopening a session does not restart them.
    pub mcp: McpServers,
}

/// Which session [`CliHost::open`] opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// A new, empty session in the working directory.
    New,
    /// A saved session, named by its id or by a part of it that matches only
    /// that session (at least four characters from the start or the end).
    Resume(String),
    /// The session that was open until now, opened again, typically with
    /// another provider or model. The caller must have closed it first: sent
    /// `Command::Shutdown` and awaited `SessionHandle::closed`. Two open
    /// handles would both write to it, and the second write fails with a
    /// conflict.
    Current(SessionId),
}

/// A request to open a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    /// Which session.
    pub target: OpenTarget,
    /// The provider. Without one, a saved session keeps its own, and a new
    /// one uses `--provider` or the first provider with credentials.
    pub provider: Option<ProviderKind>,
    /// The model. Without one, a new session uses `--model` or the
    /// provider's default, and a saved session keeps its model, unless the
    /// provider changes, which needs the new provider's default.
    pub model: Option<String>,
}

/// An opened session and what the front end shows about it.
pub struct Opened {
    /// The running session.
    pub session: SessionHandle,
    /// How the provider is signed in to, for wording error messages.
    pub credentials: CredentialKind,
    /// The ChatGPT account in use, with the email address masked the way
    /// yular always prints it. `None` for every other kind of credentials.
    pub account: Option<String>,
    /// A line to show whenever the session starts, if its credentials need
    /// one: a plan sign-in says which plan pays for the requests.
    pub notice: Option<String>,
    /// The saved messages, oldest first, for showing the conversation so far.
    /// Empty for a new session, and always empty in the line mode, which
    /// does not show it.
    pub history: Vec<Message>,
}

/// Why a session could not be opened. Either way the message is ready to
/// show, worded exactly as the line mode prints it; the kind lets the
/// terminal interface suggest signing in only where that is the way out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// There are no credentials, or none for the provider asked for.
    NoCredentials(String),
    /// Anything else.
    Other(String),
}

impl OpenError {
    /// The message, as the line mode prints it.
    pub fn into_message(self) -> String {
        match self {
            OpenError::NoCredentials(message) | OpenError::Other(message) => message,
        }
    }

    /// The error for a provider that could not be chosen.
    fn setup(error: &SetupError) -> Self {
        let message = text::setup_error(error);
        match error {
            SetupError::NoApiKey | SetupError::MissingApiKey(_) => {
                OpenError::NoCredentials(message)
            }
            _ => OpenError::Other(message),
        }
    }
}

impl From<String> for OpenError {
    fn from(message: String) -> Self {
        OpenError::Other(message)
    }
}

/// Who is opening the session; the two differ in what they need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Front {
    /// The terminal interface: switching providers picks the new provider's
    /// default model, and the history is loaded for display.
    Interface,
    /// The line mode, which keeps its long-standing behaviour: switching the
    /// provider of a saved session needs `--model`, and no history is read.
    Lines,
}

/// The long-lived services of the command-line program.
pub struct CliHost {
    setup: HostSetup,
    settings: Mutex<Settings>,
    settings_warning: Option<String>,
}

impl CliHost {
    /// Takes what startup settled and reads the settings file, without
    /// creating anything.
    pub fn new(setup: HostSetup) -> Self {
        let (settings, settings_warning) = Settings::load(&setup.dirs.config_dir);
        Self {
            setup,
            settings: Mutex::new(settings),
            settings_warning,
        }
    }

    /// The canonical working directory for new sessions.
    pub fn cwd(&self) -> &Path {
        &self.setup.cwd
    }

    /// The MCP servers of this run.
    pub fn mcp(&self) -> &McpServers {
        &self.setup.mcp
    }

    /// Stops the MCP servers, for a bounded time. Call it on every way out
    /// once the sessions are closed; their tools fail from then on.
    pub async fn shutdown_mcp(&self) {
        self.setup.mcp.shutdown().await;
    }

    /// The saved sessions, newest first: those of the working directory, or
    /// all of them. The error is ready to show.
    pub async fn sessions(&self, all: bool) -> Result<Vec<SessionRecord>, String> {
        sessions::list(self.setup.store.clone(), &self.setup.cwd, all)
            .await
            .map_err(text::start_error)
    }

    /// Opens the session the command line asks for, exactly as the line mode
    /// always has: same selection, same messages, same order of checks.
    pub async fn open_line_mode(&self, args: &Args) -> Result<Opened, String> {
        let (open, record) =
            sessions::select(self.setup.store.clone(), args, &self.setup.cwd).await?;
        self.open_found(
            open,
            record,
            args.provider,
            args.model.clone(),
            Front::Lines,
        )
        .await
        .map_err(OpenError::into_message)
    }

    /// Opens the session the command line asks for, for the terminal
    /// interface: `--continue` and `--resume` select a saved session (whose
    /// history is loaded for display), and `--provider` and `--model` apply
    /// as in the line mode, except that switching a saved session to another
    /// provider without `--model` picks that provider's default model, as
    /// `/provider` does.
    pub async fn open_startup(&self, args: &Args) -> Result<Opened, OpenError> {
        let (open, record) =
            sessions::select(self.setup.store.clone(), args, &self.setup.cwd).await?;
        self.open_found(
            open,
            record,
            args.provider,
            args.model.clone(),
            Front::Interface,
        )
        .await
    }

    /// The one way sessions are opened once found: choose the provider and
    /// its credentials, and start it.
    async fn open_found(
        &self,
        open: OpenMode,
        record: Option<SessionRecord>,
        provider: Option<ProviderKind>,
        model: Option<String>,
        front: Front,
    ) -> Result<Opened, OpenError> {
        let requested = match (provider, record.as_ref()) {
            (Some(kind), _) => Some(kind),
            (None, Some(record)) => Some(match record.provider.as_str() {
                "anthropic" => ProviderKind::Anthropic,
                "openai" => ProviderKind::OpenAi,
                _ => return Err(OpenError::Other(text::UNKNOWN_PROVIDER.to_owned())),
            }),
            (None, None) => None,
        };
        // Read every time: a sign-in or sign-out may have happened since the
        // last session was opened.
        let env = &self.setup.env;
        let credential_store = credential_store(env);
        let sign_in = StoredSignIn::load(credential_store.as_ref(), sign_in_endpoints(env));
        let subscription = StoredSubscription::load(env);
        let choice = choose_provider(requested, env, &sign_in, &subscription)
            .map_err(|error| OpenError::setup(&error))?;
        let provider = build_provider(&choice);
        // The core keeps a saved session's model only for its own provider,
        // and refuses a provider change without a model.
        let model = match (model, &record) {
            (None, Some(record))
                if front == Front::Interface && record.provider != provider.id() =>
            {
                Some(provider.default_model().to_owned())
            }
            (model, _) => model,
        };
        let history = match (&open, front) {
            (OpenMode::Resume(id), Front::Interface) => {
                sessions::history(self.setup.store.clone(), id.clone()).await?
            }
            _ => Vec::new(),
        };
        let mut tools = builtin_tools();
        tools.extend(self.setup.mcp.tools());
        let session = start_session(SessionSetup {
            provider,
            tools,
            store: self.setup.store.clone(),
            dirs: self.setup.dirs.clone(),
            cwd: self.setup.cwd.clone(),
            model,
            max_output_tokens: MAX_OUTPUT_TOKENS,
            max_steps: self.setup.max_steps,
            allow_all: self.setup.allow_all,
            retry: crate::setup::retry_policy(&self.setup.env),
            compaction: yular_core::CompactionPolicy::default(),
            open,
        })
        .await
        .map_err(text::start_error)?;
        let (account, notice) = match &choice.credentials {
            Credentials::ChatGptSignIn(sign_in) => (
                sign_in.email().map(text::masked_email),
                Some(text::using_chatgpt_plan(sign_in.email())),
            ),
            Credentials::ClaudeSignIn(_) => (None, Some(text::USING_CLAUDE_SUBSCRIPTION.into())),
            Credentials::ApiKey(_) => (None, None),
        };
        Ok(Opened {
            session,
            credentials: choice.credential_kind(),
            account,
            notice,
            history,
        })
    }
}

impl CliHost {
    /// Opens a session for the terminal interface. The error is ready to
    /// show, worded exactly as the line mode words it.
    pub async fn open(&self, request: OpenRequest) -> Result<Opened, OpenError> {
        let new = request.target == OpenTarget::New;
        let selection = match request.target {
            OpenTarget::New => Selection::New,
            OpenTarget::Resume(fragment) => Selection::Fragment(fragment),
            OpenTarget::Current(id) => Selection::Exact(id),
        };
        // A saved session always names its provider, so the command line's
        // choices only matter for new sessions.
        let (provider, model) = if new {
            (
                request.provider.or(self.setup.provider),
                request.model.or_else(|| self.setup.model.clone()),
            )
        } else {
            (request.provider, request.model)
        };
        let (open, record) =
            sessions::resolve(self.setup.store.clone(), selection, &self.setup.cwd).await?;
        self.open_found(open, record, provider, model, Front::Interface)
            .await
    }

    /// Signs in through the browser, sending each line yular would print to
    /// `lines` as soon as it is complete, so the address to open shows while
    /// the sign-in waits. Returns whether it worked. Dropping the future
    /// cancels the sign-in. The Claude route always uses the local callback:
    /// pasting a code would read the process's own standard input.
    pub async fn login(
        &self,
        provider: SignInProvider,
        lines: mpsc::UnboundedSender<String>,
    ) -> bool {
        let printer = line_printer(&lines);
        let env = &self.setup.env;
        let code = match provider {
            SignInProvider::OpenAi => auth::login(env, &printer).await,
            SignInProvider::Anthropic => auth::login_anthropic(env, &printer, false).await,
        };
        code == ExitCode::SUCCESS
    }

    /// Signs out, sending each line as [`login`](Self::login) does. `forget`
    /// only applies to the ChatGPT sign-in; signing out of Claude always
    /// removes everything.
    pub async fn logout(
        &self,
        provider: SignInProvider,
        forget: bool,
        lines: mpsc::UnboundedSender<String>,
    ) -> bool {
        let printer = line_printer(&lines);
        let env = &self.setup.env;
        let code = match provider {
            SignInProvider::OpenAi => auth::logout(env, forget, &printer).await,
            SignInProvider::Anthropic => auth::logout_anthropic(env, &printer).await,
        };
        code == ExitCode::SUCCESS
    }

    /// The report of `yular auth`, line by line.
    pub fn auth_status(&self) -> Vec<String> {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        {
            let printer = line_printer(&sender);
            let _ = auth::status(&self.setup.env, &printer);
        }
        let mut lines = Vec::new();
        while let Ok(line) = receiver.try_recv() {
            lines.push(line);
        }
        lines
    }

    /// The interface language saved in the settings, if any.
    pub fn language(&self) -> Option<String> {
        self.lock_settings().language.clone()
    }

    /// The warning about the settings file read at startup, if it could not
    /// be used.
    pub fn settings_warning(&self) -> Option<&str> {
        self.settings_warning.as_deref()
    }

    /// Saves the interface language. The error is ready to show.
    pub fn save_language(&self, code: &str) -> Result<(), String> {
        if !LANGUAGES.contains(&code) {
            return Err(text::unknown_language(code, &LANGUAGES));
        }
        let mut settings = self.lock_settings();
        let mut changed = settings.clone();
        changed.language = Some(code.to_owned());
        changed.save(&self.setup.dirs.config_dir)?;
        *settings = changed;
        Ok(())
    }

    fn lock_settings(&self) -> std::sync::MutexGuard<'_, Settings> {
        // Settings are replaced whole, so a panic cannot leave half of one.
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A printer whose every finished line, on either stream, goes to `lines`.
fn line_printer(lines: &mpsc::UnboundedSender<String>) -> Printer {
    Printer::new(
        Box::new(LineSender::new(lines.clone())),
        Box::new(LineSender::new(lines.clone())),
    )
}

/// A writer that sends each line as soon as its newline arrives.
///
/// Bytes wait until a newline completes their line, so a line written in
/// pieces is still sent once and whole, and a character split across writes
/// is never cut. Flushing sends nothing, because the printer flushes after
/// every write, mid-line too. Whatever is left when the writer is dropped is
/// sent as a last line.
struct LineSender {
    buffer: Vec<u8>,
    lines: mpsc::UnboundedSender<String>,
}

impl LineSender {
    fn new(lines: mpsc::UnboundedSender<String>) -> Self {
        Self {
            buffer: Vec::new(),
            lines,
        }
    }

    fn send(&self, line: &[u8]) {
        // Nobody listening is not an error for the one writing.
        let _ = self.lines.send(String::from_utf8_lossy(line).into_owned());
    }
}

impl Write for LineSender {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        while let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            self.send(&line[..end]);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineSender {
    fn drop(&mut self) {
        if !self.buffer.is_empty() {
            self.send(&self.buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use yular_protocol::{Command, ContentBlock, Role};
    use yular_store::MemoryStore;

    use super::*;
    use crate::output::testing::Capture;
    use crate::settings::settings_path;

    const KEYS: [(&str, &str); 2] = [("ANTHROPIC_API_KEY", "a-key"), ("OPENAI_API_KEY", "o-key")];

    struct Fixture {
        _temp: tempfile::TempDir,
        config_dir: PathBuf,
        store: Arc<dyn SessionStore>,
        host: CliHost,
    }

    /// The variables, plus (in debug builds) a configuration directory of the
    /// test's own, so no test reads the real sign-ins.
    fn environment(config_dir: &Path, pairs: &[(&str, &str)]) -> Environment {
        let mut pairs = pairs.to_vec();
        #[cfg(debug_assertions)]
        pairs.push((
            crate::setup::test_overrides::CONFIG_DIR,
            config_dir.to_str().unwrap(),
        ));
        #[cfg(not(debug_assertions))]
        let _ = config_dir;
        Environment::from_pairs(&pairs)
    }

    fn fixture_with(
        pairs: &[(&str, &str)],
        provider: Option<ProviderKind>,
        model: Option<&str>,
    ) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let cwd = yular_core::normalise_canonical_path(&project.canonicalize().unwrap());
        let config_dir = temp.path().join("config");
        let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
        let host = CliHost::new(HostSetup {
            env: environment(&config_dir, pairs),
            dirs: YularDirs {
                config_dir: config_dir.clone(),
                data_dir: temp.path().join("data"),
            },
            store: store.clone(),
            cwd,
            max_steps: 5,
            allow_all: false,
            provider,
            model: model.map(str::to_owned),
            mcp: McpServers::not_started(&config_dir),
        });
        Fixture {
            _temp: temp,
            config_dir,
            store,
            host,
        }
    }

    fn fixture() -> Fixture {
        fixture_with(&KEYS, None, None)
    }

    fn request(target: OpenTarget) -> OpenRequest {
        OpenRequest {
            target,
            provider: None,
            model: None,
        }
    }

    async fn close(session: &SessionHandle) {
        session.send(Command::Shutdown).unwrap();
        session.closed().await;
    }

    fn conversation() -> Vec<Message> {
        vec![
            Message::user_text("hello"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text("hi there")],
            },
        ]
    }

    /// A closed new session whose history is [`conversation`].
    async fn saved_session(fixture: &Fixture) -> SessionId {
        let opened = fixture.host.open(request(OpenTarget::New)).await.unwrap();
        let id = opened.session.info().id.clone();
        close(&opened.session).await;
        fixture
            .store
            .append_messages(&id, 0, &conversation())
            .unwrap();
        id
    }

    #[tokio::test]
    async fn a_new_session_opens_with_the_first_provider_that_has_credentials() {
        let fixture = fixture();
        let opened = fixture.host.open(request(OpenTarget::New)).await.unwrap();
        let info = opened.session.info();
        assert_eq!(info.provider, "anthropic");
        assert_eq!(info.model, "claude-opus-5-5");
        assert!(!info.resumed);
        assert_eq!(
            opened.credentials,
            CredentialKind::ApiKey(ProviderKind::Anthropic)
        );
        assert_eq!(opened.account, None);
        assert_eq!(opened.notice, None);
        assert!(opened.history.is_empty());
        close(&opened.session).await;
    }

    #[tokio::test]
    async fn a_new_session_uses_the_command_line_choices_unless_the_request_overrides_them() {
        let fixture = fixture_with(&KEYS, Some(ProviderKind::OpenAi), Some("cli-model"));
        let opened = fixture.host.open(request(OpenTarget::New)).await.unwrap();
        assert_eq!(opened.session.info().provider, "openai");
        assert_eq!(opened.session.info().model, "cli-model");
        close(&opened.session).await;

        let opened = fixture
            .host
            .open(OpenRequest {
                target: OpenTarget::New,
                provider: Some(ProviderKind::Anthropic),
                model: Some("asked-for".into()),
            })
            .await
            .unwrap();
        assert_eq!(opened.session.info().provider, "anthropic");
        assert_eq!(opened.session.info().model, "asked-for");
        close(&opened.session).await;
    }

    #[tokio::test]
    async fn the_current_session_reopens_with_another_model_and_keeps_its_history() {
        let fixture = fixture();
        let id = saved_session(&fixture).await;
        let opened = fixture
            .host
            .open(OpenRequest {
                model: Some("claude-other".into()),
                ..request(OpenTarget::Current(id.clone()))
            })
            .await
            .unwrap();
        let info = opened.session.info();
        assert_eq!(info.id, id);
        assert_eq!(info.provider, "anthropic");
        assert_eq!(info.model, "claude-other");
        assert!(info.resumed);
        assert_eq!(info.message_count, 2);
        assert_eq!(opened.history, conversation());
        close(&opened.session).await;

        // Without a model, the saved one is kept.
        let opened = fixture
            .host
            .open(request(OpenTarget::Current(id)))
            .await
            .unwrap();
        assert_eq!(opened.session.info().model, "claude-other");
        close(&opened.session).await;
    }

    #[tokio::test]
    async fn resuming_by_a_part_of_the_id_finds_that_session_and_its_history() {
        let fixture = fixture();
        let other = fixture.host.open(request(OpenTarget::New)).await.unwrap();
        close(&other.session).await;
        let id = saved_session(&fixture).await;
        let opened = fixture
            .host
            .open(request(OpenTarget::Resume(text::short_id(&id).to_owned())))
            .await
            .unwrap();
        assert_eq!(opened.session.info().id, id);
        assert_eq!(opened.history, conversation());
        close(&opened.session).await;

        let error = fixture
            .host
            .open(request(OpenTarget::Resume("zz".into())))
            .await
            .err()
            .unwrap();
        let expected = fixture.store.resolve_id("zz").unwrap_err();
        assert_eq!(error, OpenError::Other(text::start_error(expected)));
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn without_credentials_the_error_is_the_one_the_line_mode_prints() {
        let fixture = fixture_with(&[], None, None);
        let error = fixture
            .host
            .open(request(OpenTarget::New))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error,
            OpenError::NoCredentials(text::setup_error(&SetupError::NoApiKey))
        );
        // The line mode prints the same words.
        let args = Args::parse_from(["yular"]);
        assert_eq!(
            fixture.host.open_line_mode(&args).await.err().unwrap(),
            text::setup_error(&SetupError::NoApiKey)
        );
    }

    #[test]
    fn only_missing_credentials_are_told_apart_from_other_failures() {
        assert_eq!(
            OpenError::setup(&SetupError::NoApiKey),
            OpenError::NoCredentials(text::setup_error(&SetupError::NoApiKey))
        );
        let missing = SetupError::MissingApiKey(ProviderKind::OpenAi);
        assert_eq!(
            OpenError::setup(&missing),
            OpenError::NoCredentials(text::setup_error(&missing))
        );
        let other = SetupError::SignInNotUsable;
        assert_eq!(
            OpenError::setup(&other),
            OpenError::Other(text::setup_error(&other))
        );
        assert_eq!(
            OpenError::from("error: x".to_owned()).into_message(),
            "error: x"
        );
    }

    #[tokio::test]
    async fn another_provider_without_a_model_switches_to_its_default_model() {
        let fixture = fixture();
        let id = saved_session(&fixture).await;
        let opened = fixture
            .host
            .open(OpenRequest {
                provider: Some(ProviderKind::OpenAi),
                ..request(OpenTarget::Current(id.clone()))
            })
            .await
            .unwrap();
        assert_eq!(opened.session.info().provider, "openai");
        assert_eq!(opened.session.info().model, "gpt-6.2-astra");
        assert_eq!(
            opened.credentials,
            CredentialKind::ApiKey(ProviderKind::OpenAi)
        );
        assert_eq!(opened.history, conversation());
        close(&opened.session).await;

        // The line mode keeps asking for --model, as it always has.
        let args = Args::parse_from([
            "yular",
            "--resume",
            text::short_id(&id),
            "--provider",
            "anthropic",
        ]);
        let error = fixture.host.open_line_mode(&args).await.err().unwrap();
        assert!(error.contains("explicitly select a model"), "{error}");
    }

    #[tokio::test]
    async fn the_interface_starts_with_the_session_the_flags_select_and_its_history() {
        let fixture = fixture();
        let id = saved_session(&fixture).await;
        for flags in [vec!["--continue"], vec!["--resume", text::short_id(&id)]] {
            let args = Args::parse_from(std::iter::once("yular").chain(flags.iter().copied()));
            let opened = fixture.host.open_startup(&args).await.unwrap();
            assert_eq!(opened.session.info().id, id, "{flags:?}");
            assert!(opened.session.info().resumed);
            assert_eq!(opened.history, conversation());
            close(&opened.session).await;
        }

        let args = Args::parse_from(["yular", "--model", "chosen", "--provider", "openai"]);
        let opened = fixture.host.open_startup(&args).await.unwrap();
        assert_ne!(opened.session.info().id, id);
        assert_eq!(opened.session.info().provider, "openai");
        assert_eq!(opened.session.info().model, "chosen");
        assert!(opened.history.is_empty());
        close(&opened.session).await;
    }

    #[tokio::test]
    async fn the_line_mode_reads_no_history() {
        let fixture = fixture();
        let id = saved_session(&fixture).await;
        let args = Args::parse_from(["yular", "--resume", text::short_id(&id)]);
        let opened = fixture.host.open_line_mode(&args).await.unwrap();
        assert_eq!(opened.session.info().id, id);
        assert!(opened.session.info().resumed);
        assert!(opened.history.is_empty());
        close(&opened.session).await;
    }

    #[tokio::test]
    async fn sessions_are_listed_for_this_directory_or_all() {
        let fixture = fixture();
        assert!(fixture.host.sessions(false).await.unwrap().is_empty());
        let id = saved_session(&fixture).await;
        let listed = fixture.host.sessions(false).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(fixture.host.sessions(true).await.unwrap().len(), 1);
    }

    #[test]
    fn the_auth_status_has_the_lines_of_yular_auth() {
        let fixture = fixture();
        let capture = Capture::default();
        let _ = auth::status(&fixture.host.setup.env, &capture.printer());
        let expected: Vec<String> = capture.stream("out").lines().map(str::to_owned).collect();
        assert!(expected.len() > 3, "{expected:?}");
        assert_eq!(fixture.host.auth_status(), expected);
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn signing_out_sends_the_lines_yular_logout_prints() {
        let fixture = fixture();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        assert!(
            fixture
                .host
                .logout(SignInProvider::Anthropic, false, sender)
                .await
        );
        let mut lines = Vec::new();
        while let Ok(line) = receiver.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines, [text::subscription_signed_out(false)]);
    }

    #[test]
    fn the_language_is_saved_and_read_back_by_the_next_host() {
        let fixture = fixture();
        assert_eq!(fixture.host.language(), None);
        assert_eq!(fixture.host.settings_warning(), None);
        assert!(!fixture.config_dir.exists());

        fixture.host.save_language("tr").unwrap();
        assert_eq!(fixture.host.language().as_deref(), Some("tr"));
        assert_eq!(
            Settings::load(&fixture.config_dir).0.language.as_deref(),
            Some("tr")
        );
        assert_eq!(
            fixture.host.save_language("xx").unwrap_err(),
            text::unknown_language("xx", &LANGUAGES)
        );
        assert_eq!(fixture.host.language().as_deref(), Some("tr"));

        let next = |fixture: &Fixture| {
            CliHost::new(HostSetup {
                env: Environment::from_pairs(&[]),
                dirs: fixture.host.setup.dirs.clone(),
                store: fixture.store.clone(),
                cwd: fixture.host.setup.cwd.clone(),
                max_steps: 1,
                allow_all: false,
                provider: None,
                model: None,
                mcp: McpServers::not_started(&fixture.config_dir),
            })
        };
        assert_eq!(next(&fixture).language().as_deref(), Some("tr"));

        std::fs::write(settings_path(&fixture.config_dir), "language = [").unwrap();
        let host = next(&fixture);
        assert_eq!(host.language(), None);
        assert!(host.settings_warning().unwrap().starts_with("warning: "));
    }

    #[test]
    fn complete_lines_are_sent_at_once_and_the_rest_when_dropped() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut writer = LineSender::new(sender);
        writer.write_all(b"fir").unwrap();
        writer.flush().unwrap();
        assert!(receiver.try_recv().is_err());
        writer.write_all(b"st\nsec").unwrap();
        assert_eq!(receiver.try_recv().unwrap(), "first");
        assert!(receiver.try_recv().is_err());
        // "é" is two bytes, split across two writes.
        writer.write_all(b"ond \xC3").unwrap();
        writer.write_all(b"\xA9\n\nlast").unwrap();
        assert_eq!(receiver.try_recv().unwrap(), "second é");
        assert_eq!(receiver.try_recv().unwrap(), "");
        assert!(receiver.try_recv().is_err());
        drop(writer);
        assert_eq!(receiver.try_recv().unwrap(), "last");
        assert!(receiver.try_recv().is_err());
    }

    // --- MCP tools ------------------------------------------------------------

    mod mcp {
        use std::collections::VecDeque;
        use std::time::Duration;

        use serde_json::{Value, json};
        use tokio::io::{
            AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf,
        };
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Respond, ResponseTemplate};
        use yular_mcp::{Connected, McpServer, StreamOptions};
        use yular_protocol::{ApprovalDecision, ApprovalRequest, Event, EventEnvelope};

        use super::*;

        /// How long a test waits for something before deciding it is not
        /// coming.
        const PATIENCE: Duration = Duration::from_secs(10);

        /// The server's end of an in-memory MCP connection.
        struct FakeServer {
            reader: BufReader<ReadHalf<DuplexStream>>,
            writer: WriteHalf<DuplexStream>,
        }

        impl FakeServer {
            async fn recv(&mut self) -> Value {
                let mut line = String::new();
                tokio::time::timeout(PATIENCE, self.reader.read_line(&mut line))
                    .await
                    .expect("the client sent nothing")
                    .unwrap();
                serde_json::from_str(&line).expect("one JSON message per line")
            }

            async fn reply(&mut self, request: &Value, result: Value) {
                let message = json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
                let mut line = serde_json::to_vec(&message).unwrap();
                line.push(b'\n');
                self.writer.write_all(&line).await.unwrap();
                self.writer.flush().await.unwrap();
            }
        }

        /// A server named `docs` with one tool, `search`, connected over a
        /// pipe: the handshake is played here, the rest by the test.
        async fn docs_server() -> (McpServer, FakeServer) {
            let (client, server) = tokio::io::duplex(1 << 16);
            let (client_reader, client_writer) = tokio::io::split(client);
            let (server_reader, server_writer) = tokio::io::split(server);
            let mut fake = FakeServer {
                reader: BufReader::new(server_reader),
                writer: server_writer,
            };
            let handshake = async {
                let initialize = fake.recv().await;
                assert_eq!(initialize["method"], "initialize");
                fake.reply(
                    &initialize,
                    json!({
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "fake-docs", "version": "1.0.0" }
                    }),
                )
                .await;
                assert_eq!(fake.recv().await["method"], "notifications/initialized");
                let list = fake.recv().await;
                assert_eq!(list["method"], "tools/list");
                fake.reply(
                    &list,
                    json!({ "tools": [{
                        "name": "search",
                        "description": "Searches the docs.",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "q": { "type": "string" } }
                        }
                    }] }),
                )
                .await;
            };
            let (server, ()) = tokio::join!(
                McpServer::connect_streams(
                    "docs",
                    client_reader,
                    client_writer,
                    StreamOptions::default()
                ),
                handshake
            );
            (server.expect("the fake server connects"), fake)
        }

        /// Answers the model endpoint with these responses, in order.
        struct Script(std::sync::Mutex<VecDeque<ResponseTemplate>>);

        impl Respond for Script {
            fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
                self.0
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| ResponseTemplate::new(418))
            }
        }

        /// A streamed Anthropic response holding one content block.
        fn response(block: Value, delta: Value, stop_reason: &str) -> ResponseTemplate {
            let events = [
                json!({ "type": "message_start", "message": {
                    "id": "msg", "type": "message", "role": "assistant", "content": [],
                    "model": "claude-test", "stop_reason": null, "stop_sequence": null,
                    "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
                json!({ "type": "content_block_start", "index": 0, "content_block": block }),
                json!({ "type": "content_block_delta", "index": 0, "delta": delta }),
                json!({ "type": "content_block_stop", "index": 0 }),
                json!({ "type": "message_delta",
                        "delta": { "stop_reason": stop_reason, "stop_sequence": null },
                        "usage": { "output_tokens": 2 } }),
                json!({ "type": "message_stop" }),
            ];
            let body: String = events
                .iter()
                .map(|event| {
                    format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap()
                    )
                })
                .collect();
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body)
        }

        fn search_call(id: &str, query: &str) -> ResponseTemplate {
            response(
                json!({ "type": "tool_use", "id": id, "name": "docs__search", "input": {} }),
                json!({ "type": "input_json_delta",
                        "partial_json": json!({ "q": query }).to_string() }),
                "tool_use",
            )
        }

        fn answer(text: &str) -> ResponseTemplate {
            response(
                json!({ "type": "text", "text": "" }),
                json!({ "type": "text_delta", "text": text }),
                "end_turn",
            )
        }

        async fn next_event(events: &mut mpsc::UnboundedReceiver<EventEnvelope>) -> Event {
            tokio::time::timeout(PATIENCE, events.recv())
                .await
                .expect("the session went quiet")
                .expect("the session ended")
                .event
        }

        async fn approval(events: &mut mpsc::UnboundedReceiver<EventEnvelope>) -> ApprovalRequest {
            loop {
                match next_event(events).await {
                    Event::ApprovalRequested { request } => return request,
                    Event::TurnFailed { error, .. } => panic!("the turn failed: {error:?}"),
                    _ => {}
                }
            }
        }

        async fn turn_finished(events: &mut mpsc::UnboundedReceiver<EventEnvelope>) {
            loop {
                match next_event(events).await {
                    Event::TurnFinished { .. } => return,
                    Event::TurnFailed { error, .. } => panic!("the turn failed: {error:?}"),
                    _ => {}
                }
            }
        }

        /// Asks for a search, checks the question, approves it, plays the
        /// server's answer and waits for the end of the turn. The server's
        /// next message must be the call: no new handshake comes first.
        async fn search_once(
            session: &SessionHandle,
            fake: &mut FakeServer,
            query: &str,
            found: &str,
        ) {
            let mut events = session.subscribe();
            session
                .send(Command::SendInput {
                    text: format!("search for {query}"),
                })
                .unwrap();
            let request = approval(&mut events).await;
            assert_eq!(request.tool_name, "docs__search");
            assert_eq!(
                request.summary,
                format!("docs: search {{\"q\":\"{query}\"}}")
            );
            // Nothing to remember: every call of an MCP tool is asked about.
            assert!(request.options.is_empty(), "{:?}", request.options);
            session
                .send(Command::ResolveApproval {
                    request_id: request.request_id,
                    decision: ApprovalDecision::Allow,
                })
                .unwrap();
            let call = fake.recv().await;
            assert_eq!(call["method"], "tools/call", "{call}");
            assert_eq!(call["params"]["name"], "search");
            assert_eq!(call["params"]["arguments"], json!({ "q": query }));
            fake.reply(
                &call,
                json!({ "content": [{ "type": "text", "text": found }] }),
            )
            .await;
            turn_finished(&mut events).await;
        }

        #[tokio::test]
        async fn mcp_tools_are_offered_asked_about_called_and_kept_when_the_session_reopens() {
            let api = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(Script(std::sync::Mutex::new(VecDeque::from([
                    search_call("toolu_1", "retry"),
                    answer("The docs explain the retry policy."),
                    search_call("toolu_2", "cache"),
                    answer("And the cache."),
                ]))))
                .mount(&api)
                .await;
            let uri = api.uri();
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let config_dir = temp.path().join("config");
            let (server, mut fake) = docs_server().await;
            let host = CliHost::new(HostSetup {
                env: environment(
                    &config_dir,
                    &[("ANTHROPIC_API_KEY", "a-key"), ("ANTHROPIC_BASE_URL", &uri)],
                ),
                dirs: YularDirs {
                    config_dir: config_dir.clone(),
                    data_dir: temp.path().join("data"),
                },
                store: Arc::new(MemoryStore::new()),
                cwd: yular_core::normalise_canonical_path(&project.canonicalize().unwrap()),
                max_steps: 5,
                allow_all: false,
                provider: None,
                model: None,
                mcp: McpServers::from_connected(&config_dir, Connected::from_servers(vec![server])),
            });

            let opened = host.open(request(OpenTarget::New)).await.unwrap();
            let id = opened.session.info().id.clone();
            search_once(
                &opened.session,
                &mut fake,
                "retry",
                "found: the retry policy",
            )
            .await;
            close(&opened.session).await;

            // Reopened with another model: the same connection serves it.
            let opened = host
                .open(OpenRequest {
                    model: Some("claude-other".into()),
                    ..request(OpenTarget::Current(id))
                })
                .await
                .unwrap();
            assert_eq!(opened.session.info().model, "claude-other");
            search_once(&opened.session, &mut fake, "cache", "found: the cache").await;
            close(&opened.session).await;

            let bodies: Vec<Value> = api
                .received_requests()
                .await
                .unwrap()
                .iter()
                .map(|request| serde_json::from_slice(&request.body).unwrap())
                .collect();
            assert_eq!(bodies.len(), 4);
            for body in &bodies {
                let tools: Vec<&str> = body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect();
                assert!(tools.contains(&"docs__search"), "{tools:?}");
                assert!(tools.contains(&"read"), "{tools:?}");
            }
            // The server's answer went back to the model.
            assert!(bodies[1].to_string().contains("found: the retry policy"));
            assert!(bodies[3].to_string().contains("found: the cache"));
            assert_eq!(bodies[3]["model"], "claude-other");

            host.shutdown_mcp().await;
        }
    }

    #[test]
    fn the_host_can_be_shared_and_its_futures_moved_across_threads() {
        fn shareable<T: Send + Sync + 'static>() {}
        fn movable<T: Send>(_: T) {}
        shareable::<CliHost>();
        let fixture = fixture();
        let (sender, _receiver) = mpsc::unbounded_channel();
        movable(fixture.host.open(request(OpenTarget::New)));
        movable(fixture.host.sessions(true));
        movable(fixture.host.login(SignInProvider::OpenAi, sender.clone()));
        movable(
            fixture
                .host
                .login(SignInProvider::Anthropic, sender.clone()),
        );
        movable(fixture.host.logout(SignInProvider::OpenAi, true, sender));
    }
}

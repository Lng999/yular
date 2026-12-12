//! The terminal interface: when it starts, and the [`CliHost`] as the
//! interface's [`yular_tui::Host`].
//!
//! The adaptation is thin on purpose. [`CliHost`] already does the work and
//! words its errors; this module converts types, labels the credentials and
//! shortens paths for display, and turns the line printer's output into the
//! interface's progress lines. It also stops the MCP servers once the
//! interface is done with them.

use std::future::Future;
use std::process::ExitCode;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use yular_mcp::ServerStatus;
use yular_tui::Language;
use yular_tui::host::{
    AuthProvider, HostError, HostErrorKind, McpServerState, McpServerStatus, McpStatus,
    OpenRequest, OpenTarget, Opened, SessionSummary, Startup,
};

use crate::args::{Args, SignInProvider};
use crate::host::{self, CliHost};
use crate::mcp::McpServers;
use crate::output::Printer;
use crate::setup::ProviderKind;
use crate::text;

/// Whether to start the terminal interface instead of the line mode: only
/// for a plain `yular` (no command, no prompt, no `--json`) with a person at
/// a terminal on both ends. Anything else keeps the line mode exactly as it
/// was, so scripts and pipes see no change.
pub fn wanted(args: &Args, interactive: bool) -> bool {
    args.command.is_none() && args.prompt().is_none() && !args.json && interactive
}

/// Runs the interface until the user leaves it. Opening the first session
/// may fail (typically: no credentials yet); the interface starts anyway and
/// says why, so the user can sign in with `/login`. The MCP servers, already
/// started, are stopped on the way out, however the interface ended.
pub async fn run(host: CliHost, args: &Args, printer: &Printer) -> ExitCode {
    // An `--ephemeral` session lives in memory and is gone once yular exits.
    let resumable = !args.ephemeral;
    let initial = host
        .open_startup(args)
        .await
        .map(|opened| for_display(opened, resumable))
        .map_err(open_error);
    let language = host
        .language()
        .and_then(|code| Language::from_code(&code))
        .unwrap_or_default();
    let notices = host
        .settings_warning()
        .map(str::to_owned)
        .into_iter()
        .chain(
            host.mcp()
                .warnings()
                .iter()
                .map(|warning| text::warning(warning)),
        )
        .collect();
    let startup = Startup {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        language,
        cwd: text::display_path(host.cwd()),
        allow_all: args.yes,
        initial,
        notices,
    };
    let interface = Arc::new(Interface { host, resumable });
    let shared: Arc<dyn yular_tui::Host> = interface.clone();
    let result = yular_tui::run(shared, startup).await;
    // The interface has closed its sessions by now, or given up waiting.
    interface.host.shutdown_mcp().await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // `run` has put the terminal back by now, so this is readable.
            printer.line(&text::interface_error(&error));
            ExitCode::FAILURE
        }
    }
}

/// [`CliHost`] as the interface sees it.
struct Interface {
    host: CliHost,
    /// Whether the sessions it opens are saved (not `--ephemeral`).
    resumable: bool,
}

#[async_trait]
impl yular_tui::Host for Interface {
    async fn open(&self, request: OpenRequest) -> Result<Opened, HostError> {
        let request = host::OpenRequest {
            target: match request.target {
                OpenTarget::New => host::OpenTarget::New,
                OpenTarget::Resume(fragment) => host::OpenTarget::Resume(fragment),
                OpenTarget::Current(id) => host::OpenTarget::Current(id),
            },
            provider: request.provider.map(provider_kind),
            model: request.model,
        };
        self.host
            .open(request)
            .await
            .map(|opened| for_display(opened, self.resumable))
            .map_err(open_error)
    }

    async fn sessions(&self, all: bool) -> Result<Vec<SessionSummary>, HostError> {
        let records = self.host.sessions(all).await.map_err(host_error)?;
        Ok(records
            .into_iter()
            .map(|record| SessionSummary {
                cwd: text::display_path(&record.cwd),
                id: record.id,
                title: record.title.unwrap_or_default(),
                updated_at_ms: record.updated_at_ms,
                message_count: record.message_count,
                provider: record.provider,
                model: record.model,
            })
            .collect())
    }

    async fn login(
        &self,
        provider: AuthProvider,
        progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError> {
        let provider = sign_in_provider(provider);
        relay(progress, text::SIGN_IN_INCOMPLETE, |lines| {
            self.host.login(provider, lines)
        })
        .await
    }

    async fn logout(
        &self,
        provider: AuthProvider,
        forget: bool,
        progress: mpsc::UnboundedSender<String>,
    ) -> Result<(), HostError> {
        let provider = sign_in_provider(provider);
        relay(progress, text::SIGN_OUT_INCOMPLETE, |lines| {
            self.host.logout(provider, forget, lines)
        })
        .await
    }

    async fn auth_status(&self) -> Vec<String> {
        self.host.auth_status()
    }

    async fn save_language(&self, language: Language) -> Result<(), HostError> {
        self.host.save_language(language.code()).map_err(host_error)
    }

    async fn mcp_status(&self) -> McpStatus {
        mcp_status(self.host.mcp())
    }
}

/// The MCP servers as `/mcp` shows them: the file's path shortened for
/// display, and each server's state and tool names.
fn mcp_status(servers: &McpServers) -> McpStatus {
    McpStatus {
        config_path: text::display_path(servers.path()),
        config_found: servers.found(),
        problems: servers.problems(),
        servers: servers
            .servers()
            .iter()
            .map(|report| McpServerStatus {
                name: report.name.clone(),
                state: match &report.status {
                    ServerStatus::Connected => McpServerState::Connected {
                        server: report
                            .info
                            .as_ref()
                            .map_or_else(|| "?".to_owned(), |info| info.name.clone()),
                        version: report
                            .info
                            .as_ref()
                            .map_or_else(|| "?".to_owned(), |info| info.version.clone()),
                    },
                    ServerStatus::Failed { reason } => McpServerState::Failed {
                        reason: reason.clone(),
                    },
                    ServerStatus::Disabled => McpServerState::Disabled,
                },
                tools: report.tools.iter().map(|tool| tool.name.clone()).collect(),
            })
            .collect(),
    }
}

/// The opened session with what the interface shows about it: the
/// credentials as a label, and the session's directory (a resumed session
/// keeps its own) with the home directory as `~`.
fn for_display(opened: host::Opened, resumable: bool) -> Opened {
    let credential = text::credential_label(opened.credentials, opened.account.as_deref());
    let cwd = text::display_path(&opened.session.info().cwd);
    Opened {
        session: opened.session,
        credential,
        cwd,
        history: opened.history,
        notice: opened.notice,
        resumable,
    }
}

/// An error as the interface shows it. The host's messages start with
/// "error: " for the line mode; the interface puts its own label in front
/// ("Error: …", "Sign-in failed: …"), so the prefix would say it twice.
fn host_error(message: String) -> HostError {
    match message.strip_prefix("error: ") {
        Some(rest) => HostError::new(rest),
        None => HostError::new(message),
    }
}

/// An opening error as the interface shows it: as [`host_error`], and marked
/// as one that signing in fixes when it is.
fn open_error(error: host::OpenError) -> HostError {
    let kind = match error {
        host::OpenError::NoCredentials(_) => HostErrorKind::SignInNeeded,
        host::OpenError::Other(_) => HostErrorKind::Other,
    };
    HostError {
        kind,
        ..host_error(error.into_message())
    }
}

/// Runs a sign-in or sign-out whose output arrives as `lines`, passing each
/// line on to `progress` as it comes, except error lines.
///
/// A failed sign-in prints why as its last line, starting with "error: ".
/// The interface prints a failure's message itself, so that line is held
/// back and becomes the message, to be shown once rather than twice. A
/// failure that printed no error line gets `fallback`; an error line of a
/// call that succeeded after all is passed on at the end.
async fn relay<F, Fut>(
    progress: mpsc::UnboundedSender<String>,
    fallback: &str,
    call: F,
) -> Result<(), HostError>
where
    F: FnOnce(mpsc::UnboundedSender<String>) -> Fut,
    Fut: Future<Output = bool>,
{
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let mut errors = Vec::new();
    let pass = |line: String, errors: &mut Vec<String>| {
        if line.starts_with("error: ") {
            errors.push(line);
        } else {
            // Nobody listening (the call was cancelled) is not an error.
            let _ = progress.send(line);
        }
    };
    let call = call(sender);
    tokio::pin!(call);
    let succeeded = loop {
        tokio::select! {
            biased;
            Some(line) = receiver.recv() => pass(line, &mut errors),
            succeeded = &mut call => break succeeded,
        }
    };
    // The call's printers are gone with it, so every line is here now.
    while let Ok(line) = receiver.try_recv() {
        pass(line, &mut errors);
    }
    if succeeded {
        for line in errors {
            let _ = progress.send(line);
        }
        return Ok(());
    }
    match errors.pop() {
        Some(last) => {
            for line in errors {
                let _ = progress.send(line);
            }
            Err(host_error(last))
        }
        None => Err(HostError::new(fallback)),
    }
}

fn provider_kind(provider: AuthProvider) -> ProviderKind {
    match provider {
        AuthProvider::Anthropic => ProviderKind::Anthropic,
        AuthProvider::OpenAi => ProviderKind::OpenAi,
    }
}

fn sign_in_provider(provider: AuthProvider) -> SignInProvider {
    match provider {
        AuthProvider::Anthropic => SignInProvider::Anthropic,
        AuthProvider::OpenAi => SignInProvider::OpenAi,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;
    use yular_core::YularDirs;
    use yular_protocol::Command;
    use yular_store::{MemoryStore, NewSession, SessionStore};
    use yular_tui::Host as _;

    use super::*;
    use crate::host::HostSetup;
    use crate::setup::{CredentialKind, Environment};

    fn args(list: &[&str]) -> Args {
        Args::parse_from(std::iter::once("yular").chain(list.iter().copied()))
    }

    #[test]
    fn a_plain_yular_at_a_terminal_opens_the_interface() {
        assert!(wanted(&args(&[]), true));
        // Session flags still open it.
        assert!(wanted(&args(&["--model", "m", "-y", "--continue"]), true));
        assert!(wanted(&args(&["--ephemeral", "-C", "dir"]), true));
    }

    #[test]
    fn a_command_a_prompt_json_or_a_redirected_stream_keeps_the_line_mode() {
        assert!(!wanted(&args(&[]), false));
        assert!(!wanted(&args(&["fix it"]), true));
        assert!(!wanted(&args(&["-p", "fix it"]), true));
        assert!(!wanted(&args(&["--json"]), true));
        assert!(!wanted(&args(&["auth"]), true));
        assert!(!wanted(&args(&["mcp"]), true));
        assert!(!wanted(&args(&["sessions"]), true));
        assert!(!wanted(&args(&["login", "openai"]), true));
    }

    #[test]
    fn host_errors_lose_the_line_modes_error_prefix_only() {
        assert_eq!(host_error("error: no key".into()).message, "no key");
        assert_eq!(host_error("no key".into()).message, "no key");
        assert_eq!(
            host_error("warning: error: x".into()).message,
            "warning: error: x"
        );
    }

    #[test]
    fn providers_map_one_to_one() {
        assert_eq!(
            provider_kind(AuthProvider::Anthropic),
            ProviderKind::Anthropic
        );
        assert_eq!(provider_kind(AuthProvider::OpenAi), ProviderKind::OpenAi);
        assert_eq!(
            sign_in_provider(AuthProvider::Anthropic),
            SignInProvider::Anthropic
        );
        assert_eq!(
            sign_in_provider(AuthProvider::OpenAi),
            SignInProvider::OpenAi
        );
    }

    /// Runs `relay` over a call that prints `lines` and returns `succeeded`;
    /// returns the result and the progress lines passed on.
    async fn relayed(lines: &[&str], succeeded: bool) -> (Result<(), HostError>, Vec<String>) {
        let (progress, mut received) = mpsc::unbounded_channel();
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        let result = relay(progress, "fallback", |sender| async move {
            for line in lines {
                sender.send(line).unwrap();
                tokio::task::yield_now().await;
            }
            succeeded
        })
        .await;
        let mut passed = Vec::new();
        while let Ok(line) = received.try_recv() {
            passed.push(line);
        }
        (result, passed)
    }

    #[tokio::test]
    async fn a_successful_sign_in_passes_every_line_on_in_order() {
        let (result, passed) = relayed(&["Open this address:", "", "  https://x"], true).await;
        assert_eq!(result, Ok(()));
        assert_eq!(passed, ["Open this address:", "", "  https://x"]);
    }

    #[tokio::test]
    async fn a_failed_sign_in_makes_its_error_line_the_message_and_shows_it_once() {
        let (result, passed) = relayed(&["Waiting…", "error: the sign-in timed out."], false).await;
        assert_eq!(result, Err(HostError::new("the sign-in timed out.")));
        assert_eq!(passed, ["Waiting…"]);
    }

    #[tokio::test]
    async fn a_failure_without_an_error_line_gets_the_fallback() {
        let (result, passed) = relayed(&["Waiting…"], false).await;
        assert_eq!(result, Err(HostError::new("fallback")));
        assert_eq!(passed, ["Waiting…"]);
    }

    #[tokio::test]
    async fn an_error_line_of_a_call_that_succeeded_is_still_shown() {
        let (result, passed) = relayed(&["error: odd", "done"], true).await;
        assert_eq!(result, Ok(()));
        assert_eq!(passed, ["done", "error: odd"]);
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        cwd: PathBuf,
        store: Arc<dyn SessionStore>,
        interface: Interface,
    }

    fn fixture(pairs: &[(&str, &str)]) -> Fixture {
        fixture_with(pairs, true)
    }

    fn fixture_with(pairs: &[(&str, &str)], resumable: bool) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let cwd = yular_core::normalise_canonical_path(&project.canonicalize().unwrap());
        let config_dir = temp.path().join("config");
        let mut pairs = pairs.to_vec();
        #[cfg(debug_assertions)]
        pairs.push((
            crate::setup::test_overrides::CONFIG_DIR,
            config_dir.to_str().unwrap(),
        ));
        let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
        let host = CliHost::new(HostSetup {
            env: Environment::from_pairs(&pairs),
            dirs: YularDirs {
                config_dir: config_dir.clone(),
                data_dir: temp.path().join("data"),
            },
            store: store.clone(),
            cwd: cwd.clone(),
            max_steps: 5,
            allow_all: false,
            provider: None,
            model: None,
            mcp: crate::mcp::McpServers::not_started(&config_dir),
        });
        Fixture {
            _temp: temp,
            cwd,
            store,
            interface: Interface { host, resumable },
        }
    }

    fn new_session() -> OpenRequest {
        OpenRequest {
            target: OpenTarget::New,
            provider: None,
            model: None,
        }
    }

    #[tokio::test]
    async fn an_opened_session_shows_its_credential_label_and_a_shortened_directory() {
        let fixture = fixture(&[("OPENAI_API_KEY", "o-key")]);
        let opened = fixture.interface.open(new_session()).await.unwrap();
        assert_eq!(opened.credential, "API key");
        assert_eq!(opened.cwd, text::display_path(&fixture.cwd));
        if let Some(home) = dirs::home_dir() {
            if fixture
                .cwd
                .starts_with(yular_core::normalise_canonical_path(&home))
            {
                assert!(opened.cwd.starts_with('~'), "{}", opened.cwd);
            }
        }
        assert_eq!(opened.notice, None);
        let (handle, view) = opened.into_parts();
        assert_eq!(view.provider, "openai");
        assert!(view.resumable);
        handle.send(Command::Shutdown).unwrap();
        handle.closed().await;
    }

    #[tokio::test]
    async fn an_ephemeral_session_is_opened_as_one_that_cannot_be_resumed() {
        let fixture = fixture_with(&[("OPENAI_API_KEY", "o-key")], false);
        let opened = fixture.interface.open(new_session()).await.unwrap();
        assert!(!opened.resumable);
        opened.session.send(Command::Shutdown).unwrap();
        opened.session.closed().await;
    }

    #[tokio::test]
    async fn listed_sessions_show_their_directory_shortened_and_an_empty_title_as_empty() {
        let fixture = fixture(&[("ANTHROPIC_API_KEY", "a-key")]);
        let saved = fixture
            .store
            .create_session(NewSession {
                cwd: fixture.cwd.clone(),
                provider: "anthropic".into(),
                model: "claude-test".into(),
                system_prompt: "prompt".into(),
                title: None,
                parent: None,
            })
            .unwrap();
        let listed = fixture.interface.sessions(false).await.unwrap();
        assert_eq!(listed.len(), 1);
        let summary = &listed[0];
        assert_eq!(summary.id, saved.id);
        assert_eq!(summary.title, "");
        assert_eq!(summary.cwd, text::display_path(&fixture.cwd));
        assert_eq!(summary.provider, "anthropic");
        assert_eq!(summary.model, "claude-test");
        assert_eq!(summary.updated_at_ms, saved.updated_at_ms);
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn without_credentials_the_error_is_the_line_modes_without_its_prefix() {
        let fixture = fixture(&[]);
        let error = fixture.interface.open(new_session()).await.err().unwrap();
        let line_mode = text::setup_error(&crate::setup::SetupError::NoApiKey);
        assert_eq!(format!("error: {}", error.message), line_mode);
        assert_eq!(error.kind, HostErrorKind::SignInNeeded);
    }

    #[tokio::test]
    async fn a_session_that_matches_nothing_is_not_an_error_signing_in_fixes() {
        let fixture = fixture(&[("OPENAI_API_KEY", "o-key")]);
        let error = fixture
            .interface
            .open(OpenRequest {
                target: OpenTarget::Resume("zzzz".into()),
                ..new_session()
            })
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, HostErrorKind::Other);
        assert!(!error.message.starts_with("error: "), "{}", error.message);
    }

    #[test]
    fn opening_errors_keep_their_words_and_say_whether_signing_in_fixes_them() {
        let error = open_error(host::OpenError::NoCredentials("error: no key".into()));
        assert_eq!(error, HostError::sign_in_needed("no key"));
        let error = open_error(host::OpenError::Other("error: no session matches".into()));
        assert_eq!(error, HostError::new("no session matches"));
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn signing_out_reports_success_and_its_line() {
        let fixture = fixture(&[]);
        let (progress, mut received) = mpsc::unbounded_channel();
        let result = fixture
            .interface
            .logout(AuthProvider::Anthropic, false, progress)
            .await;
        assert_eq!(result, Ok(()));
        assert_eq!(
            received.try_recv().unwrap(),
            text::subscription_signed_out(false)
        );
    }

    #[test]
    fn the_language_is_saved_by_its_code() {
        let fixture = fixture(&[]);
        let saved = futures::executor::block_on(fixture.interface.save_language(Language::Tr));
        assert_eq!(saved, Ok(()));
        assert_eq!(fixture.interface.host.language().as_deref(), Some("tr"));
    }

    #[tokio::test]
    async fn the_mcp_report_gives_each_server_its_state_and_the_files_problems() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            crate::mcp::config_path(temp.path()),
            "colour = 1\n[servers.broken]\ncommand = \"boyle-bir-komut-yok\"\n\
             [servers.off]\ncommand = \"x\"\nenabled = false\n",
        )
        .unwrap();
        let printer = crate::output::testing::Capture::default().printer();
        let servers = McpServers::start(temp.path(), temp.path(), &printer).await;
        let status = mcp_status(&servers);
        assert_eq!(
            status.config_path,
            text::display_path(&crate::mcp::config_path(temp.path()))
        );
        assert!(status.config_found);
        assert_eq!(status.problems.len(), 1);
        assert!(status.problems[0].contains("`colour`"), "{status:?}");
        assert_eq!(status.servers.len(), 2);
        assert_eq!(status.servers[0].name, "broken");
        assert!(
            matches!(&status.servers[0].state, McpServerState::Failed { reason }
                if reason.contains("boyle-bir-komut-yok")),
            "{status:?}"
        );
        assert!(status.servers[0].tools.is_empty());
        assert_eq!(status.servers[1].state, McpServerState::Disabled);

        let none = mcp_status(&McpServers::not_started(temp.path()));
        assert!(!none.config_found);
        assert!(none.servers.is_empty() && none.problems.is_empty());
    }

    #[test]
    fn credentials_are_labelled_by_kind_with_the_masked_account() {
        let label = |kind, account| text::credential_label(kind, account);
        assert_eq!(
            label(CredentialKind::ApiKey(ProviderKind::OpenAi), None),
            "API key"
        );
        assert_eq!(
            label(CredentialKind::ChatGptSignIn, Some("m…@x.com")),
            "ChatGPT plan (m…@x.com)"
        );
        assert_eq!(label(CredentialKind::ChatGptSignIn, None), "ChatGPT plan");
        assert_eq!(
            label(CredentialKind::ClaudeSignIn, None),
            "Claude subscription"
        );
    }
}

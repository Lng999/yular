//! A plain, line-based client of the session command/event protocol.

mod approval;
mod args;
mod auth;
mod output;
mod sessions;
mod setup;
mod text;

use std::future::Future;
use std::io::IsTerminal;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use tokio::sync::mpsc;
use yular_core::{SessionHandle, SessionSetup, normalise_canonical_path, start_session};
use yular_protocol::{ApprovalDecision, Command as SessionCommand, Event, EventEnvelope};
use yular_tools::builtin_tools;

use crate::approval::{LineSource, StdinLines, TerminalApprover};
use crate::args::{Args, Command, SignInProvider};
use crate::output::{Format, Printer};
use crate::setup::{
    CredentialKind, Credentials, Environment, ProviderKind, StoredSignIn, build_provider,
    choose_provider, credential_store, resolve_cwd, sign_in_endpoints,
};

const MAX_OUTPUT_TOKENS: u32 = 32_000;

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let format = if args.json {
        Format::Json
    } else {
        Format::Text
    };
    run(args, Arc::new(Printer::stdio().with_format(format))).await
}

async fn run(args: Args, printer: Arc<Printer>) -> ExitCode {
    let env = Environment::from_process();
    match &args.command {
        Some(Command::Login {
            provider,
            paste_code,
        }) => {
            return match provider {
                SignInProvider::OpenAi if *paste_code => {
                    fail(&printer, text::PASTE_CODE_ANTHROPIC_ONLY)
                }
                SignInProvider::OpenAi => auth::login(&env, &printer).await,
                SignInProvider::Anthropic => {
                    auth::login_anthropic(&env, &printer, *paste_code).await
                }
            };
        }
        Some(Command::Logout { provider, forget }) => {
            return match provider {
                SignInProvider::OpenAi => auth::logout(&env, *forget, &printer).await,
                SignInProvider::Anthropic => auth::logout_anthropic(&env, &printer).await,
            };
        }
        Some(Command::Auth) => return auth::status(&env, &printer),
        _ => {}
    }
    if args.prompt().is_some_and(|prompt| prompt.trim().is_empty()) {
        return fail(&printer, text::EMPTY_PROMPT);
    }
    let Some(dirs) = setup::yular_dirs(&env) else {
        return fail(
            &printer,
            &text::setup_error(&setup::SetupError::NoConfigDirectory),
        );
    };
    let current_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            return fail(
                &printer,
                &text::setup_error(&setup::SetupError::NoCurrentDirectory(error.to_string())),
            );
        }
    };
    let cwd = match resolve_cwd(args.cwd.as_deref(), &current_dir).and_then(|cwd| {
        cwd.canonicalize()
            .map(|path| normalise_canonical_path(&path))
            .map_err(|_| setup::SetupError::NotADirectory(cwd))
    }) {
        Ok(cwd) => cwd,
        Err(error) => return fail(&printer, &text::setup_error(&error)),
    };
    let store = match sessions::open_store(&env, &dirs, args.ephemeral).await {
        Ok(store) => store,
        Err(error) => return fail(&printer, &text::start_error(error)),
    };
    if let Some(Command::Sessions { all }) = args.command {
        return match sessions::list(store, &cwd, all).await {
            Ok(records) => {
                if records.is_empty() {
                    printer.text(&format!("{}\n", text::NO_SESSIONS));
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| {
                        i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
                    });
                for record in records {
                    printer.text(&format!("{}\n", text::session_row(&record, now, all)));
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&printer, &text::start_error(error)),
        };
    }
    let (open, record) = match sessions::select(store.clone(), &args, &cwd).await {
        Ok(selected) => selected,
        Err(error) => return fail(&printer, &error),
    };
    let requested_provider = match (args.provider, record.as_ref()) {
        (Some(kind), _) => Some(kind),
        (None, Some(record)) => Some(match record.provider.as_str() {
            "anthropic" => ProviderKind::Anthropic,
            "openai" => ProviderKind::OpenAi,
            _ => return fail(&printer, text::UNKNOWN_PROVIDER),
        }),
        (None, None) => None,
    };
    let credential_store = credential_store(&env);
    let sign_in = StoredSignIn::load(credential_store.as_ref(), sign_in_endpoints(&env));
    let subscription = setup::StoredSubscription::load(&env);
    let choice = match choose_provider(requested_provider, &env, &sign_in, &subscription) {
        Ok(choice) => choice,
        Err(error) => return fail(&printer, &text::setup_error(&error)),
    };
    let session = match start_session(SessionSetup {
        provider: build_provider(&choice),
        tools: builtin_tools(),
        store,
        dirs,
        cwd,
        model: args.model.clone(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
        max_steps: args.max_steps,
        allow_all: args.yes,
        open,
    })
    .await
    {
        Ok(session) => session,
        Err(error) => return fail(&printer, &text::start_error(error)),
    };
    let mut events = session.subscribe();
    printer.session(session.info());
    if let Credentials::ChatGptSignIn(sign_in) = &choice.credentials {
        printer.progress(&text::using_chatgpt_plan(sign_in.email()));
    }

    if let Credentials::ClaudeSignIn(_) = &choice.credentials {
        printer.progress(text::USING_CLAUDE_SUBSCRIPTION);
    }
    // Whether a person is there to be asked. JSON output is for scripts, so it
    // never asks, shows a banner or prompts, even when stdin is a terminal.
    let terminal = !args.json && std::io::stdin().is_terminal();
    let input: Arc<dyn LineSource> = Arc::new(StdinLines::new());
    let client = Client {
        session: &session,
        printer: &printer,
        credentials: choice.credential_kind(),
        approver: Arc::new(TerminalApprover::new(
            terminal,
            printer.clone(),
            input.clone(),
        )),
    };
    let mut succeeded = true;
    if let Some(prompt) = args.prompt() {
        succeeded = client.turn(&mut events, prompt).await;
    } else {
        if terminal {
            printer.line(&text::banner(
                env!("CARGO_PKG_VERSION"),
                &session.info().provider,
                &session.info().model,
            ));
        }
        loop {
            if terminal {
                printer.prompt(text::INPUT_PROMPT);
            }
            let line = tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                line = input.read_line() => line,
            };
            let Some(line) = line else {
                if terminal {
                    printer.line("");
                }
                break;
            };
            match classify_input(&line) {
                Input::Blank => continue,
                Input::Exit => break,
                Input::Prompt(prompt) => succeeded = client.turn(&mut events, prompt).await,
            }
        }
    }
    let _ = session.send(SessionCommand::Shutdown);
    session.closed().await;
    exit_code(succeeded)
}

type PendingApproval = Pin<Box<dyn Future<Output = (String, ApprovalDecision)> + Send>>;

struct Client<'a> {
    session: &'a SessionHandle,
    printer: &'a Printer,
    credentials: CredentialKind,
    approver: Arc<TerminalApprover>,
}

impl Client<'_> {
    /// Give the actor a short opportunity to reap a cancelled shell process
    /// group and commit its interrupted turn before a forced process exit.
    async fn finish_interruption(&self, events: &mut mpsc::UnboundedReceiver<EventEnvelope>) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while let Some(envelope) = events.recv().await {
                let terminal = matches!(
                    envelope.event,
                    Event::TurnFinished { .. }
                        | Event::TurnFailed { .. }
                        | Event::TurnInterrupted { .. }
                );
                self.printer.envelope(envelope);
                if terminal {
                    break;
                }
            }
        })
        .await;
        // A stalled tool or store can outlast the deadline. Its process group,
        // or descendants that detached from it, may then survive this exit.
    }

    async fn turn(
        &self,
        events: &mut mpsc::UnboundedReceiver<EventEnvelope>,
        prompt: &str,
    ) -> bool {
        if self
            .session
            .send(SessionCommand::SendInput {
                text: prompt.to_owned(),
            })
            .is_err()
        {
            self.printer.line(text::SESSION_CLOSED);
            return false;
        }
        let mut interrupted = false;
        let mut started = false;
        let mut pending: Option<PendingApproval> = None;
        loop {
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => {
                    if interrupted {
                        self.finish_interruption(events).await;
                        std::process::exit(130);
                    }
                    interrupted = true;
                    pending = None;
                    let _ = self.session.send(SessionCommand::Interrupt);
                }
                answer = async { pending.as_mut().expect("guarded approval").await }, if pending.is_some() => {
                    pending = None;
                    let _ = self.session.send(SessionCommand::ResolveApproval { request_id: answer.0, decision: answer.1 });
                }
                envelope = events.recv() => {
                    let Some(envelope) = envelope else {
                        self.printer.line(text::SESSION_CLOSED);
                        return false;
                    };
                    // Every event is printed once, after any line that
                    // explains it; `ended` says whether it ends the wait.
                    let ended = match &envelope.event {
                        Event::TurnStarted { .. } => { started = true; None }
                        Event::ApprovalRequested { request } if !interrupted => {
                            let approver = self.approver.clone();
                            let request = request.clone();
                            pending = Some(Box::pin(async move {
                                let decision = approver.approve(&request).await;
                                (request.request_id, decision)
                            }));
                            None
                        }
                        Event::TurnFinished { .. } => Some(true),
                        Event::TurnFailed { error, .. } => {
                            self.printer.progress(&text::agent_error(error, self.credentials));
                            Some(false)
                        }
                        Event::TurnInterrupted { .. } => {
                            self.printer.progress(text::INTERRUPTED);
                            Some(false)
                        }
                        Event::CommandRejected { .. } if !started => Some(false),
                        _ => None,
                    };
                    self.printer.envelope(envelope);
                    if let Some(succeeded) = ended {
                        return succeeded;
                    }
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Input<'a> {
    Blank,
    Exit,
    Prompt(&'a str),
}

fn classify_input(line: &str) -> Input<'_> {
    let line = line.trim();
    if line.is_empty() {
        Input::Blank
    } else if line == text::EXIT_COMMAND {
        Input::Exit
    } else {
        Input::Prompt(line)
    }
}

fn fail(printer: &Printer, message: &str) -> ExitCode {
    printer.line(message);
    ExitCode::FAILURE
}

fn exit_code(succeeded: bool) -> ExitCode {
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interactive_input_is_classified() {
        assert_eq!(classify_input("  "), Input::Blank);
        assert_eq!(classify_input(" /exit "), Input::Exit);
        assert_eq!(classify_input(" fix it "), Input::Prompt("fix it"));
        assert_eq!(classify_input("/exit now"), Input::Prompt("/exit now"));
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;
    use crate::output::testing::Capture;
    use async_trait::async_trait;
    use yular_core::{OpenMode, YularDirs};
    use yular_protocol::{
        ContentBlock, Message, Role, SessionId, StopReason, ToolSpec, ToolUse, Usage,
    };
    use yular_providers::{Completion, EventStream, Provider, ProviderError, Request, StreamEvent};
    use yular_store::MemoryStore;

    struct WaitingProvider;

    #[async_trait]
    impl Provider for WaitingProvider {
        fn id(&self) -> &'static str {
            "test"
        }
        fn default_model(&self) -> &'static str {
            "test-model"
        }
        async fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
            if request.tools.is_empty() {
                return futures::future::pending().await;
            }
            Ok(Box::pin(futures::stream::iter([Ok(
                StreamEvent::Completed(Completion {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::ToolUse(ToolUse {
                            id: "cleanup-call".into(),
                            name: "cleanup".into(),
                            input: serde_json::json!({}),
                        })],
                    },
                    stop_reason: StopReason::ToolUse,
                    usage: Usage::default(),
                }),
            )])))
        }
    }

    struct CleanupTool;

    #[async_trait]
    impl yular_tools::Tool for CleanupTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "cleanup".into(),
                description: "Test cleanup".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }
        }
        fn is_read_only(&self) -> bool {
            false
        }
        fn summarize(&self, _: &serde_json::Value) -> String {
            "cleanup".into()
        }
        fn access(
            &self,
            _: &serde_json::Value,
            _: &yular_tools::ToolContext,
        ) -> yular_tools::Access {
            yular_tools::Access::Unknown
        }
        async fn call(
            &self,
            _: serde_json::Value,
            ctx: &yular_tools::ToolContext,
        ) -> yular_tools::ToolOutput {
            ctx.cancel.cancelled().await;
            // Simulate cleanup that needs time after cancellation is received.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            yular_tools::ToolOutput::cancelled()
        }
    }

    struct NoInput;

    #[async_trait]
    impl LineSource for NoInput {
        async fn read_line(&self) -> Option<String> {
            None
        }
    }

    async fn session_with_tools(
        tools: Vec<Arc<dyn yular_tools::Tool>>,
    ) -> (tempfile::TempDir, SessionHandle) {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("project");
        std::fs::create_dir(&cwd).unwrap();
        let handle = start_session(SessionSetup {
            provider: Arc::new(WaitingProvider),
            tools,
            store: Arc::new(MemoryStore::new()),
            dirs: YularDirs {
                config_dir: temp.path().join("config"),
                data_dir: temp.path().join("data"),
            },
            cwd,
            model: None,
            max_output_tokens: 100,
            max_steps: 5,
            allow_all: true,
            open: OpenMode::New,
        })
        .await
        .unwrap();
        (temp, handle)
    }

    async fn session() -> (tempfile::TempDir, SessionHandle) {
        session_with_tools(Vec::new()).await
    }

    fn client<'a>(handle: &'a SessionHandle, printer: &'a Arc<Printer>) -> Client<'a> {
        Client {
            session: handle,
            printer,
            credentials: CredentialKind::ApiKey(ProviderKind::Anthropic),
            approver: Arc::new(TerminalApprover::new(
                false,
                printer.clone(),
                Arc::new(NoInput),
            )),
        }
    }

    fn envelope(id: &SessionId, seq: u64, event: Event) -> EventEnvelope {
        EventEnvelope {
            session_id: id.clone(),
            seq,
            event,
        }
    }

    #[tokio::test]
    async fn a_rejection_during_a_turn_is_printed_without_abandoning_the_turn() {
        let (_temp, handle) = session().await;
        let capture = Capture::default();
        let printer = Arc::new(capture.printer());
        let client = client(&handle, &printer);
        let (tx, mut rx) = mpsc::unbounded_channel();
        for (index, event) in [
            Event::TurnStarted { turn: 1 },
            Event::CommandRejected {
                reason: "stale approval answer".into(),
            },
            Event::TextDelta {
                text: "still running".into(),
            },
            Event::TurnFinished {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
                steps: 1,
            },
        ]
        .into_iter()
        .enumerate()
        {
            tx.send(envelope(&handle.info().id, index as u64 + 1, event))
                .unwrap();
        }
        assert!(client.turn(&mut rx, "go").await);
        assert!(
            capture
                .stream("err")
                .contains("command rejected: stale approval answer")
        );
        assert!(capture.stream("err").contains("tokens:"));
        assert_eq!(capture.stream("out"), "still running\n");
        handle.send(SessionCommand::Shutdown).unwrap();
        handle.closed().await;
    }

    #[tokio::test]
    async fn a_rejection_before_a_turn_starts_ends_the_wait_and_prints_the_reason() {
        let (_temp, handle) = session().await;
        let capture = Capture::default();
        let printer = Arc::new(capture.printer());
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(envelope(
            &handle.info().id,
            1,
            Event::CommandRejected {
                reason: "input refused".into(),
            },
        ))
        .unwrap();
        assert!(!client(&handle, &printer).turn(&mut rx, "go").await);
        assert_eq!(capture.stream("err"), "command rejected: input refused\n");
        handle.send(SessionCommand::Shutdown).unwrap();
        handle.closed().await;
    }

    #[tokio::test]
    async fn forced_exit_waits_for_tool_cleanup_and_the_saved_turn() {
        let (_temp, handle) = session_with_tools(vec![Arc::new(CleanupTool)]).await;
        let capture = Capture::default();
        let printer = Arc::new(capture.printer());
        let mut rx = handle.subscribe();
        handle
            .send(SessionCommand::SendInput { text: "go".into() })
            .unwrap();
        while !matches!(
            rx.recv().await.unwrap().event,
            Event::ToolCallStarted { .. }
        ) {}
        handle.send(SessionCommand::Interrupt).unwrap();
        let started = tokio::time::Instant::now();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client(&handle, &printer).finish_interruption(&mut rx),
        )
        .await
        .unwrap();
        assert!(capture.stream("err").contains("tokens:"));
        assert!(started.elapsed() >= std::time::Duration::from_millis(50));
        // A terminal event is emitted only after the actor saves the summary.
        handle.send(SessionCommand::Shutdown).unwrap();
        handle.closed().await;
    }

    #[tokio::test]
    async fn forced_exit_has_a_one_second_deadline_when_cleanup_stalls() {
        let (_temp, handle) = session().await;
        let capture = Capture::default();
        let printer = Arc::new(capture.printer());
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let started = tokio::time::Instant::now();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client(&handle, &printer).finish_interruption(&mut rx),
        )
        .await
        .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_secs(1));
        handle.send(SessionCommand::Shutdown).unwrap();
        handle.closed().await;
    }
}

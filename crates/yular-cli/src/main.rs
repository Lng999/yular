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
use yular_core::{SessionHandle, SessionSetup, start_session};
use yular_protocol::{ApprovalDecision, Command as SessionCommand, Event, EventEnvelope};
use yular_tools::builtin_tools;

use crate::approval::{LineSource, StdinLines, TerminalApprover};
use crate::args::{Args, Command};
use crate::output::Printer;
use crate::setup::{
    CredentialKind, Credentials, Environment, ProviderKind, StoredSignIn, build_provider,
    choose_provider, credential_store, resolve_cwd, sign_in_endpoints,
};

const MAX_OUTPUT_TOKENS: u32 = 32_000;

#[tokio::main]
async fn main() -> ExitCode {
    run(Args::parse(), Arc::new(Printer::stdio())).await
}

async fn run(args: Args, printer: Arc<Printer>) -> ExitCode {
    let env = Environment::from_process();
    match &args.command {
        Some(Command::Login { .. }) => return auth::login(&env, &printer).await,
        Some(Command::Logout { forget, .. }) => return auth::logout(&env, *forget, &printer).await,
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
    let choice = match choose_provider(requested_provider, &env, &sign_in) {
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
    for warning in &session.info().warnings {
        printer.line(&text::warning(warning));
    }
    if !session.info().instruction_files.is_empty() {
        printer.line(&text::instructions(&session.info().instruction_files));
    }
    if session.info().resumed {
        printer.line(&text::resumed(session.info()));
    }
    if let Credentials::ChatGptSignIn(sign_in) = &choice.credentials {
        printer.line(&text::using_chatgpt_plan(sign_in.email()));
    }

    let terminal = std::io::stdin().is_terminal();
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
        let mut pending: Option<PendingApproval> = None;
        loop {
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => {
                    if interrupted { std::process::exit(130); }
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
                    let event = envelope.event;
                    match &event {
                        Event::ApprovalRequested { request } if !interrupted => {
                            let approver = self.approver.clone();
                            let request = request.clone();
                            pending = Some(Box::pin(async move {
                                let decision = approver.approve(&request).await;
                                (request.request_id, decision)
                            }));
                        }
                        Event::TurnFinished { .. } => { self.printer.event(event); return true; }
                        Event::TurnFailed { error, .. } => {
                            self.printer.line(&text::agent_error(error, self.credentials));
                            self.printer.event(event);
                            return false;
                        }
                        Event::TurnInterrupted { .. } => {
                            self.printer.line(text::INTERRUPTED);
                            self.printer.event(event);
                            return false;
                        }
                        Event::CommandRejected { .. } => {
                            self.printer.event(event);
                            return false;
                        }
                        _ => self.printer.event(event),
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

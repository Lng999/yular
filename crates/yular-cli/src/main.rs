//! The `yular` command-line entry point.
//!
//! A plain, line-based front end: the model's answer streams to stdout, and
//! progress, questions and errors go to stderr. All the agent logic lives in
//! `yular-core`; this crate only connects it to a terminal.

mod approval;
mod args;
mod auth;
mod output;
mod setup;
mod text;

use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use yular_core::{Agent, AgentConfig, default_system_prompt};
use yular_tools::builtin_tools;

use crate::approval::{LineSource, StdinLines, TerminalApprover};
use crate::args::{Args, Command};
use crate::output::Printer;
use crate::setup::{
    CredentialKind, Credentials, Environment, StoredSignIn, build_provider, choose_provider,
    credential_store, resolve_cwd, sign_in_endpoints,
};

/// The most tokens the model may write in one model call. Large enough for a
/// model to write a whole source file in one tool call, and within the
/// limits of the default models.
const MAX_OUTPUT_TOKENS: u32 = 32_000;

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let printer = Arc::new(Printer::stdio());
    run(args, printer).await
}

async fn run(args: Args, printer: Arc<Printer>) -> ExitCode {
    let env = Environment::from_process();
    // `login` and `logout` take a provider argument for the future; today
    // the only value clap accepts is `openai`.
    match &args.command {
        Some(Command::Login { provider: _ }) => return auth::login(&env, &printer).await,
        Some(Command::Logout {
            provider: _,
            forget,
        }) => return auth::logout(&env, *forget, &printer).await,
        Some(Command::Auth) => return auth::status(&env, &printer),
        None => {}
    }

    let store = credential_store(&env);
    let sign_in = StoredSignIn::load(store.as_ref(), sign_in_endpoints(&env));
    let choice = match choose_provider(args.provider, &env, &sign_in) {
        Ok(choice) => choice,
        Err(error) => return fail(&printer, &text::setup_error(&error)),
    };
    let current_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            let error = setup::SetupError::NoCurrentDirectory(error.to_string());
            return fail(&printer, &text::setup_error(&error));
        }
    };
    let cwd = match resolve_cwd(args.cwd.as_deref(), &current_dir) {
        Ok(cwd) => cwd,
        Err(error) => return fail(&printer, &text::setup_error(&error)),
    };

    let provider = build_provider(&choice);
    let model = args
        .model
        .clone()
        .unwrap_or_else(|| provider.default_model().to_owned());
    let config = AgentConfig {
        model: model.clone(),
        system_prompt: default_system_prompt(&cwd),
        max_output_tokens: MAX_OUTPUT_TOKENS,
        max_steps: args.max_steps as usize,
        cwd,
    };
    let mut agent = Agent::new(provider, builtin_tools(), config);

    // Say once, in one line, that requests will use the ChatGPT plan.
    if let Credentials::ChatGptSignIn(session) = &choice.credentials {
        printer.line(&text::using_chatgpt_plan(session.email()));
    }

    // Approval questions need someone to answer them. With piped input there
    // is no one, and the "answer" would be the next line of the pipe.
    let stdin_is_terminal = std::io::stdin().is_terminal();
    let input: Arc<dyn LineSource> = Arc::new(StdinLines);
    let approver =
        TerminalApprover::new(args.yes, stdin_is_terminal, printer.clone(), input.clone());
    let session = Session {
        printer: &printer,
        approver: &approver,
        credentials: choice.credential_kind(),
    };

    if let Some(prompt) = args.prompt() {
        if prompt.trim().is_empty() {
            return fail(&printer, text::EMPTY_PROMPT);
        }
        return exit_code(session.run_turn(&mut agent, prompt).await);
    }

    if stdin_is_terminal {
        printer.line(&text::banner(
            env!("CARGO_PKG_VERSION"),
            choice.kind.name(),
            &model,
        ));
    }
    let mut last_turn_succeeded = true;
    loop {
        if stdin_is_terminal {
            printer.prompt(text::INPUT_PROMPT);
        }
        let Some(line) = input.read_line().await else {
            if stdin_is_terminal {
                // Ctrl-D leaves the cursor after the prompt; start a fresh line.
                printer.line("");
            }
            break;
        };
        match classify_input(&line) {
            Input::Blank => continue,
            Input::Exit => break,
            Input::Prompt(prompt) => {
                last_turn_succeeded = session.run_turn(&mut agent, prompt).await;
            }
        }
    }
    exit_code(last_turn_succeeded)
}

/// What the front end needs to run turns.
struct Session<'a> {
    printer: &'a Printer,
    approver: &'a TerminalApprover,
    credentials: CredentialKind,
}

impl Session<'_> {
    /// Runs one turn and reports a failure. Returns whether it succeeded.
    async fn run_turn(&self, agent: &mut Agent, prompt: &str) -> bool {
        match agent
            .run_turn(prompt.to_owned(), self.printer, self.approver)
            .await
        {
            Ok(_) => true,
            Err(error) => {
                self.printer
                    .line(&text::agent_error(&error, self.credentials));
                false
            }
        }
    }
}

/// One line typed in the interactive loop.
#[derive(Debug, PartialEq, Eq)]
enum Input<'a> {
    /// Nothing but whitespace: ignored.
    Blank,
    /// The command to end the session.
    Exit,
    /// Anything else is a prompt for the model.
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
        assert_eq!(classify_input(""), Input::Blank);
        assert_eq!(classify_input("   \t"), Input::Blank);
        assert_eq!(classify_input("/exit"), Input::Exit);
        assert_eq!(classify_input("  /exit  "), Input::Exit);
        assert_eq!(
            classify_input(" fix the tests "),
            Input::Prompt("fix the tests")
        );
        assert_eq!(classify_input("/exit now"), Input::Prompt("/exit now"));
    }

    /// The whole front end against a fake model: what the user sees, in order.
    mod end_to_end {
        use std::collections::VecDeque;
        use std::sync::Mutex;

        use async_trait::async_trait;
        use serde_json::{Value, json};
        use yular_protocol::{ContentBlock, Message, Role, StopReason, ToolSpec, ToolUse, Usage};
        use yular_providers::{
            Completion, EventStream, Provider, ProviderError, Request, StreamEvent,
        };
        use yular_tools::{Access, Tool, ToolContext, ToolOutput};

        use super::*;
        use crate::approval::testing::ScriptedLines;
        use crate::output::testing::Capture;

        struct FakeProvider(Mutex<VecDeque<Vec<StreamEvent>>>);

        #[async_trait]
        impl Provider for FakeProvider {
            fn id(&self) -> &'static str {
                "fake"
            }
            fn default_model(&self) -> &'static str {
                "fake"
            }
            async fn stream(&self, _: Request) -> Result<EventStream, ProviderError> {
                let events = self.0.lock().unwrap().pop_front().unwrap();
                Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
            }
        }

        struct WriteTool;

        #[async_trait]
        impl Tool for WriteTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "write".into(),
                    description: "Writes a file.".into(),
                    input_schema: json!({ "type": "object" }),
                }
            }
            fn is_read_only(&self) -> bool {
                false
            }
            fn summarize(&self, input: &Value) -> String {
                format!("write {}", input["path"].as_str().unwrap_or("?"))
            }
            fn access(&self, _: &Value, _: &ToolContext) -> Access {
                Access::Unknown
            }
            async fn call(&self, _: Value, _: &ToolContext) -> ToolOutput {
                ToolOutput::ok("written")
            }
        }

        fn completed(content: Vec<ContentBlock>, stop_reason: StopReason) -> StreamEvent {
            StreamEvent::Completed(Completion {
                message: Message {
                    role: Role::Assistant,
                    content,
                },
                stop_reason,
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Usage::default()
                },
            })
        }

        #[tokio::test]
        async fn streamed_text_comes_before_the_approval_prompt() {
            let provider = FakeProvider(Mutex::new(VecDeque::from([
                vec![
                    StreamEvent::TextDelta("I will write the file.".into()),
                    completed(
                        vec![
                            ContentBlock::Text {
                                text: "I will write the file.".into(),
                            },
                            ContentBlock::ToolUse(ToolUse {
                                id: "call_1".into(),
                                name: "write".into(),
                                input: json!({ "path": "a.txt" }),
                            }),
                        ],
                        StopReason::ToolUse,
                    ),
                ],
                vec![
                    StreamEvent::TextDelta("Done.".into()),
                    completed(
                        vec![ContentBlock::Text {
                            text: "Done.".into(),
                        }],
                        StopReason::EndTurn,
                    ),
                ],
            ])));
            let config = AgentConfig {
                model: "fake".into(),
                system_prompt: String::new(),
                max_output_tokens: 100,
                max_steps: 5,
                cwd: std::env::temp_dir(),
            };
            let mut agent = Agent::new(Arc::new(provider), vec![Arc::new(WriteTool)], config);
            let capture = Capture::default();
            let printer = Arc::new(capture.printer());
            let approver = TerminalApprover::new(
                false,
                true,
                printer.clone(),
                Arc::new(ScriptedLines::new(&["y"])),
            );
            let session = Session {
                printer: &printer,
                approver: &approver,
                credentials: CredentialKind::ApiKey(crate::setup::ProviderKind::Anthropic),
            };

            assert!(session.run_turn(&mut agent, "write a.txt").await);

            assert_eq!(
                capture.writes(),
                vec![
                    ("out", "I will write the file.\n".to_owned()),
                    (
                        "err",
                        "Allow write a.txt? [y]es / [n]o / [a]lways: \
                         * write a.txt\n  done\n"
                            .to_owned()
                    ),
                    ("out", "Done.\n".to_owned()),
                    ("err", "tokens: 20 input, 0 cached, 10 output\n".to_owned()),
                ]
            );
        }
    }
}

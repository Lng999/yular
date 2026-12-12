//! The command-line arguments.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::setup::ProviderKind;
use crate::text;

// Help texts come from `text` instead of doc comments, so that they live with
// every other user-facing string and can be translated in one place.
//
// `args_conflicts_with_subcommands` keeps the two ways of using yular apart:
// either `yular [OPTIONS] [PROMPT]` runs the agent, or `yular <COMMAND>`
// runs a command, never both at once. A prompt that is exactly a command's
// name (`yular auth`) runs the command; any longer prompt is unaffected.
#[derive(Debug, Parser)]
#[command(
    name = "yular",
    version,
    about = text::ABOUT,
    args_conflicts_with_subcommands = true,
    subcommand_value_name = "COMMAND"
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,

    #[arg(value_name = "PROMPT", help = text::HELP_PROMPT)]
    positional_prompt: Option<String>,

    #[arg(
        short = 'p',
        long = "prompt",
        value_name = "PROMPT",
        conflicts_with = "positional_prompt",
        help = text::HELP_PROMPT
    )]
    prompt_option: Option<String>,

    #[arg(long, value_enum, value_name = "PROVIDER", help = text::HELP_PROVIDER)]
    pub provider: Option<ProviderKind>,

    #[arg(long, value_name = "ID", help = text::HELP_MODEL)]
    pub model: Option<String>,

    #[arg(short = 'y', long, help = text::HELP_YES)]
    pub yes: bool,

    #[arg(short = 'c', long = "continue", conflicts_with_all = ["resume", "ephemeral"], help = text::HELP_CONTINUE)]
    pub continue_session: bool,

    #[arg(short = 'r', long, value_name = "ID", conflicts_with = "ephemeral", help = text::HELP_RESUME)]
    pub resume: Option<String>,

    #[arg(long, help = text::HELP_EPHEMERAL)]
    pub ephemeral: bool,

    // At least 1: a turn that may not call the model at all could never succeed.
    #[arg(
        long,
        value_name = "N",
        default_value_t = 50,
        value_parser = clap::value_parser!(u32).range(1..),
        help = text::HELP_MAX_STEPS
    )]
    pub max_steps: u32,

    #[arg(short = 'C', long, value_name = "DIR", help = text::HELP_CWD)]
    pub cwd: Option<PathBuf>,

    #[arg(long, help = text::HELP_JSON)]
    pub json: bool,
}

/// The commands besides running the agent.
// Plain comments on the variants, as for `ProviderKind`: clap would show doc
// comments in `--help`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    // `yular login openai`
    #[command(about = text::HELP_LOGIN)]
    Login {
        #[arg(value_enum, help = text::HELP_SIGN_IN_PROVIDER)]
        provider: SignInProvider,
        #[arg(long, help = text::HELP_PASTE_CODE)]
        paste_code: bool,
    },
    // `yular logout openai [--forget]`
    #[command(about = text::HELP_LOGOUT)]
    Logout {
        #[arg(value_enum, help = text::HELP_SIGN_IN_PROVIDER)]
        provider: SignInProvider,
        #[arg(long, help = text::HELP_FORGET)]
        forget: bool,
    },
    #[command(about = text::HELP_SESSIONS)]
    Sessions {
        #[arg(long, help = text::HELP_SESSIONS_ALL)]
        all: bool,
    },
    // `yular auth`
    #[command(about = text::HELP_AUTH)]
    Auth,
    // `yular mcp`
    #[command(about = text::HELP_MCP)]
    Mcp,
}

/// The providers with a browser sign-in route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SignInProvider {
    // Unsanctioned Claude subscription sign-in.
    Anthropic,
    // Sign in with ChatGPT.
    #[value(name = "openai")]
    OpenAi,
}

impl Args {
    /// The one-shot prompt, whether it was given as `PROMPT` or `-p PROMPT`.
    pub fn prompt(&self) -> Option<&str> {
        self.positional_prompt
            .as_deref()
            .or(self.prompt_option.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("yular").chain(args.iter().copied()))
    }

    #[test]
    fn no_arguments_means_an_interactive_session_with_defaults() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.prompt(), None);
        assert_eq!(args.provider, None);
        assert_eq!(args.model, None);
        assert!(!args.yes);
        assert_eq!(args.max_steps, 50);
        assert_eq!(args.cwd, None);
    }

    #[test]
    fn the_prompt_can_be_positional_or_an_option() {
        assert_eq!(
            parse(&["fix the bug"]).unwrap().prompt(),
            Some("fix the bug")
        );
        assert_eq!(parse(&["-p", "fix it"]).unwrap().prompt(), Some("fix it"));
        assert_eq!(
            parse(&["--prompt", "fix it"]).unwrap().prompt(),
            Some("fix it")
        );
    }

    #[test]
    fn giving_the_prompt_twice_is_an_error() {
        let error = parse(&["one", "-p", "two"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn every_option_is_read() {
        let args = parse(&[
            "--provider",
            "openai",
            "--model",
            "gpt-test",
            "-y",
            "--max-steps",
            "7",
            "-C",
            "some/dir",
            "hello",
        ])
        .unwrap();
        assert_eq!(args.provider, Some(ProviderKind::OpenAi));
        assert_eq!(args.model.as_deref(), Some("gpt-test"));
        assert!(args.yes);
        assert_eq!(args.max_steps, 7);
        assert_eq!(args.cwd, Some(PathBuf::from("some/dir")));
        assert_eq!(args.prompt(), Some("hello"));
    }

    #[test]
    fn long_forms_are_accepted() {
        let args = parse(&["--provider", "anthropic", "--yes", "--cwd", "x"]).unwrap();
        assert_eq!(args.provider, Some(ProviderKind::Anthropic));
        assert!(args.yes);
        assert_eq!(args.cwd, Some(PathBuf::from("x")));
    }

    #[test]
    fn bad_values_are_rejected() {
        assert_eq!(
            parse(&["--provider", "gemini"]).unwrap_err().kind(),
            ErrorKind::InvalidValue
        );
        assert_eq!(
            parse(&["--max-steps", "0"]).unwrap_err().kind(),
            ErrorKind::ValueValidation
        );
        assert_eq!(
            parse(&["--max-steps", "many"]).unwrap_err().kind(),
            ErrorKind::ValueValidation
        );
    }

    #[test]
    fn version_and_help_are_available() {
        assert_eq!(
            parse(&["--version"]).unwrap_err().kind(),
            ErrorKind::DisplayVersion
        );
        assert_eq!(
            parse(&["--help"]).unwrap_err().kind(),
            ErrorKind::DisplayHelp
        );
    }

    #[test]
    fn the_commands_are_recognised() {
        assert_eq!(
            parse(&["login", "openai"]).unwrap().command,
            Some(Command::Login {
                provider: SignInProvider::OpenAi,
                paste_code: false,
            })
        );
        assert_eq!(
            parse(&["logout", "openai"]).unwrap().command,
            Some(Command::Logout {
                provider: SignInProvider::OpenAi,
                forget: false
            })
        );
        assert_eq!(
            parse(&["logout", "openai", "--forget"]).unwrap().command,
            Some(Command::Logout {
                provider: SignInProvider::OpenAi,
                forget: true
            })
        );
        assert_eq!(parse(&["auth"]).unwrap().command, Some(Command::Auth));
        assert_eq!(parse(&["mcp"]).unwrap().command, Some(Command::Mcp));
        assert!(parse(&["mcp", "--json"]).is_err());
    }

    #[test]
    fn prompts_still_work_next_to_the_commands() {
        let args = parse(&["login to the server and fix the bug"]).unwrap();
        assert_eq!(args.command, None);
        assert_eq!(args.prompt(), Some("login to the server and fix the bug"));
        let args = parse(&["--provider", "openai", "-p", "auth"]).unwrap();
        assert_eq!(args.command, None);
        assert_eq!(args.prompt(), Some("auth"));
    }

    #[test]
    fn both_sign_ins_require_a_provider() {
        assert_eq!(
            parse(&["login", "anthropic"]).unwrap().command,
            Some(Command::Login {
                provider: SignInProvider::Anthropic,
                paste_code: false,
            })
        );
        assert_eq!(
            parse(&["login"]).unwrap_err().kind(),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn options_and_commands_do_not_mix() {
        assert!(parse(&["--yes", "login", "openai"]).is_err());
    }

    #[test]
    fn the_argument_definitions_are_consistent() {
        // clap checks for clashing names and similar mistakes here, instead of
        // at the first run of the program.
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn session_flags_and_commands_parse_and_conflict_deliberately() {
        let parse = |args: &[&str]| {
            Args::try_parse_from(std::iter::once("yular").chain(args.iter().copied()))
        };
        assert!(parse(&["-c", "task"]).unwrap().continue_session);
        assert_eq!(
            parse(&["-r", "abcd", "task"]).unwrap().resume.as_deref(),
            Some("abcd")
        );
        assert!(parse(&["--ephemeral", "task"]).unwrap().ephemeral);
        assert_eq!(
            parse(&["sessions"]).unwrap().command,
            Some(Command::Sessions { all: false })
        );
        assert_eq!(
            parse(&["sessions", "--all"]).unwrap().command,
            Some(Command::Sessions { all: true })
        );
        for args in [
            &["-c", "-r", "abcd"][..],
            &["-c", "--ephemeral"],
            &["-r", "abcd", "--ephemeral"],
        ] {
            assert!(parse(args).is_err());
        }
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("yular").chain(args.iter().copied()))
    }

    #[test]
    fn json_output_is_off_unless_asked_for() {
        assert!(!parse(&[]).unwrap().json);
        assert!(!parse(&["fix it"]).unwrap().json);
    }

    #[test]
    fn json_output_works_with_every_way_of_giving_prompts() {
        let args = parse(&["--json"]).unwrap();
        assert!(args.json);
        assert_eq!(args.prompt(), None);
        let args = parse(&["--json", "fix it"]).unwrap();
        assert!(args.json);
        assert_eq!(args.prompt(), Some("fix it"));
        let args = parse(&["--json", "-p", "fix it", "--yes"]).unwrap();
        assert!(args.json && args.yes);
        assert_eq!(args.prompt(), Some("fix it"));
    }

    #[test]
    fn json_output_cannot_be_combined_with_a_command() {
        for args in [
            &["--json", "login", "openai"][..],
            &["--json", "logout", "anthropic"],
            &["--json", "sessions", "--all"],
            &["sessions", "--json"],
            &["auth", "--json"],
            &["login", "openai", "--json"],
        ] {
            assert!(parse(args).is_err(), "{args:?} was accepted");
        }
        // After an option, a lone command name is a prompt, as with any other
        // option; it never runs the command.
        for name in ["sessions", "auth"] {
            let args = parse(&["--json", name]).unwrap();
            assert_eq!(args.command, None);
            assert_eq!(args.prompt(), Some(name));
        }
    }
}

#[cfg(test)]
mod paste_code_tests {
    use super::*;
    #[test]
    fn pasted_sign_in_parses_and_is_explained_in_help() {
        let args = Args::try_parse_from(["yular", "login", "anthropic", "--paste-code"]).unwrap();
        assert_eq!(
            args.command,
            Some(Command::Login {
                provider: SignInProvider::Anthropic,
                paste_code: true
            })
        );
        let help = Args::try_parse_from(["yular", "login", "--help"])
            .unwrap_err()
            .to_string();
        assert!(help.contains("--paste-code"));
        assert!(help.contains("input is hidden"));
        let error = yular_providers::anthropic::subscription::SignInError::TimedOut;
        assert!(
            text::subscription_sign_in_error(&error, false)
                .contains("yular login anthropic --paste-code")
        );
    }
}

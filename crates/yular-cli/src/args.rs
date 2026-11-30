//! The command-line arguments.

use std::path::PathBuf;

use clap::Parser;

use crate::setup::ProviderKind;
use crate::text;

// Help texts come from `text` instead of doc comments, so that they live with
// every other user-facing string and can be translated in one place.
#[derive(Debug, Parser)]
#[command(name = "yular", version, about = text::ABOUT)]
pub struct Args {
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
    fn the_argument_definitions_are_consistent() {
        // clap checks for clashing names and similar mistakes here, instead of
        // at the first run of the program.
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}

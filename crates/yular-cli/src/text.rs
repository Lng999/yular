//! Every piece of text the command line shows to the user.
//!
//! Keeping it all here, rather than scattered through the code, means a
//! translation only has to touch this one file.

use yular_core::AgentError;
use yular_protocol::Usage;
use yular_providers::ProviderError;

use crate::setup::{ProviderKind, SetupError};

// --- Command-line help -------------------------------------------------------

/// The one-line description in `--help`.
pub const ABOUT: &str = "A coding agent that works in your terminal.";
/// Help for the prompt argument.
pub const HELP_PROMPT: &str =
    "Run this one prompt and exit. Without it, yular reads prompts line by line until /exit";
/// Help for `--provider`.
pub const HELP_PROVIDER: &str =
    "The model provider to use [default: Anthropic if ANTHROPIC_API_KEY is set, otherwise OpenAI]";
/// Help for `--model`.
pub const HELP_MODEL: &str = "The model to use [default: the provider's default model]";
/// Help for `--yes`.
pub const HELP_YES: &str = "Approve every tool call without asking";
/// Help for `--max-steps`.
pub const HELP_MAX_STEPS: &str = "The most model calls one turn may make";
/// Help for `--cwd`.
pub const HELP_CWD: &str = "The directory to work in [default: the current directory]";

// --- Interactive session -----------------------------------------------------

/// Shown once at the start of an interactive session.
pub fn banner(version: &str, provider: &str, model: &str) -> String {
    format!("yular {version} ({provider}, {model}). Type /exit to quit.")
}

/// Shown before each line the user types.
pub const INPUT_PROMPT: &str = "> ";

/// The command that ends an interactive session.
pub const EXIT_COMMAND: &str = "/exit";

// --- Progress ----------------------------------------------------------------

/// The progress line shown when a tool call starts.
pub fn tool_started(summary: &str) -> String {
    format!("* {summary}")
}

/// The progress line shown when a tool call ends.
pub fn tool_finished(content: &str, is_error: bool) -> String {
    if !is_error {
        return "  done".to_owned();
    }
    // Errors can be long (a compiler's output, say); the model gets all of
    // it, the user gets the line that usually says what went wrong.
    match content.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(first_line) => format!("  error: {first_line}"),
        None => "  error".to_owned(),
    }
}

/// The token summary printed at the end of each turn.
///
/// "input" counts every input token that was not read from the cache, which
/// includes tokens written to it, so the three numbers add up to everything
/// the provider processed and produced.
pub fn turn_usage(usage: &Usage) -> String {
    let input = usage.input_tokens + usage.cache_creation_input_tokens;
    format!(
        "tokens: {input} input, {} cached, {} output",
        usage.cache_read_input_tokens, usage.output_tokens
    )
}

// --- Approval ----------------------------------------------------------------

/// The question asked before a tool call that changes something.
pub fn approval_prompt(summary: &str) -> String {
    format!("Allow {summary}? [y]es / [n]o / [a]lways: ")
}

/// Shown to the user when a tool call is denied because nobody can be asked.
pub fn denied_without_terminal(summary: &str) -> String {
    format!("* {summary}: denied, because input is not a terminal (rerun with --yes to allow it)")
}

/// Sent to the model as the reason for that denial, so it can tell the user.
pub const NO_ONE_TO_APPROVE: &str = "No one is available to approve tool calls, because yular \
is not running in an interactive terminal. The user must rerun yular with --yes to allow tool \
calls that change anything.";

// --- Errors ------------------------------------------------------------------

/// Shown when the one-shot prompt is empty.
pub const EMPTY_PROMPT: &str = "error: the prompt is empty.";

/// Explains why yular could not start.
pub fn setup_error(error: &SetupError) -> String {
    match error {
        SetupError::NoApiKey => format!(
            "error: no API key found. Set {} to use Anthropic, or {} to use OpenAI.",
            ProviderKind::Anthropic.api_key_var(),
            ProviderKind::OpenAi.api_key_var(),
        ),
        SetupError::MissingApiKey(kind) => format!(
            "error: --provider {} needs an API key. Set the {} environment variable.",
            kind.name(),
            kind.api_key_var(),
        ),
        SetupError::NoCurrentDirectory(reason) => {
            format!("error: cannot determine the current directory: {reason}")
        }
        SetupError::NotADirectory(path) => {
            format!("error: {} is not a directory.", path.display())
        }
    }
}

/// Explains why a turn failed, and what the user can do about it.
pub fn agent_error(error: &AgentError, provider: ProviderKind) -> String {
    let message = match error {
        AgentError::StepLimit { max_steps } => format!(
            "stopped after {max_steps} model calls without finishing. Send another message to \
             let it continue, or allow more with --max-steps."
        ),
        AgentError::Provider(error) => provider_error(error, provider),
    };
    format!("error: {message}")
}

fn provider_error(error: &ProviderError, provider: ProviderKind) -> String {
    match error {
        ProviderError::Auth(message) => format!(
            "the provider did not accept the API key ({message}). Check that {} holds a valid \
             key.",
            provider.api_key_var()
        ),
        ProviderError::RateLimited {
            retry_after,
            message,
        } => match retry_after {
            Some(wait) => format!(
                "the provider is limiting requests ({message}). Try again in {} seconds.",
                wait.as_secs().max(1)
            ),
            None => format!("the provider is limiting requests ({message}). Try again shortly."),
        },
        ProviderError::Overloaded(message) => {
            format!("the provider is overloaded ({message}). Try again in a little while.")
        }
        ProviderError::InvalidRequest(message) => format!(
            "the provider rejected the request: {message}. Check the model name given with \
             --model."
        ),
        ProviderError::Api { status, message } => {
            format!("the provider returned an error (HTTP {status}): {message}")
        }
        ProviderError::Network(message) => format!(
            "could not reach the provider: {message}. Check your internet connection, or set \
             {} if you need to go through a proxy.",
            provider.base_url_var()
        ),
        ProviderError::Protocol(message) => {
            format!("the provider sent a response yular could not understand: {message}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn a_successful_tool_call_is_one_short_line() {
        assert_eq!(tool_finished("lots\nof\noutput", false), "  done");
    }

    #[test]
    fn a_failed_tool_call_shows_the_first_non_empty_line() {
        assert_eq!(
            tool_finished("\n  file not found  \nmore detail", true),
            "  error: file not found"
        );
        assert_eq!(tool_finished("", true), "  error");
    }

    #[test]
    fn the_usage_line_counts_cache_writes_as_input() {
        let usage = Usage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_input_tokens: 3000,
            cache_creation_input_tokens: 50,
        };
        assert_eq!(
            turn_usage(&usage),
            "tokens: 150 input, 3000 cached, 20 output"
        );
    }

    #[test]
    fn the_approval_prompt_shows_the_summary_and_the_choices() {
        assert_eq!(
            approval_prompt("edit src/main.rs"),
            "Allow edit src/main.rs? [y]es / [n]o / [a]lways: "
        );
    }

    #[test]
    fn a_missing_key_names_the_variables_to_set() {
        let text = setup_error(&SetupError::NoApiKey);
        assert!(text.contains("ANTHROPIC_API_KEY"));
        assert!(text.contains("OPENAI_API_KEY"));
        let text = setup_error(&SetupError::MissingApiKey(ProviderKind::OpenAi));
        assert!(text.contains("--provider openai"));
        assert!(text.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn a_bad_directory_is_named() {
        let text = setup_error(&SetupError::NotADirectory(PathBuf::from("missing-dir")));
        assert!(text.contains("missing-dir"));
    }

    #[test]
    fn an_auth_error_points_at_the_right_variable() {
        let error = AgentError::Provider(ProviderError::Auth("invalid x-api-key".into()));
        let text = agent_error(&error, ProviderKind::Anthropic);
        assert!(text.starts_with("error: "));
        assert!(text.contains("ANTHROPIC_API_KEY"));
        assert!(text.contains("invalid x-api-key"));
    }

    #[test]
    fn a_network_error_mentions_the_base_url_variable() {
        let error = AgentError::Provider(ProviderError::Network("timed out".into()));
        assert!(agent_error(&error, ProviderKind::OpenAi).contains("OPENAI_BASE_URL"));
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        let error = AgentError::Provider(ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
            message: "slow down".into(),
        });
        assert!(agent_error(&error, ProviderKind::Anthropic).contains("30 seconds"));
    }

    #[test]
    fn the_step_limit_explains_how_to_continue() {
        let text = agent_error(
            &AgentError::StepLimit { max_steps: 50 },
            ProviderKind::Anthropic,
        );
        assert!(text.contains("50"));
        assert!(text.contains("--max-steps"));
    }
}

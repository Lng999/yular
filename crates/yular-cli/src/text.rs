//! Every piece of text the command line shows to the user.
//!
//! Keeping it all here, rather than scattered through the code, means a
//! translation only has to touch this one file.

use std::path::Path;
use std::time::{Duration, SystemTime};

use yular_protocol::Usage;
use yular_protocol::{CompactionTrigger, ErrorInfo, ErrorKind, RememberOption};
use yular_providers::ProviderError;
use yular_providers::openai::chatgpt::{
    SignInError, SignInState, SignInSummary, SignOutOutcome, StoreError, USAGE_SETTINGS_URL,
};

use crate::setup::{CredentialKind, ProviderKind, SetupError};

// --- Command-line help -------------------------------------------------------

/// The one-line description in `--help`.
pub const ABOUT: &str = "A coding agent that works in your terminal.";
/// Help for the prompt argument.
pub const HELP_PROMPT: &str = "Run this one prompt and exit. Without it, yular opens the \
interactive interface in a terminal, or reads prompts line by line until /exit when input is \
piped";
/// Help for `--provider`.
pub const HELP_PROVIDER: &str = "The model provider to use [default: Anthropic if \
ANTHROPIC_API_KEY, then OPENAI_API_KEY, then a ChatGPT sign-in, then a Claude subscription sign-in]";
/// Help for `--model`.
pub const HELP_MODEL: &str =
    "The model to use [default: provider default for new sessions, stored model on resume]";
/// Help for `--yes`.
pub const HELP_YES: &str = "Allow tool calls without asking, except deny rules and protected paths";
/// Help for `--max-steps`.
pub const HELP_MAX_STEPS: &str = "The most model calls one turn may make";
/// Help for `--cwd`.
pub const HELP_CWD: &str = "The directory to work in [default: the current directory]";
/// Help for `--json`.
pub const HELP_JSON: &str = "Print JSON Lines on stdout instead of text: a session header, then \
every session event. Nothing is asked; calls that need approval are denied unless --yes or a \
rule allows them";
/// Help for `yular login`.
pub const HELP_LOGIN: &str = "Sign in with a plan: openai for ChatGPT, anthropic for unsanctioned Claude subscription access";
/// Manual subscription sign-in uses a console redirect and hidden pasted input.
pub const HELP_PASTE_CODE: &str = "Anthropic only: use the console redirect and paste code#state instead of a local callback (input is hidden)";
/// Rejects a provider/flag combination before starting any OAuth flow.
pub const PASTE_CODE_ANTHROPIC_ONLY: &str =
    "error: --paste-code is available only with `yular login anthropic`.";
/// Instruction before reading a secret from the terminal or a pipe.
pub const CLAUDE_PASTE_PROMPT: &str =
    "Complete sign-in in a browser, then paste code#state here and press Enter (input is hidden):";
/// Do not echo underlying input errors or the pasted value.
pub const CLAUDE_PASTE_READ_FAILED: &str =
    "error: could not read the authorization code. Run `yular login anthropic --paste-code` again.";
/// Help for `yular logout`.
pub const HELP_LOGOUT: &str = "Sign out and remove the stored tokens";
/// Help for `yular auth`.
pub const HELP_AUTH: &str = "Show which credentials are set up, without showing any secret";
/// Help for the provider argument of `login` and `logout`.
pub const HELP_SIGN_IN_PROVIDER: &str =
    "Required provider: openai (ChatGPT) or anthropic (unsanctioned Claude subscription)";
/// Help for `yular logout --forget`.
pub const HELP_FORGET: &str = "Also forget yular's registration with this account, so the next \
sign-in registers yular again (needed to switch to another ChatGPT account). \
Anthropic logout always removes its entire credentials file";

// --- Privacy in printed lines -------------------------------------------------

/// An email address as yular prints it: the first character, an ellipsis
/// and the domain, such as `m…@example.com`.
///
/// People paste terminal output into bug reports, so the full address is
/// never printed; it stays in the credentials file. Something without an
/// `@` is not shown at all.
pub fn masked_email(email: &str) -> String {
    match email.rsplit_once('@') {
        Some((local, domain)) => match local.chars().next() {
            Some(first) => format!("{first}…@{domain}"),
            None => format!("…@{domain}"),
        },
        None => "…".to_owned(),
    }
}

/// A path as yular prints it: inside the user's home directory it starts
/// with `~`, so the user name in the home directory's path is not shown.
pub fn display_path(path: &Path) -> String {
    home_relative(path, dirs::home_dir().as_deref())
}

/// [`display_path`] with the home directory given, so it can be tested.
fn home_relative(path: &Path, home: Option<&Path>) -> String {
    let path = yular_core::normalise_canonical_path(path);
    let home = home.map(yular_core::normalise_canonical_path);
    let rest = home
        .as_deref()
        .filter(|home| !home.as_os_str().is_empty())
        .and_then(|home| path.strip_prefix(home).ok());
    match rest {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

// --- Interactive session -----------------------------------------------------

/// Shown once at the start of an interactive session.
pub fn banner(version: &str, provider: &str, model: &str) -> String {
    format!("yular {version} ({provider}, {model}). Type /exit to quit.")
}

/// Shown before each line the user types.
pub const INPUT_PROMPT: &str = "> ";

/// The command that ends an interactive session.
pub const EXIT_COMMAND: &str = "/exit";

/// The one line shown at the start of a session that uses a ChatGPT
/// sign-in. OpenAI's UI guidelines ask apps to show "Using ChatGPT plan" with
/// a "Manage usage" link wherever requests use the plan.
pub fn using_chatgpt_plan(email: Option<&str>) -> String {
    match email {
        Some(email) => format!(
            "Using ChatGPT plan ({}). Manage usage: {USAGE_SETTINGS_URL}",
            masked_email(email)
        ),
        None => format!("Using ChatGPT plan. Manage usage: {USAGE_SETTINGS_URL}"),
    }
}

// --- Terminal interface ------------------------------------------------------

/// The credentials of a session as the interface shows them, in the status
/// bar and the banner. `account` is the ChatGPT account, already masked.
pub fn credential_label(kind: CredentialKind, account: Option<&str>) -> String {
    match (kind, account) {
        (CredentialKind::ApiKey(_), _) => "API key".to_owned(),
        (CredentialKind::ChatGptSignIn, Some(account)) => format!("ChatGPT plan ({account})"),
        (CredentialKind::ChatGptSignIn, None) => "ChatGPT plan".to_owned(),
        (CredentialKind::ClaudeSignIn, _) => "Claude subscription".to_owned(),
    }
}

/// Why a sign-in failed when it printed no error line of its own.
pub const SIGN_IN_INCOMPLETE: &str = "the sign-in did not complete.";

/// Why a sign-out failed when it printed no error line of its own.
pub const SIGN_OUT_INCOMPLETE: &str = "the sign-out did not complete.";

/// The terminal interface stopped because the terminal failed, printed once
/// the terminal is back to normal.
pub fn interface_error(error: &std::io::Error) -> String {
    format!("error: the terminal interface stopped: {error}")
}

// --- Signing in and out -----------------------------------------------------

/// Shown before the browser opens. "Continue with ChatGPT" is the label
/// OpenAI's guidelines prescribe for the action that starts the sign-in.
pub fn sign_in_url(url: &str) -> String {
    format!(
        "Continue with ChatGPT in your browser. If it does not open, go to this address:\n\n  \
         {url}\n"
    )
}

/// Shown when the browser could not be opened.
pub const BROWSER_NOT_OPENED: &str =
    "Could not open a browser. Open the address above in a browser on this computer.";

/// Shown while waiting for the browser.
pub const WAITING_FOR_BROWSER: &str =
    "Waiting for you to finish in the browser (press Ctrl-C to cancel)...";

/// The page the browser shows after a successful sign-in.
pub const BROWSER_PAGE_SUCCESS: &str =
    "You are signed in to yular with ChatGPT. You can close this tab and return to the terminal.";

/// The page the browser shows after a failed sign-in.
pub const BROWSER_PAGE_FAILURE: &str =
    "The sign-in did not complete. Return to the terminal to see why.";

/// The page shown for a request to yular's sign-in address that does not
/// belong to the sign-in in progress. The sign-in keeps waiting.
pub const BROWSER_PAGE_WRONG_ATTEMPT: &str = "This page does not belong to the sign-in yular is \
waiting for, so it was ignored. If you are signing in, finish in the tab yular opened.";

/// Confirms a sign-in.
pub fn signed_in(email: Option<&str>, credentials_path: &Path) -> String {
    let who = email.map_or_else(String::new, |email| format!(" as {}", masked_email(email)));
    format!(
        "Signed in with ChatGPT{who}. The tokens are stored in {}.",
        display_path(credentials_path)
    )
}

/// Shown after the first sign-in with ChatGPT plan usage, as OpenAI's
/// guidelines ask ("You're using your ChatGPT plan").
pub fn first_sign_in_notice() -> String {
    format!(
        "You're using your ChatGPT plan: model requests yular makes with this sign-in count \
         against your ChatGPT plan's usage limits. Manage usage: {USAGE_SETTINGS_URL}"
    )
}

/// Shown after signing in when an API key would take precedence.
pub const API_KEY_TAKES_PRECEDENCE: &str = "Note: OPENAI_API_KEY is set, so yular uses that key \
for OpenAI instead of this sign-in until you unset it.";

/// Shown when the user signed in but did not grant the ChatGPT plan
/// permission. OpenAI's docs ask apps to offer a clear choice here.
pub fn plan_usage_not_granted(email: Option<&str>) -> String {
    let who = email.map_or_else(String::new, |email| format!(" as {}", masked_email(email)));
    format!(
        "error: you signed in{who}, but did not allow yular to use your ChatGPT plan, so this \
         sign-in cannot be used for model requests. To use your plan, run `yular login openai` \
         again and allow it. To pay through the OpenAI API instead, set OPENAI_API_KEY."
    )
}

/// Explains why a sign-in failed.
pub fn sign_in_error(error: &SignInError) -> String {
    let message = match error {
        SignInError::Store(error) => store_error(error),
        SignInError::Listener(reason) => {
            format!("could not start the local listener the browser returns to: {reason}")
        }
        SignInError::TimedOut => {
            "the sign-in timed out. Run `yular login openai` to try again.".to_owned()
        }
        SignInError::Denied => "the sign-in was cancelled in the browser. Nothing was saved. To \
            use yular with OpenAI, run `yular login openai` again, or set OPENAI_API_KEY."
            .to_owned(),
        SignInError::Authorization(detail) => {
            format!("OpenAI did not complete the sign-in ({detail}).")
        }
        SignInError::MissingCode => {
            "the browser returned without a sign-in code. Run `yular login openai` to try again."
                .to_owned()
        }
        SignInError::RegistrationIncomplete => "OpenAI did not finish registering yular for your \
            account (no client ID was returned). Run `yular login openai` to try again."
            .to_owned(),
        SignInError::ClientIdMismatch => "OpenAI returned a different registration than the one \
            yular has for this account, so the result was not used. To register again, run \
            `yular logout openai --forget` and then `yular login openai`."
            .to_owned(),
        SignInError::InvalidGrant => "the sign-in code expired or was already used. Run `yular \
            login openai` to try again."
            .to_owned(),
        SignInError::TokenRequest(detail) => {
            format!("OpenAI refused to issue tokens ({detail}).")
        }
        SignInError::Network(detail) => format!(
            "could not reach OpenAI: {detail}. Check your internet connection and try again."
        ),
        SignInError::Protocol(detail) => {
            format!("OpenAI sent an answer yular could not understand: {detail}")
        }
        SignInError::IdToken(detail) => format!(
            "the identity OpenAI returned could not be verified ({detail}), so nothing was saved."
        ),
        SignInError::AccountMismatch => "you signed in to a different ChatGPT account than the \
            one yular is registered for, so nothing was changed. yular keeps one ChatGPT \
            account. To switch, run `yular logout openai --forget` and then `yular login openai`."
            .to_owned(),
    };
    format!("error: {message}")
}

/// Reports a credentials file that could not be read or written.
pub fn store_error(error: &StoreError) -> String {
    match error {
        StoreError::Io { path, source } => {
            format!("could not use {}: {source}", display_path(path))
        }
        StoreError::Corrupt { path, reason } => format!(
            "{} is damaged ({reason}). Delete it and run `yular login openai` again.",
            display_path(path)
        ),
        StoreError::Locked { path } => format!(
            "{} is locked by another yular process. Try again in a moment.",
            display_path(path)
        ),
    }
}

/// Confirms signing out.
pub fn signed_out(outcome: &SignOutOutcome, forget: bool) -> String {
    let forgotten = if forget {
        " yular's registration with this account was forgotten too."
    } else {
        ""
    };
    match outcome {
        SignOutOutcome::NotSignedIn if forget => {
            "You were not signed in. yular's registration with ChatGPT, if any, was forgotten."
                .to_owned()
        }
        SignOutOutcome::NotSignedIn => "You were not signed in with ChatGPT.".to_owned(),
        SignOutOutcome::SignedOut {
            revocation_error: None,
        } => format!("Signed out: the stored tokens were revoked and removed.{forgotten}"),
        SignOutOutcome::SignedOut {
            revocation_error: Some(reason),
        } => format!(
            "Signed out: the stored tokens were removed, but OpenAI did not confirm that they \
             were revoked ({reason}). You can disconnect yular in your ChatGPT settings: \
             {USAGE_SETTINGS_URL}{forgotten}"
        ),
    }
}

// --- Status (`yular auth`) ----------------------------------------------------

/// One provider's API key line.
pub fn status_api_key(kind: ProviderKind, set: bool) -> String {
    let state = if set { "set" } else { "not set" };
    format!("  API key: {state} ({})", kind.api_key_var())
}

/// The heading of one provider's section.
pub fn status_provider(kind: ProviderKind) -> String {
    match kind {
        ProviderKind::Anthropic => "Anthropic".to_owned(),
        ProviderKind::OpenAi => "OpenAI".to_owned(),
    }
}

/// The ChatGPT sign-in line(s) of `yular auth`.
pub fn status_sign_in(
    summary: Option<&SignInSummary>,
    credentials_path: &Path,
    now: SystemTime,
) -> String {
    let Some(summary) = summary else {
        return "  ChatGPT sign-in: none (run `yular login openai` to sign in)".to_owned();
    };
    let who = summary
        .email
        .as_deref()
        .map_or_else(String::new, |email| format!(" as {}", masked_email(email)));
    let state = match &summary.state {
        SignInState::SignedOut => {
            "signed out (run `yular login openai` to sign in again)".to_owned()
        }
        SignInState::PlanUsageNotGranted => format!(
            "signed in{who}, but yular may not use your ChatGPT plan (run `yular login openai` \
             and allow it)"
        ),
        SignInState::SignedIn {
            access_token_expires_at,
            renewable_until,
        } => {
            let access = match access_token_expires_at.duration_since(now) {
                Ok(left) => format!("access token valid for {}", duration(left)),
                Err(_) => "access token expired; it is renewed on the next request".to_owned(),
            };
            let renewal = match renewable_until.map(|until| until.duration_since(now)) {
                Some(Ok(left)) => format!("; renewable for about {}", duration(left)),
                Some(Err(_)) => "; the renewal period has probably ended, so you may need to run \
                     `yular login openai` again"
                    .to_owned(),
                None => "; cannot be renewed".to_owned(),
            };
            format!("signed in{who} ({access}{renewal})")
        }
    };
    format!(
        "  ChatGPT sign-in: {state}\n  Credentials file: {}",
        display_path(credentials_path)
    )
}

/// Plain warning shown after the first stored Claude subscription sign-in.
pub const CLAUDE_FIRST_SIGN_IN_NOTICE: &str = "This route is not sanctioned by Anthropic. \
Anthropic's terms restrict subscription sign-in to its own apps; using it from yular may break \
those terms and can get your account limited or suspended. Anthropic can block this route at \
any time. Requests may be billed as paid extra usage instead of counting against your plan. \
An API key is the supported route. This integration has not been tried against the live service.";
/// Shown on each run so subscription billing is never promised.
pub const USING_CLAUDE_SUBSCRIPTION: &str = "Using Claude subscription sign-in (unsanctioned; \
requests may incur paid extra usage). Check usage in your Claude account.";
/// Key precedence is identical to the OpenAI route.
pub const ANTHROPIC_API_KEY_TAKES_PRECEDENCE: &str = "Note: ANTHROPIC_API_KEY is set, so yular \
uses that key for Anthropic instead of this sign-in until you unset it.";
/// Courtesy browser page; account identities are not inferred from opaque tokens.
pub const BROWSER_PAGE_CLAUDE_SUCCESS: &str = "You are signed in to yular with Claude. You can \
close this tab and return to the terminal.";

/// The subscription's authorization URL carries only state and a PKCE challenge.
pub fn subscription_sign_in_url(url: &str) -> String {
    format!("Sign in with a Claude subscription (unsanctioned):\n{url}")
}
/// Confirms where yular's own tokens were written.
pub fn subscription_signed_in(path: &Path) -> String {
    format!(
        "Signed in with Claude. The tokens are stored in {}.",
        display_path(path)
    )
}
/// Logout cannot claim revocation without an evidenced revocation endpoint.
pub fn subscription_signed_out(removed: bool) -> &'static str {
    if removed {
        "Signed out of Claude: yular's stored tokens were removed. Server-side revocation is not available through this integration."
    } else {
        "You were not signed in with Claude."
    }
}
/// Shared store diagnostics with the correct provider's recovery command.
pub fn subscription_store_error(error: &StoreError) -> String {
    store_error(error).replace("yular login openai", "yular login anthropic")
}
/// Safe sign-in failure details; no response body or token is displayed.
pub fn subscription_sign_in_error(
    error: &yular_providers::anthropic::subscription::SignInError,
    paste_code: bool,
) -> String {
    use yular_providers::anthropic::subscription::SignInError;
    let retry = if paste_code {
        "yular login anthropic --paste-code"
    } else {
        "yular login anthropic"
    };
    let message = match error {
        SignInError::Store(error) => format!("error: {}", subscription_store_error(error)),
        _ => format!(
            "error: Claude sign-in failed ({error}). Run `{retry}` to try again, or set ANTHROPIC_API_KEY for the supported route."
        ),
    };
    if paste_code {
        message
    } else {
        format!(
            "{message} If the local callback does not work, use `yular login anthropic --paste-code` to sign in from another browser."
        )
    }
}
/// Same status detail as ChatGPT, without inventing a refresh-token lifetime.
pub fn status_subscription(
    summary: Option<&yular_providers::anthropic::subscription::SignInSummary>,
    path: &Path,
    now: SystemTime,
) -> String {
    let Some(summary) = summary else {
        return "  Claude subscription sign-in: none (run `yular login anthropic` to sign in)"
            .into();
    };
    let access = match summary.access_token_expires_at.duration_since(now) {
        Ok(left) => format!("access token valid for {}", duration(left)),
        Err(_) if summary.renewable => {
            "access token expired; it is renewed on the next request".into()
        }
        Err(_) => "access token expired; run `yular login anthropic` again".into(),
    };
    let renewal = if summary.renewable {
        "can be renewed"
    } else {
        "cannot be renewed"
    };
    format!(
        "  Claude subscription sign-in: signed in ({access}; {renewal}; unsanctioned)\n  Credentials file: {}",
        display_path(path)
    )
}

/// The line of `yular auth` that says what a plain `yular` would use.
pub fn status_default(choice: Option<CredentialKind>) -> String {
    let what = match choice {
        Some(CredentialKind::ApiKey(ProviderKind::Anthropic)) => "Anthropic with ANTHROPIC_API_KEY",
        Some(CredentialKind::ApiKey(ProviderKind::OpenAi)) => "OpenAI with OPENAI_API_KEY",
        Some(CredentialKind::ChatGptSignIn) => "OpenAI with your ChatGPT sign-in",
        Some(CredentialKind::ClaudeSignIn) => {
            "Anthropic with your Claude subscription sign-in (unsanctioned)"
        }
        None => "nothing yet: no credentials are set up",
    };
    format!("Without --provider, yular uses: {what}")
}

/// A rough, readable length of time.
fn duration(length: Duration) -> String {
    let minutes = length.as_secs() / 60;
    match minutes {
        0 => "less than a minute".to_owned(),
        1 => "1 minute".to_owned(),
        2..=119 => format!("{minutes} minutes"),
        _ if minutes < 48 * 60 => format!("{} hours", minutes / 60),
        _ => format!("{} days", minutes / (24 * 60)),
    }
}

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

/// Said when the core starts replacing the older part of the conversation
/// with a summary, with why.
pub fn compaction_started(trigger: CompactionTrigger, messages: u64) -> String {
    let why = match trigger {
        CompactionTrigger::Manual => "compacting the conversation",
        CompactionTrigger::Automatic => "the conversation is getting long; compacting it",
        CompactionTrigger::Recovery => {
            "the conversation no longer fits in the model's context window; compacting it"
        }
    };
    format!("{why} ({messages} messages)…")
}

/// Said when the conversation was compacted, with what the summary cost.
pub fn compaction_finished(before: u64, after: u64, usage: &Usage) -> String {
    format!(
        "compacted: {before} → {after} messages ({})",
        turn_usage(usage)
    )
}

/// Said when compacting failed; the conversation is as it was.
pub fn compaction_failed(error: &str) -> String {
    format!(
        "compacting failed, the conversation is unchanged: {}",
        error.lines().next().unwrap_or("").trim()
    )
}

/// Said when compacting was cancelled.
pub const COMPACTION_INTERRUPTED: &str = "compacting cancelled, the conversation is unchanged";

/// The longest error shown in a retry line; the whole error comes with the
/// turn's failure if the retries do not help.
const MAX_RETRY_ERROR_CHARS: usize = 160;

/// The progress line shown before a failed model call is made again.
///
/// `attempt` is the attempt that failed, as the `retrying` event counts it;
/// the line names the attempt that comes next, such as "retrying in 2s
/// (attempt 3 of 5)", because that is the one the user is waiting for.
pub fn retrying(attempt: u32, max_attempts: u32, delay_ms: u64, error: &str) -> String {
    let first_line = error.lines().next().unwrap_or("").trim();
    let mut short: String = first_line.chars().take(MAX_RETRY_ERROR_CHARS).collect();
    if short.len() < error.trim().len() {
        short.push('…');
    }
    format!(
        "retrying in {} (attempt {} of {max_attempts}): {short}",
        short_delay(delay_ms),
        attempt.saturating_add(1)
    )
}

/// A wait of a few seconds as a short, exact-enough figure: `2s`, `1.5s`,
/// `17s`.
fn short_delay(millis: u64) -> String {
    if millis % 1000 == 0 || millis >= 10_000 {
        format!("{}s", (millis + 500) / 1000)
    } else {
        format!("{:.1}s", millis as f64 / 1000.0)
    }
}

// --- Approval ----------------------------------------------------------------

/// The question asked before a tool call that changes something.
pub fn approval_prompt(summary: &str, options: &[RememberOption]) -> String {
    let mut prompt = format!("Allow {summary}? [y]es");
    for (index, option) in options.iter().enumerate() {
        prompt.push_str(&format!(" / [{}] {}", index + 1, option.label));
    }
    prompt.push_str(" / [n]o: ");
    prompt
}

/// Shown to the user when a tool call is denied because nobody can be asked.
pub fn denied_without_terminal(summary: &str) -> String {
    format!("* {summary}: denied, because input is not a terminal (rerun with --yes to allow it)")
}

/// Sent to the model as the reason for that denial, so it can tell the user.
pub const NO_ONE_TO_APPROVE: &str = "No one is available to approve tool calls, because yular \
is not running in an interactive terminal. The user must rerun yular with --yes to allow tool \
calls that require approval.";

// --- Errors ------------------------------------------------------------------

/// Shown when the one-shot prompt is empty.
pub const EMPTY_PROMPT: &str = "error: the prompt is empty.";

/// Explains why yular could not start.
pub fn setup_error(error: &SetupError) -> String {
    match error {
        SetupError::NoApiKey => format!(
            "error: no credentials found. Set {} to use Anthropic, set {} to use OpenAI, or run \
             `yular login openai` for ChatGPT or `yular login anthropic` for unsanctioned Claude subscription access.",
            ProviderKind::Anthropic.api_key_var(),
            ProviderKind::OpenAi.api_key_var(),
        ),
        SetupError::MissingApiKey(ProviderKind::OpenAi) => format!(
            "error: --provider openai needs an API key or a ChatGPT sign-in. Set the {} \
             environment variable, or run `yular login openai`.",
            ProviderKind::OpenAi.api_key_var(),
        ),
        SetupError::MissingApiKey(kind) => format!(
            "error: --provider {} needs credentials. Set {} for the supported route, or run `yular login anthropic` for unsanctioned Claude subscription access.",
            kind.name(),
            kind.api_key_var()
        ),
        SetupError::SignInNotUsable => plan_usage_not_granted(None),
        SetupError::SignInUnreadable(reason) => format!(
            "error: the stored ChatGPT sign-in could not be read ({reason}). Run `yular login \
             openai` to sign in again, or set OPENAI_API_KEY."
        ),
        SetupError::SubscriptionUnreadable(reason) => format!(
            "error: the stored Claude subscription sign-in could not be read ({reason}). Run `yular login anthropic` again, or set ANTHROPIC_API_KEY."
        ),
        SetupError::NoConfigDirectory => "error: this system has no per-user configuration \
            directory, so yular has nowhere to keep a sign-in."
            .to_owned(),
        SetupError::NoCurrentDirectory(reason) => {
            format!("error: cannot determine the current directory: {reason}")
        }
        SetupError::NotADirectory(path) => {
            format!("error: {} is not a directory.", display_path(path))
        }
    }
}

/// Explains why a turn failed, and what the user can do about it.
pub fn agent_error(error: &ErrorInfo, credentials: impl Into<CredentialKind>) -> String {
    let credentials = credentials.into();
    // Provider also covers local history validation. Only reconstruct an
    // HTTP error when the core preserved its complete HTTP display format.
    if credentials == CredentialKind::ClaudeSignIn && error.kind == ErrorKind::Provider {
        let http = error
            .message
            .strip_prefix("provider returned HTTP ")
            .and_then(|text| text.split_once(": "))
            .and_then(|(status, message)| {
                status
                    .parse::<u16>()
                    .ok()
                    .filter(|status| (100..=599).contains(status))
                    .map(|status| ProviderError::Api {
                        status,
                        message: message.into(),
                    })
            });
        return match http {
            Some(error) => format!("error: {}", subscription_provider_error(&error)),
            None => format!("error: {}", error.message),
        };
    }
    let message = match error.kind {
        ErrorKind::StepLimit => format!(
            "{}. Send another message to continue, or allow more with --max-steps.",
            error.message
        ),
        // Before the sign-in wording below: the cure is the same for every
        // provider and credential.
        ErrorKind::ContextOverflow => context_overflow(&error.message),
        ErrorKind::Store | ErrorKind::Internal | ErrorKind::Provider => error.message.clone(),
        _ => {
            let provider_error = match error.kind {
                ErrorKind::Auth => ProviderError::Auth(error.message.clone()),
                ErrorKind::RateLimited => ProviderError::RateLimited {
                    retry_after: error.retry_after_ms.map(Duration::from_millis),
                    message: error.message.clone(),
                },
                ErrorKind::Overloaded => ProviderError::Overloaded(error.message.clone()),
                ErrorKind::InvalidRequest => ProviderError::InvalidRequest(error.message.clone()),
                ErrorKind::Network => ProviderError::Network(error.message.clone()),
                _ => ProviderError::Protocol(error.message.clone()),
            };
            match credentials {
                CredentialKind::ApiKey(provider) => {
                    provider_error_message(&provider_error, provider)
                }
                CredentialKind::ChatGptSignIn => sign_in_provider_error(&provider_error),
                CredentialKind::ClaudeSignIn => subscription_provider_error(&provider_error),
            }
        }
    };
    format!("error: {message}")
}

/// A conversation too long for the model's context window, with the two
/// ways out. The line mode has no `/compact`, so it names the interface.
fn context_overflow(message: &str) -> String {
    format!(
        "{message}. Compact the conversation with /compact in the interactive interface \
         (`yular --continue` opens it there), or start a new session with /new."
    )
}

/// The same as [`provider_error_message`], for requests made with a ChatGPT
/// sign-in. The differences: authentication means the sign-in, usage limits
/// point to ChatGPT's usage settings, and there is no base URL to check.
fn sign_in_provider_error(error: &ProviderError) -> String {
    match error {
        // The docs: when ChatGPT plan usage is unavailable for the account,
        // explain it rather than sending the user through the sign-in again.
        ProviderError::Auth(message)
            if message.contains("subscription_sharing_user_not_eligible") =>
        {
            format!(
                "ChatGPT plan usage is not available for this account or workspace ({message}). \
                 Set OPENAI_API_KEY to use the OpenAI API instead."
            )
        }
        ProviderError::Auth(message) => format!(
            "your ChatGPT sign-in was not accepted or can no longer be renewed ({message}). Run \
             `yular login openai` to sign in again."
        ),
        ProviderError::RateLimited { message, .. } if message.contains("usage_limit") => format!(
            "usage limit reached ({message}). The limit may be your ChatGPT plan's or one set \
             for yular. Manage usage: {USAGE_SETTINGS_URL}"
        ),
        ProviderError::Network(message) => {
            format!("could not reach OpenAI: {message}. Check your internet connection.")
        }
        ProviderError::InvalidRequest(message) => format!(
            "the provider rejected the request: {message}. Check the model name given with \
             --model: with a ChatGPT sign-in, only the models of your ChatGPT plan are available."
        ),
        other => provider_error_message(other, ProviderKind::OpenAi),
    }
}

/// Subscription usage errors can be billing-shaped server rejections, not
/// proof that a plan is exhausted (Hermes agent/error_classifier.py:149-152).
fn subscription_provider_error(error: &ProviderError) -> String {
    let message = error.to_string();
    let lower = message.to_lowercase();
    if lower.contains("extra usage")
        || lower.contains("billing")
        || lower.contains("credit")
        || lower.contains("http 402")
    {
        return format!(
            "Claude reported an extra-usage or billing restriction ({message}). This can mean paid extra usage is unavailable, a usage limit, or rejection of this unsanctioned route; it does not prove your plan is exhausted. Check your Claude account's usage and billing. ANTHROPIC_API_KEY is the supported route."
        );
    }
    if lower.contains("subscription_access_denied")
        || lower.contains("permission_error")
        || lower.contains("not eligible")
        || lower.contains("not entitled")
    {
        return "This Claude subscription does not have access to the requested model or this unsanctioned route was blocked. Check your plan and --model, or set ANTHROPIC_API_KEY for the supported route.".into();
    }
    match error {
        ProviderError::Auth(_) => format!("your Claude subscription sign-in was rejected or could not be renewed ({message}). Run `yular login anthropic` again, or set ANTHROPIC_API_KEY."),
        ProviderError::RateLimited { .. } if lower.contains("usage_limit") || lower.contains("usage limit") || lower.contains("quota") => "Claude subscription usage limit reached. Check your Claude account's usage and wait for the limit to reset. Requests on this unsanctioned route may incur paid extra usage.".into(),
        ProviderError::RateLimited { .. } => format!("Claude subscription requests are temporarily rate limited ({message}). Wait before retrying; check your Claude account's usage if this persists."),
        ProviderError::InvalidRequest(_) => format!("Claude rejected this subscription request ({message}). Check --model; Anthropic may also have changed or blocked this unsanctioned route. ANTHROPIC_API_KEY is the supported route."),
        ProviderError::Network(_) => format!("could not reach Anthropic for the Claude subscription request ({message}). Check your connection."),
        _ => format!("Claude subscription request failed ({message}). This route is unsanctioned; ANTHROPIC_API_KEY is the supported route."),
    }
}

fn provider_error_message(error: &ProviderError, provider: ProviderKind) -> String {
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
        ProviderError::ContextOverflow(message) => context_overflow(message),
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

/// Help for continuing the newest session in this directory.
pub const HELP_CONTINUE: &str = "Resume the most recently used session in this directory";
/// Help for selecting a saved session.
pub const HELP_RESUME: &str = "Resume a session by a unique id prefix or suffix";
/// Help for memory-only sessions.
pub const HELP_EPHEMERAL: &str = "Keep this session in memory only";
/// Help for listing sessions.
pub const HELP_SESSIONS: &str = "List saved sessions for the current directory";
/// Help for listing across directories.
pub const HELP_SESSIONS_ALL: &str = "List sessions from every directory";
/// Printed after cooperative interruption.
pub const INTERRUPTED: &str = "interrupted";
/// No saved session is available to continue.
pub const NO_SESSION: &str = "error: no saved session exists for this directory.";
/// Empty session list.
pub const NO_SESSIONS: &str = "No saved sessions.";
/// An event stream closed before its terminal event.
pub const SESSION_CLOSED: &str = "error: the session closed before the turn ended.";
/// Unsupported provider stored by another build.
pub const UNKNOWN_PROVIDER: &str = "error: the saved provider is not supported by this build.";

/// A generic opening or store failure.
pub fn start_error(error: impl std::fmt::Display) -> String {
    format!("error: {error}")
}
/// A setup or runtime warning.
pub fn warning(message: &str) -> String {
    format!("warning: {message}")
}
/// A rejected session command.
pub fn rejected(reason: &str) -> String {
    format!("command rejected: {reason}")
}
/// Confirmation that an existing history was opened.
pub fn resumed(info: &yular_core::SessionInfo) -> String {
    format!(
        "Resumed session {} ({} messages).",
        short_id(&info.id),
        info.message_count
    )
}
/// The instruction files used to build a new prompt.
pub fn instructions(files: &[std::path::PathBuf]) -> String {
    format!(
        "Instructions: {}",
        files
            .iter()
            .map(|path| display_path(path))
            .collect::<Vec<_>>()
            .join(", ")
    )
}
/// A human-sized id suitable for suffix resolution.
pub fn short_id(id: &yular_protocol::SessionId) -> &str {
    &id.as_str()[id.as_str().len().saturating_sub(8)..]
}
/// One session list row. Titles are flattened so a prompt cannot inject rows.
pub fn session_row(record: &yular_store::SessionRecord, now_ms: i64, all: bool) -> String {
    let age = Duration::from_millis(now_ms.saturating_sub(record.updated_at_ms).max(0) as u64);
    let title = record
        .title
        .as_deref()
        .unwrap_or("(untitled)")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let directory = if all {
        format!("  {}", display_path(&record.cwd))
    } else {
        String::new()
    };
    format!(
        "{}  {} ago  {} messages  {}{}",
        short_id(&record.id),
        duration(age),
        record.message_count,
        title,
        directory
    )
}

// --- MCP servers -----------------------------------------------------------------

/// Help for `yular mcp`.
pub const HELP_MCP: &str = "Start the MCP servers configured in mcp.toml, list each with its \
tools or why it did not start, and stop them again";

/// Said before waiting for the MCP servers, which can take a while (a
/// server run through `npx` may first be downloaded).
pub fn mcp_starting(names: &[&str]) -> String {
    let noun = if names.len() == 1 {
        "server"
    } else {
        "servers"
    };
    format!("Starting MCP {noun}: {}", names.join(", "))
}

/// The MCP configuration exists but cannot be used at all.
pub fn mcp_config_unusable(path: &Path, reason: &str) -> String {
    format!(
        "{} could not be used, so no MCP server was started: {}",
        display_path(path),
        reason.trim()
    )
}

/// `yular mcp` without a configuration file.
pub fn mcp_not_configured(path: &Path) -> String {
    format!(
        "No MCP servers are configured: {} does not exist.",
        display_path(path)
    )
}

/// `yular mcp` with a configuration file that names no server.
pub fn mcp_no_servers(path: &Path) -> String {
    format!("{} configures no MCP servers.", display_path(path))
}

/// How to add a server, after [`mcp_not_configured`] or [`mcp_no_servers`].
pub const MCP_ADD_HINT: &str = "To add one, write a [servers.<name>] table with command = \"...\" \
(and args = [...]) to that file; see \"MCP servers\" in the README.";

/// The first line of `yular mcp`'s list.
pub fn mcp_heading(path: &Path) -> String {
    format!("MCP servers in {}:", display_path(path))
}

/// A server that started, with what it says it is. Its tools follow, one
/// per line.
pub fn mcp_connected(name: &str, info: Option<&yular_mcp::ServerInfo>, tools: usize) -> String {
    let noun = if tools == 1 { "tool" } else { "tools" };
    match info {
        Some(info) => format!(
            "{name}: connected to {} {} (MCP {}), {tools} {noun}",
            info.name, info.version, info.protocol_version
        ),
        None => format!("{name}: connected, {tools} {noun}"),
    }
}

/// A server that did not start. The reason may run over several lines.
pub fn mcp_failed(name: &str, reason: &str) -> String {
    format!("{name}: failed to start: {reason}")
}

/// A server the configuration turns off.
pub fn mcp_disabled(name: &str) -> String {
    format!("{name}: disabled (enabled = false)")
}

// --- Settings ------------------------------------------------------------------

/// The settings file exists but could not be read or parsed.
pub fn settings_unreadable(path: &Path, reason: &str) -> String {
    format!(
        "warning: {} could not be read, so the default settings are used: {}",
        display_path(path),
        reason.trim()
    )
}

/// The settings file names a language this build cannot show.
pub fn settings_unknown_language(path: &Path, language: &str) -> String {
    format!(
        "warning: {} sets the language to {language:?}, which this build does not know, so \
         the default language is used.",
        display_path(path)
    )
}

/// Saving a setting failed.
pub fn settings_save_error(path: &Path, reason: &str) -> String {
    format!(
        "error: could not save the settings to {}: {}",
        display_path(path),
        reason.trim()
    )
}

/// A language code that is not one of the supported ones.
pub fn unknown_language(code: &str, known: &[&str]) -> String {
    format!(
        "error: unknown language {code:?}; choose one of {}.",
        known.join(", ")
    )
}

#[cfg(test)]
mod tests {
    fn failure(error: ProviderError) -> ErrorInfo {
        let kind = match error {
            ProviderError::Auth(_) => ErrorKind::Auth,
            ProviderError::Network(_) => ErrorKind::Network,
            ProviderError::RateLimited { .. } => ErrorKind::RateLimited,
            _ => ErrorKind::Provider,
        };
        let retry_after_ms = if let ProviderError::RateLimited {
            retry_after: Some(delay),
            ..
        } = &error
        {
            Some(delay.as_millis() as u64)
        } else {
            None
        };
        ErrorInfo {
            kind,
            message: error.to_string(),
            retry_after_ms,
        }
    }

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
    fn the_retry_line_names_the_wait_the_next_attempt_and_the_error() {
        assert_eq!(
            retrying(1, 5, 2000, "provider overloaded: Overloaded"),
            "retrying in 2s (attempt 2 of 5): provider overloaded: Overloaded"
        );
        assert_eq!(
            retrying(3, 5, 4400, "x"),
            "retrying in 4.4s (attempt 4 of 5): x"
        );
        assert_eq!(
            retrying(4, 5, 17_600, "x"),
            "retrying in 18s (attempt 5 of 5): x"
        );
        assert_eq!(retrying(1, 5, 0, "x"), "retrying in 0s (attempt 2 of 5): x");
        let long = format!("{}\nsecond line", "e".repeat(300));
        let line = retrying(1, 5, 1000, &long);
        assert!(line.ends_with(&format!("{}…", "e".repeat(160))), "{line}");
        assert!(!line.contains("second line"));
    }

    #[test]
    fn the_approval_prompt_shows_the_summary_and_the_choices() {
        assert_eq!(
            approval_prompt("edit src/main.rs", &[]),
            "Allow edit src/main.rs? [y]es / [n]o: "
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
        let error = failure(ProviderError::Auth("invalid x-api-key".into()));
        let text = agent_error(&error, ProviderKind::Anthropic);
        assert!(text.starts_with("error: "));
        assert!(text.contains("ANTHROPIC_API_KEY"));
        assert!(text.contains("invalid x-api-key"));
    }

    #[test]
    fn a_network_error_mentions_the_base_url_variable() {
        let error = failure(ProviderError::Network("timed out".into()));
        assert!(agent_error(&error, ProviderKind::OpenAi).contains("OPENAI_BASE_URL"));
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        let error = failure(ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
            message: "slow down".into(),
        });
        assert!(agent_error(&error, ProviderKind::Anthropic).contains("30 seconds"));
    }

    #[test]
    fn a_conversation_too_long_for_the_model_points_to_compact_and_new_for_every_credential() {
        let error = ErrorInfo {
            kind: ErrorKind::ContextOverflow,
            message: "the conversation does not fit in the model's context window: prompt is \
                      too long"
                .into(),
            retry_after_ms: None,
        };
        for credentials in [
            CredentialKind::ApiKey(ProviderKind::Anthropic),
            CredentialKind::ChatGptSignIn,
            CredentialKind::ClaudeSignIn,
        ] {
            let text = agent_error(&error, credentials);
            assert!(
                text.starts_with("error: the conversation does not fit"),
                "{text}"
            );
            assert!(text.contains("/compact"), "{text}");
            assert!(text.contains("/new"), "{text}");
            assert!(!text.contains("--model"), "{text}");
        }
    }

    #[test]
    fn a_missing_openai_key_mentions_signing_in() {
        let text = setup_error(&SetupError::MissingApiKey(ProviderKind::OpenAi));
        assert!(text.contains("yular login openai"), "{text}");
        assert!(setup_error(&SetupError::NoApiKey).contains("yular login openai"));
    }

    #[test]
    fn sign_in_errors_say_what_to_do() {
        let expired = failure(ProviderError::Auth(
            "the ChatGPT sign-in can no longer be renewed (invalid_grant)".into(),
        ));
        let text = agent_error(&expired, CredentialKind::ChatGptSignIn);
        assert!(text.contains("yular login openai"), "{text}");
        assert!(!text.contains("OPENAI_API_KEY"), "{text}");

        let limit = failure(ProviderError::RateLimited {
            retry_after: None,
            message: "subscription_sharing_usage_limit_exceeded: Usage limit reached.".into(),
        });
        let text = agent_error(&limit, CredentialKind::ChatGptSignIn);
        assert!(text.contains(USAGE_SETTINGS_URL), "{text}");

        let not_eligible = failure(ProviderError::Auth(
            "subscription_sharing_user_not_eligible: no".into(),
        ));
        let text = agent_error(&not_eligible, CredentialKind::ChatGptSignIn);
        assert!(!text.contains("yular login"), "{text}");

        let network = failure(ProviderError::Network("timed out".into()));
        let text = agent_error(&network, CredentialKind::ChatGptSignIn);
        assert!(!text.contains("OPENAI_BASE_URL"), "{text}");
    }

    #[test]
    fn the_sign_in_line_names_the_plan_and_the_usage_page() {
        let line = using_chatgpt_plan(Some("user@example.com"));
        assert!(line.starts_with("Using ChatGPT plan (u…@example.com)"));
        assert!(!line.contains("user@"));
        assert!(line.contains("Manage usage: https://chatgpt.com/settings/usage"));
        assert!(!line.contains('\n'));
    }

    #[test]
    fn the_status_describes_each_sign_in_state() {
        let path = Path::new("creds.json");
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(status_sign_in(None, path, now).contains("none"));
        let summary = |state| SignInSummary {
            email: Some("user@example.com".into()),
            state,
        };
        let text = status_sign_in(
            Some(&summary(SignInState::SignedIn {
                access_token_expires_at: now + Duration::from_secs(42 * 60 + 5),
                renewable_until: Some(now + Duration::from_secs(29 * 24 * 3600 + 10)),
            })),
            path,
            now,
        );
        assert!(text.contains("signed in as u…@example.com"), "{text}");
        assert!(text.contains("valid for 42 minutes"), "{text}");
        assert!(text.contains("about 29 days"), "{text}");
        assert!(text.contains("creds.json"), "{text}");
        let text = status_sign_in(
            Some(&summary(SignInState::SignedIn {
                access_token_expires_at: now - Duration::from_secs(1),
                renewable_until: Some(now + Duration::from_secs(3600)),
            })),
            path,
            now,
        );
        assert!(text.contains("expired; it is renewed"), "{text}");
        let text = status_sign_in(Some(&summary(SignInState::PlanUsageNotGranted)), path, now);
        assert!(text.contains("may not use your ChatGPT plan"), "{text}");
        let text = status_sign_in(Some(&summary(SignInState::SignedOut)), path, now);
        assert!(text.contains("signed out"), "{text}");
    }

    #[test]
    fn emails_keep_only_the_first_character_and_the_domain() {
        assert_eq!(masked_email("mary.smith@example.com"), "m…@example.com");
        assert_eq!(masked_email("a@b.example"), "a…@b.example");
        // Multi-byte first characters are kept whole.
        assert_eq!(masked_email("ömer@example.com"), "ö…@example.com");
        assert_eq!(masked_email("@example.com"), "…@example.com");
        assert_eq!(masked_email("not-an-email"), "…");
        let line = signed_in(Some("mary.smith@example.com"), Path::new("c.json"));
        assert!(line.contains("as m…@example.com"), "{line}");
        assert!(!line.contains("mary"), "{line}");
        assert!(!plan_usage_not_granted(Some("mary@example.com")).contains("mary"));
    }

    #[test]
    fn paths_in_the_home_directory_start_with_a_tilde() {
        let home = std::env::temp_dir().join("home-of-someone");
        let file = home.join("config").join("credentials.json");
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            home_relative(&file, Some(&home)),
            format!("~{sep}config{sep}credentials.json")
        );
        assert_eq!(home_relative(&home, Some(&home)), "~");
        // Only whole path components count: a sibling is not inside.
        let sibling = std::env::temp_dir().join("home-of-someone-else").join("x");
        assert_eq!(
            home_relative(&sibling, Some(&home)),
            sibling.display().to_string()
        );
        assert_eq!(home_relative(&file, None), file.display().to_string());
        // The real home directory, as yular uses it.
        if let Some(real_home) = dirs::home_dir() {
            let inside = real_home.join("project");
            assert_eq!(display_path(&inside), format!("~{sep}project"));
            let text = setup_error(&SetupError::NotADirectory(inside));
            assert!(text.contains(&format!("~{sep}project")), "{text}");
            assert!(!text.contains(&real_home.display().to_string()), "{text}");
        }
    }

    #[test]
    fn the_step_limit_explains_how_to_continue() {
        let text = agent_error(
            &ErrorInfo {
                kind: ErrorKind::StepLimit,
                message: "stopped after 50 calls".into(),
                retry_after_ms: None,
            },
            ProviderKind::Anthropic,
        );
        assert!(text.contains("50"));
        assert!(text.contains("--max-steps"));
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use yular_store::{MemoryStore, NewSession, SessionStore};
    #[test]
    fn list_rows_use_suffix_age_count_title_and_optional_directory() {
        let store = MemoryStore::new();
        let record = store
            .create_session(NewSession {
                cwd: std::env::temp_dir().join("project"),
                provider: "fake".into(),
                model: "model".into(),
                system_prompt: String::new(),
                title: Some("fix\n the   tests".into()),
                parent: None,
            })
            .unwrap();
        let row = session_row(&record, record.updated_at_ms + 120_000, false);
        assert_eq!(
            row,
            format!(
                "{}  2 minutes ago  0 messages  fix the tests",
                short_id(&record.id)
            )
        );
        assert!(
            session_row(&record, record.updated_at_ms, true).contains(&display_path(&record.cwd))
        );
        assert!(session_row(&record, 0, false).contains("less than a minute"));
    }
}

#[cfg(test)]
mod subscription_error_tests {
    use super::*;

    #[test]
    fn provider_http_errors_preserve_the_real_status_exactly_once() {
        for status in [402, 418, 500] {
            let error = ErrorInfo {
                kind: ErrorKind::Provider,
                message: format!("provider returned HTTP {status}: service refused the request"),
                retry_after_ms: None,
            };
            let text = agent_error(&error, CredentialKind::ClaudeSignIn);
            assert_eq!(text.matches(&format!("HTTP {status}")).count(), 1, "{text}");
            assert!(!text.contains("HTTP 0"), "{text}");
        }
    }

    #[test]
    fn local_history_errors_are_not_labelled_as_claude_failures() {
        let local = yular_protocol::validate_history(&[])
            .unwrap_err()
            .to_string();
        for message in [
            local,
            "local history contains an invalid credit tool result".into(),
        ] {
            let error = ErrorInfo {
                kind: ErrorKind::Provider,
                message: message.clone(),
                retry_after_ms: None,
            };
            assert_eq!(
                agent_error(&error, CredentialKind::ClaudeSignIn),
                format!("error: {message}")
            );
        }
    }
}

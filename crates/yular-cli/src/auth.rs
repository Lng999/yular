//! The `login`, `logout` and `auth` commands.
//!
//! The sign-in itself (OAuth, token storage, validation) lives in
//! `yular-providers`; this module connects it to the terminal and the
//! browser.

use std::io::{BufRead, IsTerminal};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use yular_providers::openai::chatgpt::{
    BrowserPages, CredentialStore, SignInAttempt, SignInOutcome, sign_out,
};

use crate::output::Printer;
use crate::setup::{
    Environment, ProviderKind, SetupError, StoredSignIn, choose_provider, credential_store,
    opens_browser, sign_in_endpoints,
};
use crate::text;
use yular_providers::anthropic::subscription;

/// How long `yular login` waits for the user to finish in the browser.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The store, or the error that there is none.
fn store_or_fail(env: &Environment, printer: &Printer) -> Result<CredentialStore, ExitCode> {
    credential_store(env).ok_or_else(|| {
        printer.line(&text::setup_error(&SetupError::NoConfigDirectory));
        ExitCode::FAILURE
    })
}

/// `yular login openai`: signs in with ChatGPT.
pub async fn login(env: &Environment, printer: &Printer) -> ExitCode {
    let store = match store_or_fail(env, printer) {
        Ok(store) => store,
        Err(code) => return code,
    };
    let attempt = match SignInAttempt::start(store.clone(), sign_in_endpoints(env)).await {
        Ok(attempt) => attempt,
        Err(error) => return fail(printer, &text::sign_in_error(&error)),
    };

    let url = attempt.authorization_url().to_owned();
    printer.line(&text::sign_in_url(&url));
    if opens_browser(env) && webbrowser::open(&url).is_err() {
        printer.line(text::BROWSER_NOT_OPENED);
    }
    printer.line(text::WAITING_FOR_BROWSER);

    let pages = BrowserPages {
        success: text::BROWSER_PAGE_SUCCESS.to_owned(),
        failure: text::BROWSER_PAGE_FAILURE.to_owned(),
        wrong_attempt: text::BROWSER_PAGE_WRONG_ATTEMPT.to_owned(),
    };
    match attempt.finish(SIGN_IN_TIMEOUT, &pages).await {
        Ok(SignInOutcome::SignedIn { email, first_time }) => {
            printer.line(&text::signed_in(
                email.as_deref(),
                &store.credentials_path(),
            ));
            if first_time {
                printer.line(&text::first_sign_in_notice());
            }
            if env.get(ProviderKind::OpenAi.api_key_var()).is_some() {
                printer.line(text::API_KEY_TAKES_PRECEDENCE);
            }
            ExitCode::SUCCESS
        }
        Ok(SignInOutcome::PlanUsageNotGranted { email }) => {
            fail(printer, &text::plan_usage_not_granted(email.as_deref()))
        }
        Err(error) => fail(printer, &text::sign_in_error(&error)),
    }
}

/// `yular logout openai [--forget]`: revokes and removes the tokens.
pub async fn logout(env: &Environment, forget: bool, printer: &Printer) -> ExitCode {
    let store = match store_or_fail(env, printer) {
        Ok(store) => store,
        Err(code) => return code,
    };
    match sign_out(&store, &sign_in_endpoints(env), forget).await {
        Ok(outcome) => {
            printer.line(&text::signed_out(&outcome, forget));
            ExitCode::SUCCESS
        }
        Err(error) => fail(printer, &format!("error: {}", text::store_error(&error))),
    }
}

/// `yular auth`: shows which credentials are set up. Prints no secret: it
/// only says whether a key is set, and reads the sign-in's summary.
pub fn status(env: &Environment, printer: &Printer) -> ExitCode {
    let store = credential_store(env);
    let mut lines = Vec::new();
    let mut failed = false;

    lines.push(text::status_provider(ProviderKind::Anthropic));
    let anthropic_key = env.get(ProviderKind::Anthropic.api_key_var()).is_some();
    lines.push(text::status_api_key(ProviderKind::Anthropic, anthropic_key));
    match crate::setup::subscription_store(env) {
        None => {
            lines.push(text::setup_error(&SetupError::NoConfigDirectory));
            failed = true;
        }
        Some(store) => match store.summary() {
            Ok(summary) => lines.push(text::status_subscription(
                summary.as_ref(),
                &store.credentials_path(),
                SystemTime::now(),
            )),
            Err(error) => {
                lines.push(format!(
                    "  error: {}",
                    text::subscription_store_error(&error)
                ));
                failed = true;
            }
        },
    }

    lines.push(text::status_provider(ProviderKind::OpenAi));
    let openai_key = env.get(ProviderKind::OpenAi.api_key_var()).is_some();
    lines.push(text::status_api_key(ProviderKind::OpenAi, openai_key));
    match &store {
        None => {
            lines.push(text::setup_error(&SetupError::NoConfigDirectory));
            failed = true;
        }
        Some(store) => match store.summary() {
            Ok(summary) => lines.push(text::status_sign_in(
                summary.as_ref(),
                &store.credentials_path(),
                SystemTime::now(),
            )),
            Err(error) => {
                lines.push(format!("  error: {}", text::store_error(&error)));
                failed = true;
            }
        },
    }

    let sign_in = StoredSignIn::load(store.as_ref(), sign_in_endpoints(env));
    let subscription = crate::setup::StoredSubscription::load(env);
    let default = choose_provider(None, env, &sign_in, &subscription)
        .ok()
        .map(|choice| choice.credential_kind());
    lines.push(String::new());
    lines.push(text::status_default(default));

    printer.text(&format!("{}\n", lines.join("\n")));
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `yular login anthropic`: its own browser round trip, never adopted tokens.
pub async fn login_anthropic(env: &Environment, printer: &Printer, paste_code: bool) -> ExitCode {
    let Some(store) = crate::setup::subscription_store(env) else {
        return fail(printer, &text::setup_error(&SetupError::NoConfigDirectory));
    };
    let endpoints = crate::setup::subscription_endpoints(env);
    let prepared = if paste_code {
        subscription::SignInAttempt::start_paste(store.clone(), endpoints)
    } else {
        subscription::SignInAttempt::start(store.clone(), endpoints).await
    };
    let attempt = match prepared {
        Ok(attempt) => attempt,
        Err(error) => {
            return fail(
                printer,
                &text::subscription_sign_in_error(&error, paste_code),
            );
        }
    };
    let url = attempt.authorization_url().to_owned();
    printer.line(&text::subscription_sign_in_url(&url));
    let result = if paste_code {
        printer.line(text::CLAUDE_PASTE_PROMPT);
        let Some(pasted) = read_authorization_code().await else {
            return fail(printer, text::CLAUDE_PASTE_READ_FAILED);
        };
        attempt.finish_paste(&pasted).await
    } else {
        if opens_browser(env) && webbrowser::open(&url).is_err() {
            printer.line(text::BROWSER_NOT_OPENED);
        }
        printer.line(text::WAITING_FOR_BROWSER);
        let pages = subscription::BrowserPages {
            success: text::BROWSER_PAGE_CLAUDE_SUCCESS.to_owned(),
            failure: text::BROWSER_PAGE_FAILURE.to_owned(),
            wrong_attempt: text::BROWSER_PAGE_WRONG_ATTEMPT.to_owned(),
        };
        attempt.finish(SIGN_IN_TIMEOUT, &pages).await
    };
    match result {
        Ok(outcome) => {
            printer.line(&text::subscription_signed_in(&store.credentials_path()));
            if outcome.first_time {
                printer.line(text::CLAUDE_FIRST_SIGN_IN_NOTICE);
            }
            if env.get(ProviderKind::Anthropic.api_key_var()).is_some() {
                printer.line(text::ANTHROPIC_API_KEY_TAKES_PRECEDENCE);
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(
            printer,
            &text::subscription_sign_in_error(&error, paste_code),
        ),
    }
}

/// The terminal path disables echo through the platform console API. Pipes
/// have no terminal echo; read one line without ever printing the pasted value.
async fn read_authorization_code() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        if std::io::stdin().is_terminal() {
            rpassword::read_password()
        } else {
            let mut code = String::new();
            std::io::stdin().lock().read_line(&mut code)?;
            Ok(code)
        }
    })
    .await
    .ok()?
    .ok()
}

/// Both logout spellings remove the subscription's entire credentials file.
pub async fn logout_anthropic(env: &Environment, printer: &Printer) -> ExitCode {
    let Some(store) = crate::setup::subscription_store(env) else {
        return fail(printer, &text::setup_error(&SetupError::NoConfigDirectory));
    };
    match subscription::sign_out(&store).await {
        Ok(removed) => {
            printer.line(text::subscription_signed_out(removed));
            ExitCode::SUCCESS
        }
        Err(error) => fail(
            printer,
            &format!("error: {}", text::subscription_store_error(&error)),
        ),
    }
}

fn fail(printer: &Printer, message: &str) -> ExitCode {
    printer.line(message);
    ExitCode::FAILURE
}

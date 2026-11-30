//! The `login`, `logout` and `auth` commands.
//!
//! The sign-in itself (OAuth, token storage, validation) lives in
//! `yular-providers`; this module connects it to the terminal and the
//! browser.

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

    lines.push(text::status_provider(ProviderKind::Anthropic));
    let anthropic_key = env.get(ProviderKind::Anthropic.api_key_var()).is_some();
    lines.push(text::status_api_key(ProviderKind::Anthropic, anthropic_key));
    lines.push(text::STATUS_ANTHROPIC_SIGN_IN.to_owned());

    lines.push(text::status_provider(ProviderKind::OpenAi));
    let openai_key = env.get(ProviderKind::OpenAi.api_key_var()).is_some();
    lines.push(text::status_api_key(ProviderKind::OpenAi, openai_key));
    let mut failed = false;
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
    let default = choose_provider(None, env, &sign_in)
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

fn fail(printer: &Printer, message: &str) -> ExitCode {
    printer.line(message);
    ExitCode::FAILURE
}

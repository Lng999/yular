//! Native OAuth and persistence exercised only against loopback mock servers.

#[path = "support/claude_sign_in.rs"]
mod support;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use support::*;
use wiremock::{MockServer, ResponseTemplate};
use yular_providers::anthropic::subscription::{
    CredentialStore, SignInAttempt, SignInError, sign_out,
};

#[tokio::test]
async fn sign_in_uses_pkce_and_stores_only_its_own_tokens() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path().join("nested").join("yular"));
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(ACCESS, REFRESH, 3600)),
    )
    .await;
    let (result, params, page) = login(&server, &store).await;
    assert!(result.unwrap().first_time);
    assert_eq!(page, (200, "success".into()));
    assert_eq!(params["client_id"], "9d1c250a-e61b-44d9-88ed-5944d1962f5e");
    assert_eq!(params["code"], "true");
    assert_eq!(params["response_type"], "code");
    assert_eq!(
        params["scope"],
        "org:create_api_key user:profile user:inference"
    );
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["state"].len(), 43);
    assert_ne!(params["state"], params["code_challenge"]);
    assert!(!params.contains_key("code_verifier"));
    let redirect = reqwest::Url::parse(&params["redirect_uri"]).unwrap();
    assert_eq!(redirect.host_str(), Some("localhost"));
    assert_eq!(redirect.path(), "/callback");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["content-type"], "application/json");
    assert_eq!(requests[0].headers["user-agent"], "axios/1.15.2");
    assert_eq!(
        requests[0].headers["accept"],
        "application/json, text/plain, */*"
    );
    let exchange: Value = requests[0].body_json().unwrap();
    let verifier = exchange["code_verifier"].as_str().unwrap();
    assert_eq!(
        params["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    );
    assert_eq!(
        exchange,
        json!({"grant_type":"authorization_code", "client_id":params["client_id"],
        "code":"authorization-code", "state":params["state"], "redirect_uri":params["redirect_uri"], "code_verifier":verifier})
    );
    let saved = read_credentials(&store);
    assert_eq!(saved["tokens"]["access_token"], ACCESS);
    assert_eq!(saved["tokens"]["refresh_token"], REFRESH);
    assert_eq!(saved["tokens"]["expires_in"], 3600);
    assert!(saved.get("code_verifier").is_none());
    assert!(store.summary().unwrap().unwrap().renewable);
    assert!(!login(&server, &store).await.0.unwrap().first_time);
    let names: Vec<_> = std::fs::read_dir(store.credentials_path().parent().unwrap())
        .unwrap()
        .map(|p| p.unwrap().file_name())
        .collect();
    assert_eq!(names, [FILE]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(store.credentials_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(store.credentials_path().parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}

#[tokio::test]
async fn wrong_state_and_another_attempt_do_not_consume_the_login() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(ACCESS, REFRESH, 3600)),
    )
    .await;
    let attempt = SignInAttempt::start(store.clone(), endpoints(&server))
        .await
        .unwrap();
    let other = SignInAttempt::start(store.clone(), endpoints(&server))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    let other_params = query(other.authorization_url());
    assert_ne!(params["state"], other_params["state"]);
    assert_ne!(params["code_challenge"], other_params["code_challenge"]);
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(5), &pages()).await });
    for state in ["wrong", other_params["state"].as_str()] {
        assert_eq!(
            browser_return(&params, "bad-code", state).await,
            (400, "wrong attempt".into())
        );
        assert!(!waiting.is_finished());
        assert!(server.received_requests().await.unwrap().is_empty());
    }
    assert_eq!(
        browser_return(&params, "valid-code", &params["state"])
            .await
            .1,
        "success"
    );
    waiting.await.unwrap().unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn embedded_wrong_state_is_rejected_before_exchange() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    let attempt = SignInAttempt::start(store.clone(), endpoints(&server))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(5), &pages()).await });
    assert_eq!(
        browser_return(&params, "code#other-attempt", &params["state"])
            .await
            .1,
        "failure"
    );
    assert!(matches!(
        waiting.await.unwrap(),
        Err(SignInError::WrongAttempt)
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!store.credentials_path().exists());
}

#[tokio::test]
async fn refused_codes_and_hostile_token_responses_preserve_the_previous_login() {
    for response in [
        ResponseTemplate::new(400)
            .set_body_json(json!({"error":"invalid_grant", "error_description":ACCESS})),
        ResponseTemplate::new(200).set_body_json(json!({"access_token":123, "expires_in":REFRESH})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"access_token":{"secret":ACCESS}, "expires_in":u64::MAX})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"access_token":ACCESS, "scope":"user:profile"})),
        ResponseTemplate::new(200).set_body_json(json!({"access_token":""})),
        ResponseTemplate::new(200).set_body_string(format!("{{{ACCESS}")),
    ] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = write_credentials(dir.path(), now());
        let before = std::fs::read(store.credentials_path()).unwrap();
        answer_token(&server, "authorization_code", response).await;
        let (result, _, page) = login(&server, &store).await;
        let error = result.unwrap_err().to_string();
        assert!(!error.contains(ACCESS), "{error}");
        assert!(!error.contains(REFRESH), "{error}");
        assert_eq!(page.1, "failure");
        assert_eq!(std::fs::read(store.credentials_path()).unwrap(), before);
    }
}

#[tokio::test]
async fn denial_and_timeout_save_nothing() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    let attempt = SignInAttempt::start(store.clone(), endpoints(&server))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(5), &pages()).await });
    let url = reqwest::Url::parse_with_params(
        &params["redirect_uri"],
        &[("error", "access_denied"), ("state", &params["state"])],
    )
    .unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "failure");
    assert!(matches!(waiting.await.unwrap(), Err(SignInError::Denied)));
    let attempt = SignInAttempt::start(store.clone(), endpoints(&server))
        .await
        .unwrap();
    assert!(matches!(
        attempt.finish(Duration::from_millis(10), &pages()).await,
        Err(SignInError::TimedOut)
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!store.credentials_path().exists());
}

#[tokio::test]
async fn logout_removes_only_yulars_subscription_file_even_if_it_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    std::fs::write(dir.path().join("credentials.json"), "other-provider").unwrap();
    assert!(sign_out(&store).await.unwrap());
    assert!(!sign_out(&store).await.unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("credentials.json")).unwrap(),
        "other-provider"
    );
    std::fs::write(store.credentials_path(), format!("{{{ACCESS}")).unwrap();
    assert!(!store.summary().unwrap_err().to_string().contains(ACCESS));
    assert!(sign_out(&store).await.unwrap());
    assert_eq!(store.summary().unwrap(), None);
}

#[test]
fn corrupt_stores_are_safe_to_inspect_on_every_platform() {
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    for (field, value) in [
        ("expires_in", json!(REFRESH)),
        ("saved_at", json!(u64::MAX)),
        ("expires_in", json!(u64::MAX)),
    ] {
        let mut file = credentials(now());
        file["tokens"][field] = value;
        std::fs::write(store.credentials_path(), file.to_string()).unwrap();
        let error = store.summary().unwrap_err().to_string();
        assert!(!error.contains(ACCESS));
        assert!(!error.contains(REFRESH));
    }
}

#[tokio::test]
async fn a_fresh_sign_in_replaces_an_unreadable_credentials_file() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    std::fs::write(store.credentials_path(), format!("{{{ACCESS}")).unwrap();
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(NEW_ACCESS, NEW_REFRESH, 3600)),
    )
    .await;
    let result = login(&server, &store).await.0.unwrap();
    assert!(result.first_time);
    assert_eq!(
        read_credentials(&store)["tokens"]["access_token"],
        NEW_ACCESS
    );
    assert!(store.summary().unwrap().is_some());
}

#[tokio::test]
async fn pasted_code_uses_the_console_redirect_and_the_same_pkce_exchange() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(200).set_body_json(tokens(ACCESS, REFRESH, 3600)),
    )
    .await;
    let attempt = SignInAttempt::start_paste(store.clone(), endpoints(&server)).unwrap();
    let params = query(attempt.authorization_url());
    assert_eq!(
        params["redirect_uri"],
        "https://console.anthropic.com/oauth/code/callback"
    );
    let pasted = format!("pasted-code-secret#{}", params["state"]);
    assert!(attempt.finish_paste(&pasted).await.unwrap().first_time);
    let requests = server.received_requests().await.unwrap();
    let exchange: Value = requests[0].body_json().unwrap();
    assert_eq!(exchange["code"], "pasted-code-secret");
    assert_eq!(exchange["state"], params["state"]);
    assert_eq!(exchange["redirect_uri"], params["redirect_uri"]);
    assert_eq!(
        params["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(
            exchange["code_verifier"].as_str().unwrap().as_bytes()
        ))
    );
    assert_eq!(read_credentials(&store)["tokens"]["access_token"], ACCESS);
}

#[tokio::test]
async fn pasted_codes_with_the_wrong_state_never_reach_the_exchange() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    let attempt = SignInAttempt::start_paste(store.clone(), endpoints(&server)).unwrap();
    let error = attempt
        .finish_paste("pasted-code-secret#other-attempt")
        .await
        .unwrap_err();
    assert!(matches!(error, SignInError::InvalidPaste));
    assert!(!error.to_string().contains("pasted-code-secret"));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!store.credentials_path().exists());
}

#[tokio::test]
async fn malformed_pastes_are_rejected_without_echoing_them() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path());
    for text in [
        "",
        "missing-separator-secret",
        "#",
        "secret#state#extra",
        "secret with spaces#state",
    ] {
        let attempt = SignInAttempt::start_paste(store.clone(), endpoints(&server)).unwrap();
        let error = attempt.finish_paste(text).await.unwrap_err();
        assert!(matches!(error, SignInError::InvalidPaste));
        assert!(!error.to_string().contains("secret"));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!store.credentials_path().exists());
}

#[tokio::test]
async fn pasted_code_exchange_failures_preserve_credentials_and_do_not_echo_the_input() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = write_credentials(dir.path(), now());
    let before = std::fs::read(store.credentials_path()).unwrap();
    answer_token(
        &server,
        "authorization_code",
        ResponseTemplate::new(400)
            .set_body_json(json!({"error":"invalid_grant","description":"pasted-code-secret"})),
    )
    .await;
    let attempt = SignInAttempt::start_paste(store.clone(), endpoints(&server)).unwrap();
    let params = query(attempt.authorization_url());
    let error = attempt
        .finish_paste(&format!("pasted-code-secret#{}", params["state"]))
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains("pasted-code-secret"));
    assert!(matches!(error, SignInError::TokenRequest(_)));
    assert_eq!(std::fs::read(store.credentials_path()).unwrap(), before);
}

//! Loopback-only fixtures for subscription provider and CLI tests.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Url;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use yular_providers::anthropic::subscription::{
    BrowserPages, CredentialStore, Endpoints, SignInAttempt, SignInError, SignInOutcome,
};

pub const ACCESS: &str = "subscription-access-secret";
pub const REFRESH: &str = "subscription-refresh-secret";
pub const NEW_ACCESS: &str = "subscription-access-rotated";
pub const NEW_REFRESH: &str = "subscription-refresh-rotated";
pub const FILE: &str = "anthropic-subscription.json";
pub const PREFIX: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

pub fn endpoints(server: &MockServer) -> Endpoints {
    Endpoints::custom(
        format!("{}/authorize", server.uri()),
        format!("{}/token", server.uri()),
        server.uri(),
    )
}
pub fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}
pub fn pages() -> BrowserPages {
    BrowserPages {
        success: "success".into(),
        failure: "failure".into(),
        wrong_attempt: "wrong attempt".into(),
    }
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
pub fn credentials(saved_at: u64) -> Value {
    json!({"version":1, "login_id":"test-login", "tokens":{
        "access_token":ACCESS, "refresh_token":REFRESH,
        "saved_at":saved_at, "expires_in":3600,
        "scopes":["org:create_api_key", "user:profile", "user:inference"]}})
}
pub fn write_credentials(dir: &Path, saved_at: u64) -> CredentialStore {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(FILE), credentials(saved_at).to_string()).unwrap();
    CredentialStore::new(dir)
}
pub fn read_credentials(store: &CredentialStore) -> Value {
    serde_json::from_slice(&std::fs::read(store.credentials_path()).unwrap()).unwrap()
}
pub fn tokens(access: &str, refresh: &str, expiry: u64) -> Value {
    json!({"access_token":access, "refresh_token":refresh, "expires_in":expiry,
        "scope":"org:create_api_key user:profile user:inference"})
}
pub async fn answer_token(server: &MockServer, grant: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_partial_json(json!({"grant_type":grant})))
        .respond_with(response)
        .mount(server)
        .await;
}
pub async fn browser_return(
    params: &HashMap<String, String>,
    code: &str,
    state: &str,
) -> (u16, String) {
    let url = Url::parse_with_params(&params["redirect_uri"], &[("code", code), ("state", state)])
        .unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}
pub async fn login(
    server: &MockServer,
    store: &CredentialStore,
) -> (
    Result<SignInOutcome, SignInError>,
    HashMap<String, String>,
    (u16, String),
) {
    let attempt = SignInAttempt::start(store.clone(), endpoints(server))
        .await
        .unwrap();
    let params = query(attempt.authorization_url());
    let waiting =
        tokio::spawn(async move { attempt.finish(Duration::from_secs(5), &pages()).await });
    let page = browser_return(&params, "authorization-code", &params["state"]).await;
    (waiting.await.unwrap(), params, page)
}
pub fn sse(events: Vec<Value>) -> ResponseTemplate {
    let body: String = events
        .into_iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}
pub fn message_start() -> Value {
    json!({"type":"message_start", "message":{"id":"msg_test", "type":"message", "role":"assistant", "content":[],
        "model":"claude-opus-5-5", "usage":{"input_tokens":10,"output_tokens":1}}})
}
pub fn text_response() -> ResponseTemplate {
    sse(vec![
        message_start(),
        json!({"type":"content_block_start", "index":0, "content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta", "index":0, "delta":{"type":"text_delta","text":"Hello"}}),
        json!({"type":"content_block_stop", "index":0}),
        json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"}, "usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ])
}
pub async fn answer_messages(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(response)
        .mount(server)
        .await;
}

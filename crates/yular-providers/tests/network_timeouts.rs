//! Network timeouts and connection reuse of the model clients, against a
//! local raw-TCP server that can stop answering at any point.
//!
//! wiremock always sends a whole response at once, so it cannot play a
//! connection that goes silent in the middle of a stream; this server can.
//! No real API is contacted.

#[path = "support/claude_sign_in.rs"]
mod claude_sign_in;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use yular_protocol::Message;
use yular_providers::anthropic::subscription::{Endpoints, SubscriptionSession};
use yular_providers::{
    AnthropicProvider, OpenAiProvider, Provider, ProviderError, Request, StreamEvent, Timeouts,
};

/// Short enough to keep the tests fast, long enough that a loaded CI machine
/// does not hit it while the server is still answering.
const IDLE: Duration = Duration::from_millis(500);

/// How long a test waits for the client to give up before failing itself.
const TEST_LIMIT: Duration = Duration::from_secs(30);

fn short_timeouts() -> Timeouts {
    Timeouts {
        connect: Duration::from_secs(5),
        idle: IDLE,
    }
}

/// What the server does with each request it reads.
#[derive(Clone)]
enum Behaviour {
    /// Sends the whole response and keeps the connection open for the next.
    Answer(String),
    /// Sends the headers and the start of the body, then goes silent while
    /// keeping the connection open.
    StallAfter(&'static str),
    /// Reads the request and never answers.
    Silent,
}

struct FakeServer {
    url: String,
    connections: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
}

impl FakeServer {
    async fn start(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let (accepted, served) = (connections.clone(), requests.clone());
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                accepted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(socket, behaviour.clone(), served.clone()));
            }
        });
        Self {
            url,
            connections,
            requests,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// Serves requests on one connection until the client closes it.
async fn serve(mut socket: TcpStream, behaviour: Behaviour, requests: Arc<AtomicUsize>) {
    while read_request(&mut socket).await.is_some() {
        requests.fetch_add(1, Ordering::SeqCst);
        match &behaviour {
            Behaviour::Answer(body) => {
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
                    body.len()
                );
                if socket.write_all(head.as_bytes()).await.is_err()
                    || socket.write_all(body.as_bytes()).await.is_err()
                {
                    return;
                }
            }
            Behaviour::StallAfter(start) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
                let chunk = format!("{:x}\r\n{start}\r\n", start.len());
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(chunk.as_bytes()).await;
                // Hold the connection open, silently, until the client
                // gives up and closes it.
                let mut sink = [0u8; 1024];
                while matches!(socket.read(&mut sink).await, Ok(n) if n > 0) {}
                return;
            }
            Behaviour::Silent => {
                let mut sink = [0u8; 1024];
                while matches!(socket.read(&mut sink).await, Ok(n) if n > 0) {}
                return;
            }
        }
    }
}

/// Reads one HTTP request (head and `content-length` body). Returns `None`
/// once the client has closed the connection.
async fn read_request(socket: &mut TcpStream) -> Option<()> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break position + 4;
        }
        let n = socket.read(&mut buffer).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |value| value.trim().parse().unwrap());
    while data.len() < head_end + length {
        let n = socket.read(&mut buffer).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
    }
    Some(())
}

fn request() -> Request {
    Request {
        model: "test-model".into(),
        system: None,
        messages: vec![Message::user_text("Hello")],
        tools: Vec::new(),
        max_output_tokens: 64,
    }
}

/// Runs one call to the end and returns every item, or the error that
/// stopped the call before its stream started.
async fn run(provider: &dyn Provider) -> Vec<Result<StreamEvent, ProviderError>> {
    let call = async {
        match provider.stream(request()).await {
            Ok(stream) => stream.collect().await,
            Err(error) => vec![Err(error)],
        }
    };
    tokio::time::timeout(TEST_LIMIT, call)
        .await
        .expect("the client gives up on a silent server by itself")
}

/// Asserts that the call ended with the idle timeout, reported as a network
/// error that says how long the provider was silent.
fn assert_idle_timeout(items: &[Result<StreamEvent, ProviderError>]) {
    match items.last() {
        Some(Err(ProviderError::Network(message))) => assert!(
            message.contains("no data from the provider for 0.5 seconds"),
            "{message}"
        ),
        other => panic!("expected an idle-timeout network error, got {other:?}"),
    }
}

// ----- Anthropic ---------------------------------------------------------------

const ANTHROPIC_START: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"test-model","stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
    "\n\n",
);

const ANTHROPIC_END: &str = concat!(
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

fn anthropic_answer() -> String {
    format!("{ANTHROPIC_START}{ANTHROPIC_END}")
}

fn api_key_provider(server: &FakeServer) -> AnthropicProvider {
    AnthropicProvider::new("test-key")
        .with_base_url(&server.url)
        .with_timeouts(short_timeouts())
}

fn subscription_provider(server: &FakeServer, dir: &std::path::Path) -> AnthropicProvider {
    let store = claude_sign_in::write_credentials(dir, claude_sign_in::now());
    // The token endpoint is never contacted: the stored token is fresh.
    let endpoints = Endpoints::custom(
        format!("{}/authorize", server.url),
        format!("{}/token", server.url),
        server.url.clone(),
    );
    let session = SubscriptionSession::load(store, endpoints)
        .unwrap()
        .unwrap();
    AnthropicProvider::with_subscription(session).with_timeouts(short_timeouts())
}

#[tokio::test]
async fn an_anthropic_stream_that_goes_silent_ends_with_a_network_error() {
    let server = FakeServer::start(Behaviour::StallAfter(ANTHROPIC_START)).await;
    let items = run(&api_key_provider(&server)).await;
    // What arrived before the silence was passed on.
    assert_eq!(items[0], Ok(StreamEvent::TextDelta("Hel".into())));
    assert_idle_timeout(&items);
}

#[tokio::test]
async fn an_anthropic_server_that_never_answers_fails_the_call_with_a_network_error() {
    let server = FakeServer::start(Behaviour::Silent).await;
    let items = run(&api_key_provider(&server)).await;
    assert_eq!(items.len(), 1);
    assert_idle_timeout(&items);
}

#[tokio::test]
async fn a_subscription_stream_that_goes_silent_ends_with_a_network_error() {
    let server = FakeServer::start(Behaviour::StallAfter(ANTHROPIC_START)).await;
    let dir = tempfile::tempdir().unwrap();
    let items = run(&subscription_provider(&server, dir.path())).await;
    assert_eq!(items[0], Ok(StreamEvent::TextDelta("Hel".into())));
    assert_idle_timeout(&items);
}

#[tokio::test]
async fn subscription_calls_share_one_client_and_reuse_its_connection() {
    let server = FakeServer::start(Behaviour::Answer(anthropic_answer())).await;
    let dir = tempfile::tempdir().unwrap();
    let provider = subscription_provider(&server, dir.path());
    // A clone, as the core makes when it hands the provider around, shares
    // the same client.
    let clone = provider.clone();
    for provider in [&provider, &clone, &provider] {
        let items = run(provider).await;
        assert!(
            matches!(items.last(), Some(Ok(StreamEvent::Completed(_)))),
            "{items:?}"
        );
    }
    assert_eq!(server.requests(), 3);
    // A client built per request would have opened one connection each.
    assert_eq!(server.connections(), 1);
}

#[tokio::test]
async fn timeouts_do_not_cut_off_a_response_that_keeps_arriving() {
    let server = FakeServer::start(Behaviour::Answer(anthropic_answer())).await;
    let provider = api_key_provider(&server);
    for _ in 0..2 {
        let items = run(&provider).await;
        assert!(
            matches!(items.last(), Some(Ok(StreamEvent::Completed(_)))),
            "{items:?}"
        );
    }
    assert_eq!(server.connections(), 1);
}

// ----- OpenAI ------------------------------------------------------------------

const OPENAI_START: &str = concat!(
    "event: response.output_text.delta\n",
    r#"data: {"type":"response.output_text.delta","delta":"Hel"}"#,
    "\n\n",
);

#[tokio::test]
async fn an_openai_stream_that_goes_silent_ends_with_a_network_error() {
    let server = FakeServer::start(Behaviour::StallAfter(OPENAI_START)).await;
    let provider = OpenAiProvider::new("test-key")
        .with_base_url(&server.url)
        .with_timeouts(short_timeouts());
    let items = run(&provider).await;
    assert_eq!(items[0], Ok(StreamEvent::TextDelta("Hel".into())));
    assert_idle_timeout(&items);
}

#[tokio::test]
async fn an_openai_server_that_never_answers_fails_the_call_with_a_network_error() {
    let server = FakeServer::start(Behaviour::Silent).await;
    let provider = OpenAiProvider::new("test-key")
        .with_base_url(&server.url)
        .with_timeouts(short_timeouts());
    let items = run(&provider).await;
    assert_eq!(items.len(), 1);
    assert_idle_timeout(&items);
}

// ----- Defaults ----------------------------------------------------------------

#[test]
fn the_default_timeouts_limit_silence_generously_and_connecting_briefly() {
    let defaults = Timeouts::default();
    assert_eq!(defaults.connect, Duration::from_secs(30));
    assert_eq!(defaults.idle, Duration::from_secs(300));
    assert_eq!(defaults.connect, Timeouts::DEFAULT_CONNECT);
    assert_eq!(defaults.idle, Timeouts::DEFAULT_IDLE);
}

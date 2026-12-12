//! A JSON-RPC 2.0 client over one MCP connection.
//!
//! Two background tasks own the connection: one reads the server's messages
//! and routes each response to the request waiting for it (matched by id, so
//! any number of requests can be in flight at once), the other writes
//! outgoing messages one whole line at a time. Requests the server sends us
//! are answered by the reader directly: `ping` with an empty result, anything
//! else with "method not found", because yular offers the server no client
//! features (no roots, sampling or elicitation).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::transport::{Line, LineReader, Tail, write_message};

/// JSON-RPC's "method not found" error code.
const METHOD_NOT_FOUND: i64 = -32601;

/// An error response from the server.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The server's message.
    pub message: String,
    /// Extra information the server attached, if any.
    pub data: Option<Value>,
}

/// Why a request to a server did not produce a result.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RequestError {
    /// The server answered with a JSON-RPC error.
    #[error("the server returned error {}: {}", .0.code, .0.message)]
    Rpc(RpcError),
    /// No answer came within the time limit. The server was told to cancel
    /// the request (except for `initialize`, which must not be cancelled).
    #[error("the server did not answer within {} s", .0.as_secs_f64())]
    TimedOut(Duration),
    /// The caller cancelled the request; the server was told so.
    #[error("the request was cancelled")]
    Cancelled,
    /// The connection is gone, for the reason given.
    #[error("the connection to the server is closed ({0})")]
    Closed(String),
    /// The answer was a line longer than the configured limit, in bytes, and
    /// was dropped unread.
    #[error("the server's answer was {0} bytes long, more than yular accepts")]
    TooLarge(usize),
    /// The answer was neither a result nor an error.
    #[error("the server sent a malformed answer: {0}")]
    Malformed(String),
}

type Reply = Result<Value, RequestError>;

/// The state shared between the client and its background tasks.
#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    /// Where lines that are not JSON-RPC messages are noted.
    diagnostics: Arc<Tail>,
}

#[derive(Debug, Default)]
struct State {
    pending: HashMap<u64, oneshot::Sender<Reply>>,
    /// Set once the connection is closed, with the reason.
    closed: Option<String>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers a request waiting for its answer, unless the connection is
    /// already closed. Checking and inserting under one lock means no request
    /// can slip in after [`Shared::close`] and then wait forever.
    fn register(&self, id: u64, sender: oneshot::Sender<Reply>) -> Result<(), RequestError> {
        let mut state = self.lock();
        if let Some(reason) = &state.closed {
            return Err(RequestError::Closed(reason.clone()));
        }
        state.pending.insert(id, sender);
        Ok(())
    }

    /// Stops waiting for a request. Returns whether it was still waiting.
    fn forget(&self, id: u64) -> bool {
        self.lock().pending.remove(&id).is_some()
    }

    fn resolve(&self, id: u64, reply: Reply) {
        let sender = self.lock().pending.remove(&id);
        if let Some(sender) = sender {
            // The requester may have stopped waiting in the meantime.
            let _ = sender.send(reply);
        }
    }

    /// Marks the connection closed and fails every waiting request. Only the
    /// first reason is kept: it is the cause, later ones are consequences.
    fn close(&self, reason: String) {
        let pending = {
            let mut state = self.lock();
            if state.closed.is_none() {
                state.closed = Some(reason);
            }
            std::mem::take(&mut state.pending)
        };
        let reason = self.closed_reason().unwrap_or_default();
        for (_, sender) in pending {
            let _ = sender.send(Err(RequestError::Closed(reason.clone())));
        }
    }

    fn closed_reason(&self) -> Option<String> {
        self.lock().closed.clone()
    }
}

/// A JSON-RPC client for one server. Dropping it stops its background tasks
/// and closes the writing side of the connection.
#[derive(Debug)]
pub(crate) struct Client {
    shared: Arc<Shared>,
    outgoing: mpsc::UnboundedSender<Value>,
    /// Stops both background tasks.
    stop: CancellationToken,
    next_id: AtomicU64,
}

impl Client {
    /// Starts the client on a connection. Must be called inside a Tokio
    /// runtime, because it spawns the reader and writer tasks.
    pub(crate) fn new<R, W>(
        reader: R,
        writer: W,
        max_message_bytes: usize,
        diagnostics: Arc<Tail>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            diagnostics,
        });
        // Unbounded, so the reader never blocks when it answers a ping. A
        // bounded queue could deadlock: the reader waits for room, the writer
        // waits for the server to read, the server waits for us to read.
        let (outgoing, incoming) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        tokio::spawn(read_loop(
            LineReader::new(reader, max_message_bytes),
            Arc::clone(&shared),
            outgoing.clone(),
            stop.clone(),
        ));
        tokio::spawn(write_loop(
            writer,
            incoming,
            Arc::clone(&shared),
            stop.clone(),
        ));
        Self {
            shared,
            outgoing,
            stop,
            next_id: AtomicU64::new(1),
        }
    }

    /// Sends a request and waits for its answer, at most `timeout`, and only
    /// until `cancel` fires. If the wait ends without an answer (timeout,
    /// cancellation, or the returned future being dropped) and `cancellable`
    /// is set, the server is sent `notifications/cancelled` for it, and an
    /// answer arriving later is ignored.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
        cancellable: bool,
    ) -> Result<Value, RequestError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.shared.register(id, sender)?;
        let mut guard = PendingGuard {
            client: self,
            id,
            cancellable,
            reason: "the request was abandoned",
            armed: true,
        };

        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        if self.outgoing.send(message).is_err() {
            guard.armed = false;
            self.shared.forget(id);
            return Err(RequestError::Closed(self.closed_reason()));
        }

        let never = CancellationToken::new();
        let cancel = cancel.unwrap_or(&never);
        tokio::select! {
            reply = receiver => {
                guard.armed = false;
                reply.unwrap_or_else(|_| Err(RequestError::Closed(self.closed_reason())))
            }
            () = tokio::time::sleep(timeout) => {
                guard.reason = "the client stopped waiting after its timeout";
                Err(RequestError::TimedOut(timeout))
            }
            () = cancel.cancelled() => {
                guard.reason = "the user cancelled the request";
                Err(RequestError::Cancelled)
            }
        }
    }

    /// Sends a notification. Fails only if the connection is closed.
    pub(crate) fn notify(&self, method: &str, params: Option<Value>) -> Result<(), RequestError> {
        let mut message = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        if let Some(reason) = self.shared.closed_reason() {
            return Err(RequestError::Closed(reason));
        }
        self.outgoing
            .send(message)
            .map_err(|_| RequestError::Closed(self.closed_reason()))
    }

    /// Why the connection is closed, or `None` while it is open.
    pub(crate) fn closed(&self) -> Option<String> {
        self.shared.closed_reason()
    }

    /// Closes the connection: stops the background tasks, which closes the
    /// writing side (a server's stdin), and fails every waiting request.
    pub(crate) fn close(&self, reason: &str) {
        self.shared.close(reason.to_string());
        self.stop.cancel();
    }

    fn closed_reason(&self) -> String {
        self.shared
            .closed_reason()
            .unwrap_or_else(|| "the connection was closed".to_string())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close("the client was dropped");
    }
}

/// Cleans up after a request that ends without an answer, however it ends:
/// it stops waiting and tells the server the request is cancelled.
struct PendingGuard<'a> {
    client: &'a Client,
    id: u64,
    cancellable: bool,
    reason: &'static str,
    armed: bool,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Only a request still waiting is cancelled: the specification says
        // to reference only requests believed to be in progress.
        if self.client.shared.forget(self.id) && self.cancellable {
            let _ = self.client.notify(
                "notifications/cancelled",
                Some(json!({ "requestId": self.id, "reason": self.reason })),
            );
        }
    }
}

async fn read_loop<R: AsyncRead + Unpin>(
    mut lines: LineReader<R>,
    shared: Arc<Shared>,
    outgoing: mpsc::UnboundedSender<Value>,
    stop: CancellationToken,
) {
    let reason = loop {
        let next = tokio::select! {
            biased;
            () = stop.cancelled() => break "the connection was closed by yular".to_string(),
            next = lines.next_line() => next,
        };
        match next {
            Ok(None) => break "the server closed its output".to_string(),
            Err(error) => break format!("reading from the server failed: {error}"),
            Ok(Some(Line::Complete(bytes))) => handle_line(&bytes, &shared, &outgoing),
            Ok(Some(Line::TooLong { len, head, tail })) => {
                handle_too_long(len, &head, &tail, &shared);
            }
        }
    };
    shared.close(reason);
}

async fn write_loop<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut incoming: mpsc::UnboundedReceiver<Value>,
    shared: Arc<Shared>,
    stop: CancellationToken,
) {
    loop {
        let message = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            message = incoming.recv() => match message {
                Some(message) => message,
                None => break,
            },
        };
        let written = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            written = write_message(&mut writer, &message) => written,
        };
        if let Err(error) = written {
            shared.close(format!("writing to the server failed: {error}"));
            break;
        }
    }
    // Ending the stream is how a stdio client asks the server to exit.
    let _ = tokio::time::timeout(Duration::from_secs(1), writer.shutdown()).await;
}

fn handle_line(bytes: &[u8], shared: &Shared, outgoing: &mpsc::UnboundedSender<Value>) {
    let text = bytes.trim_ascii();
    if text.is_empty() {
        return;
    }
    let value: Value = match serde_json::from_slice(text) {
        Ok(value) => value,
        Err(_) => {
            note_noise(shared, text);
            return;
        }
    };
    match value {
        // A batch (allowed by protocol revision 2025-03-26 only): handle each
        // message and answer the requests in it with one batch.
        Value::Array(messages) => {
            let replies: Vec<Value> = messages
                .into_iter()
                .filter_map(|message| handle_message(message, shared))
                .collect();
            if !replies.is_empty() {
                let _ = outgoing.send(Value::Array(replies));
            }
        }
        message => {
            if let Some(reply) = handle_message(message, shared) {
                let _ = outgoing.send(reply);
            }
        }
    }
}

/// Handles one message and returns the reply to send, if it needs one.
fn handle_message(message: Value, shared: &Shared) -> Option<Value> {
    let Value::Object(mut object) = message else {
        note_noise(shared, message.to_string().as_bytes());
        return None;
    };
    if let Some(method) = object.get("method").and_then(Value::as_str) {
        let id = object.get("id").filter(|id| !id.is_null()).cloned();
        // Without an id it is a notification, which gets no reply. yular
        // needs none of them: `notifications/tools/list_changed` is ignored
        // because the tool list is fixed for the life of the connection.
        let id = id?;
        let reply = if method == "ping" {
            json!({ "jsonrpc": "2.0", "id": id, "result": {} })
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": METHOD_NOT_FOUND, "message": format!("Method not found: {method}") }
            })
        };
        return Some(reply);
    }
    let Some(id) = object.get("id").and_then(request_id) else {
        // A response without a usable id (an error about a message the
        // server could not parse, for example) cannot be matched to a request.
        note_noise(shared, Value::Object(object).to_string().as_bytes());
        return None;
    };
    let reply = if let Some(error) = object.remove("error") {
        Err(RequestError::Rpc(parse_error(error)))
    } else if let Some(result) = object.remove("result") {
        Ok(result)
    } else {
        Err(RequestError::Malformed(
            "a response with neither `result` nor `error`".to_string(),
        ))
    };
    shared.resolve(id, reply);
    None
}

/// Our request ids are integers; a server that echoes one back as a string
/// of digits is understood too.
fn request_id(id: &Value) -> Option<u64> {
    match id {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn parse_error(error: Value) -> RpcError {
    let object = match error {
        Value::Object(object) => object,
        other => {
            let mut object = Map::new();
            object.insert("message".to_string(), Value::String(other.to_string()));
            object
        }
    };
    RpcError {
        code: object.get("code").and_then(Value::as_i64).unwrap_or(0),
        message: object
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("(no message)")
            .to_string(),
        data: object.get("data").cloned(),
    }
}

/// An over-long line is dropped, but if it is the answer to a request that
/// request should fail now rather than wait for its timeout. JSON writers put
/// the top-level id either before the result or after it, so it is looked
/// for at both ends of the line, in places where only the top-level id can
/// be: as a key of the outermost object near the start, or as the very last
/// member at the end.
fn handle_too_long(len: usize, head: &[u8], tail: &[u8], shared: &Shared) {
    shared.diagnostics.push(&format!(
        "stdout: dropped a message of {len} bytes, over the size limit"
    ));
    let id = id_near_start(head).or_else(|| id_at_end(tail));
    if let Some(id) = id {
        shared.resolve(id, Err(RequestError::TooLarge(len)));
    }
}

/// The value of an `"id"` key of the outermost object, read from the start
/// of a JSON text. Keys inside nested objects and strings are skipped.
fn id_near_start(fragment: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(fragment);
    let mut chars = text.char_indices().peekable();
    let mut depth = 0usize;
    while let Some((index, c)) = chars.next() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            '"' => {
                // Read the whole string, honouring escapes.
                let start = index + 1;
                let mut end = None;
                while let Some((i, c)) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' => {
                            end = Some(i);
                            break;
                        }
                        _ => {}
                    }
                }
                let end = end?;
                if depth == 1 && &text[start..end] == "id" {
                    return leading_id(text[end + 1..].trim_start().strip_prefix(':')?);
                }
            }
            _ => {}
        }
    }
    None
}

/// The id when a JSON text ends with `"id": <number>}`.
fn id_at_end(fragment: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(fragment);
    let rest = text.trim_end().strip_suffix('}')?.trim_end();
    let rest = rest.strip_suffix('"').unwrap_or(rest);
    let digits_start = rest.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let id = rest[digits_start..].parse().ok()?;
    let before = rest[..digits_start].trim_end();
    let before = before.strip_suffix('"').unwrap_or(before).trim_end();
    before
        .strip_suffix(':')?
        .trim_end()
        .ends_with("\"id\"")
        .then_some(id)
}

/// Reads a number, or a string of digits, at the start of `text`.
fn leading_id(text: &str) -> Option<u64> {
    let text = text.trim_start();
    let text = text.strip_prefix('"').unwrap_or(text);
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Notes a line that is not a JSON-RPC message, for the diagnostics shown if
/// the server fails. Servers that log to stdout by mistake produce these.
fn note_noise(shared: &Shared, bytes: &[u8]) {
    shared
        .diagnostics
        .push(&format!("stdout: {}", String::from_utf8_lossy(bytes)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_top_level_id_is_found_at_either_end_of_a_long_line() {
        assert_eq!(
            id_near_start(br#"{"jsonrpc":"2.0","id":17,"result":{"#),
            Some(17)
        );
        assert_eq!(id_near_start(br#"{"id":"9","#), Some(9));
        // Nested keys and string contents named "id" do not count.
        assert_eq!(
            id_near_start(br#"{"result":{"content":[{"id":3,"text":"\"id\":4"#),
            None
        );
        assert_eq!(id_near_start(br#"{"name":"id","x":1"#), None);
        assert_eq!(id_at_end(br#"xyz"}]},"jsonrpc":"2.0","id": 5}"#), Some(5));
        assert_eq!(id_at_end(br#"xyz"}]},"id":"12"}"#), Some(12));
        assert_eq!(id_at_end(br#"xyz","count": 5}"#), None);
        assert_eq!(id_at_end(b"no json here"), None);
    }

    #[test]
    fn error_objects_are_parsed_leniently() {
        let error = parse_error(json!({ "code": -32602, "message": "bad", "data": [1] }));
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "bad");
        assert_eq!(error.data, Some(json!([1])));
        let odd = parse_error(json!("just text"));
        assert_eq!(odd.code, 0);
        assert!(odd.message.contains("just text"));
    }
}

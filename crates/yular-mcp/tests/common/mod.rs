//! A scripted MCP server on the other end of an in-memory pipe: each test
//! reads what the client sent and writes exactly the answers it wants.

#![allow(dead_code)]

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, split,
};
use yular_mcp::{McpServer, StartError, StreamOptions};

/// How long a test waits for a message before deciding it is not coming.
const PATIENCE: Duration = Duration::from_secs(10);

/// The server side of the pipe.
pub struct Fake {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
}

/// The client's ends of a new pipe, and the fake server on the other end.
pub fn pipe() -> (ReadHalf<DuplexStream>, WriteHalf<DuplexStream>, Fake) {
    let (client, server) = tokio::io::duplex(1 << 20);
    let (client_reader, client_writer) = split(client);
    let (server_reader, server_writer) = split(server);
    (
        client_reader,
        client_writer,
        Fake {
            reader: BufReader::new(server_reader),
            writer: server_writer,
        },
    )
}

impl Fake {
    /// The next message from the client. Panics if none comes in time.
    pub async fn recv(&mut self) -> Value {
        self.recv_within(PATIENCE)
            .await
            .expect("the client sent nothing")
    }

    /// The next message, or `None` if nothing arrives within `wait` or the
    /// client closed the pipe.
    pub async fn recv_within(&mut self, wait: Duration) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(wait, self.reader.read_line(&mut line)).await {
            Ok(Ok(0)) | Err(_) => None,
            Ok(Ok(_)) => {
                assert!(line.ends_with('\n'), "a message must end with a newline");
                assert_eq!(
                    line.trim_end_matches('\n').lines().count(),
                    1,
                    "a message must be exactly one line"
                );
                Some(serde_json::from_str(&line).expect("the client sent invalid JSON"))
            }
            Ok(Err(error)) => panic!("reading from the client failed: {error}"),
        }
    }

    /// Whether the client closed its writing end (the server's stdin).
    pub async fn sees_end_of_input(&mut self) -> bool {
        let mut line = String::new();
        matches!(
            tokio::time::timeout(PATIENCE, self.reader.read_line(&mut line)).await,
            Ok(Ok(0))
        )
    }

    /// Sends a message as one line.
    pub async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        self.send_raw(&line).await;
    }

    /// Sends bytes exactly as given.
    pub async fn send_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    /// Closes the server's output, as a server that exits does.
    pub async fn close(&mut self) {
        self.writer.shutdown().await.unwrap();
    }

    /// Answers a request with a result.
    pub async fn reply(&mut self, request: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
            .await;
    }

    /// Receives a request, checks its method, and returns it.
    pub async fn expect_request(&mut self, method: &str) -> Value {
        let request = self.recv().await;
        assert_eq!(request["method"], method, "{request}");
        assert!(request["id"].is_u64(), "{request}");
        assert_eq!(request["jsonrpc"], "2.0");
        request
    }

    /// Plays the server's side of a normal start: answers `initialize` with
    /// `version`, takes `notifications/initialized`, and lists `tools` in one
    /// page.
    pub async fn handshake(&mut self, version: &str, tools: Value) {
        let initialize = self.expect_request("initialize").await;
        self.reply(
            &initialize,
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "fake-server", "version": "1.2.3" }
            }),
        )
        .await;
        let initialized = self.recv().await;
        assert_eq!(initialized["method"], "notifications/initialized");
        let list = self.expect_request("tools/list").await;
        self.reply(&list, json!({ "tools": tools })).await;
    }
}

/// Options with short timeouts, so failure tests run quickly.
pub fn quick_options() -> StreamOptions {
    StreamOptions {
        startup_timeout: Duration::from_secs(10),
        tool_timeout: Duration::from_secs(10),
        ..StreamOptions::default()
    }
}

/// Connects a server named `docs` with these tools over a pipe.
pub async fn connected(tools: Value, options: StreamOptions) -> (McpServer, Fake) {
    let (reader, writer, mut fake) = pipe();
    let (server, ()) = tokio::join!(
        McpServer::connect_streams("docs", reader, writer, options),
        fake.handshake("2025-11-25", tools)
    );
    (server.expect("the server should connect"), fake)
}

/// Starts a connection and lets `script` play the server's side of it.
pub async fn start_with<F>(script: F, options: StreamOptions) -> Result<McpServer, StartError>
where
    F: AsyncFnOnce(&mut Fake),
{
    let (reader, writer, mut fake) = pipe();
    let (server, ()) = tokio::join!(
        McpServer::connect_streams("docs", reader, writer, options),
        script(&mut fake)
    );
    // Keep the pipe open until the client has finished with it.
    drop(fake);
    server
}

/// A tool definition as a server would list it.
pub fn tool_definition(name: &str) -> Value {
    json!({
        "name": name,
        "description": format!("The {name} tool."),
        "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } }
    })
}

/// A text result, as `tools/call` returns it.
pub fn text_result(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

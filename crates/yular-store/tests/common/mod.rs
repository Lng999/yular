//! Helpers shared by the test files of this crate.

// Each test file is compiled on its own and uses only some of these.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use yular_protocol::{
    ContentBlock, Message, Reasoning, Role, ToolResult, ToolStatus, ToolUse, Usage,
};
use yular_store::{MemoryStore, NewSession, SessionStore, SqliteStore, TurnRecord, TurnStatus};

/// A store under test, plus a way to get a second handle on the same data,
/// as a second yular process would have.
pub struct Fixture {
    /// The store the test uses.
    pub store: Arc<dyn SessionStore>,
    /// Opens another handle on the same sessions.
    second: Box<dyn Fn() -> Arc<dyn SessionStore>>,
    /// Kept alive until the stores are dropped: fields drop in order, and
    /// Windows cannot delete a database file that is still open.
    _dir: Option<TempDir>,
}

impl Fixture {
    /// Another handle on the same sessions: a second database connection,
    /// or the same `MemoryStore`.
    pub fn second_handle(&self) -> Arc<dyn SessionStore> {
        (self.second)()
    }
}

/// A fresh, empty `MemoryStore`.
pub fn memory_fixture() -> Fixture {
    let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
    let shared = Arc::clone(&store);
    Fixture {
        store,
        second: Box::new(move || Arc::clone(&shared)),
        _dir: None,
    }
}

/// A fresh `SqliteStore` in a temporary directory.
pub fn sqlite_fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = database_path(&dir);
    let store: Arc<dyn SessionStore> = Arc::new(SqliteStore::open(&path).unwrap());
    Fixture {
        store,
        second: Box::new(move || Arc::new(SqliteStore::open(&path).unwrap())),
        _dir: Some(dir),
    }
}

/// Where the tests put the database inside a temporary directory. A nested
/// directory, so that creating it is tested too.
pub fn database_path(dir: &TempDir) -> PathBuf {
    dir.path().join("data").join("yular").join("sessions.db")
}

/// A typical new session in `cwd`.
pub fn new_session_in(cwd: &Path) -> NewSession {
    NewSession {
        cwd: cwd.to_path_buf(),
        provider: "anthropic".to_owned(),
        model: "test-model".to_owned(),
        system_prompt: "You are a helpful assistant.".to_owned(),
        title: None,
        parent: None,
    }
}

/// A typical new session.
pub fn new_session() -> NewSession {
    new_session_in(Path::new("/work/project"))
}

/// A user message with the given text.
pub fn text(text: &str) -> Message {
    Message::user_text(text)
}

/// One message with every kind of content block the protocol has, with
/// values that are easy to get wrong: nested JSON, Unicode, quotes,
/// newlines.
pub fn messages_of_every_kind() -> Vec<Message> {
    vec![
        Message::user_text("Fix the bug in \"main.rs\", please.\nThanks! ü 漢字 🦀"),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Reasoning(Reasoning {
                    provider: "anthropic".to_owned(),
                    text: "Let me look at the file first.".to_owned(),
                    opaque: json!({
                        "signature": "c2lnbmF0dXJl",
                        "nested": { "list": [1, 2.5, null, true, "x"] },
                    }),
                }),
                ContentBlock::Text {
                    text: "I will read it.".to_owned(),
                    meta: None,
                },
                ContentBlock::ToolUse(ToolUse {
                    id: "call_1".to_owned(),
                    name: "read".to_owned(),
                    input: json!({ "path": "src/main.rs", "limit": 200 }),
                }),
            ],
        },
        Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "call_1".to_owned(),
                    content: "fn main() {\n\tprintln!(\"hi\");\n}\n".to_owned(),
                    status: ToolStatus::Ok,
                }),
                ContentBlock::ToolResult(ToolResult {
                    tool_use_id: "call_2".to_owned(),
                    content: "permission denied".to_owned(),
                    status: ToolStatus::Error,
                }),
            ],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: String::new(),
                meta: None,
            }],
        },
    ]
}

/// A turn summary with distinct numbers in every usage field.
pub fn turn(status: TurnStatus, scale: u64) -> TurnRecord {
    TurnRecord {
        status,
        usage: Usage {
            input_tokens: scale,
            output_tokens: 2 * scale,
            cache_read_input_tokens: 3 * scale,
            cache_creation_input_tokens: 4 * scale,
        },
        steps: 2,
        started_at_ms: 1_000,
        finished_at_ms: 2_000,
        error: match status {
            TurnStatus::Failed => Some("the provider returned 500".to_owned()),
            _ => None,
        },
    }
}

/// Waits long enough for the millisecond clock to move on, so that the
/// next write gets a later `updated_at_ms` than the previous one.
pub fn next_millisecond() {
    std::thread::sleep(std::time::Duration::from_millis(3));
}

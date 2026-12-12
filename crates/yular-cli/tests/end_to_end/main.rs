//! End-to-end tests: the compiled `yular` binary, run as a child process,
//! against a local fake of each provider's API, with the real tools working
//! in a temporary directory.
//!
//! Nothing here contacts the network beyond `127.0.0.1`.

#![cfg(debug_assertions)]

mod anthropic;
#[path = "../../../yular-providers/tests/support/claude_sign_in.rs"]
mod claude_sign_in;
mod claude_subscription;
// The sign-in tests point the binary at a mock through test variables that
// only a debug build reads.
#[cfg(debug_assertions)]
mod chatgpt;
mod mcp;
mod openai;
#[cfg(debug_assertions)]
#[path = "../../../yular-providers/tests/support/sign_in.rs"]
mod sign_in;
mod support;

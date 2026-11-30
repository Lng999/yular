//! End-to-end tests: the compiled `yular` binary, run as a child process,
//! against a local fake of each provider's API, with the real tools working
//! in a temporary directory.
//!
//! Nothing here contacts the network beyond `127.0.0.1`.

mod anthropic;
mod chatgpt;
mod openai;
#[path = "../../../yular-providers/tests/support/sign_in.rs"]
mod sign_in;
mod support;

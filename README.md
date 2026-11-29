# yular

**English** · [Türkçe](README.tr.md)

An open-source agent harness written in Rust: one core engine, with a terminal
interface and a desktop app on top of it.

*Yular* is the Turkish word for a halter, the piece of tack used to lead a
horse. A harness does the same job for a language model: it gives the model
tools, memory and limits, and keeps it pointed at the task.

> **Status: just started.** Nothing here is usable yet. The repository
> currently holds the project skeleton and the roadmap.

## What it is going to be

- **One core, several front ends.** The agent loop, tools, permissions and
  sessions live in a core that knows nothing about any interface. The terminal
  UI and the desktop app are thin clients that speak one protocol to it, so a
  session started in the terminal can be continued in the app.
- **Multi-provider.** Anthropic and OpenAI first, behind a common interface.
- **Cross-platform.** macOS, Linux and Windows, tested on all three in CI.
- **A single binary.** No runtime to install.
- **Bilingual.** The interface and the documentation come in English and
  Turkish.
- **Plays well with what you already have.** Reads `AGENTS.md` and `CLAUDE.md`
  project instructions; skill and hook compatibility is planned.

See the [roadmap](docs/ROADMAP.md) for the order things will be built in.

## Building

You need a recent stable [Rust toolchain](https://rustup.rs).

```sh
git clone https://github.com/Lng999/yular
cd yular
cargo build
cargo test
cargo run -p yular-cli
```

## Layout

| Crate | Role |
|---|---|
| `yular-protocol` | Event, command and message types shared by the core and its front ends |
| `yular-providers` | Model provider clients (HTTP + streaming) |
| `yular-tools` | Built-in tools: read, write, edit, shell, search |
| `yular-permissions` | Permission rules and sandboxing |
| `yular-store` | Session storage |
| `yular-core` | The agent loop, session state, context management |
| `yular-tui` | Terminal interface |
| `yular-cli` | The `yular` binary |

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.

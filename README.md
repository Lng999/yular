# yular

**English** · [Türkçe](README.tr.md)

An open-source agent harness written in Rust: one core engine, with a terminal
interface and a desktop app on top of it.

*Yular* is the Turkish word for a halter, the piece of tack used to lead a
horse. A harness does the same job for a language model: it gives the model
tools, memory and limits, and keeps it pointed at the task.

> **Status: stage 1 of the [roadmap](docs/ROADMAP.md) is implemented.** The
> `yular` command line can already run a model in a loop with four tools. It
> has so far been tested only against local mock servers that imitate the
> provider APIs, **not yet against the live Anthropic or OpenAI APIs**, so
> expect rough edges when you point it at a real one. There is **no sandbox
> yet**: tool calls run with your own user's permissions.

## What works today

- **Two providers, with an API key:** Anthropic (Messages API) and OpenAI
  (Responses API), both streaming.
- **Four tools:** `read` a file, `write` a file, `edit` part of a file, and run
  a `shell` command (bash or sh on macOS and Linux, PowerShell on Windows).
- **Approval prompts:** `read` runs without asking. Every call to `write`,
  `edit` or `shell` asks first, unless you pass `--yes`. When standard input
  is not a terminal (for example in a pipe or a script), nobody can answer, so
  those calls are denied and the model is told why.
- **One-shot and interactive modes:** give a prompt as an argument to run one
  task and exit, or start `yular` without one to type prompts line by line.

Not there yet: saved sessions, the full-screen terminal interface, the desktop
app, project instruction files, and everything else listed in the
[roadmap](docs/ROADMAP.md).

## Building and running

You need a recent stable [Rust toolchain](https://rustup.rs). yular is not
published anywhere yet, so build it from source:

```sh
git clone https://github.com/Lng999/yular
cd yular
cargo build --release
cargo test
```

The binary is `target/release/yular`. You can also run it straight from the
source tree with `cargo run -p yular-cli -- <options>`.

### Environment variables

| Variable | Meaning |
|---|---|
| `ANTHROPIC_API_KEY` | API key for Anthropic |
| `OPENAI_API_KEY` | API key for OpenAI |
| `ANTHROPIC_BASE_URL` | Another server to use instead of `https://api.anthropic.com`, such as a proxy |
| `OPENAI_BASE_URL` | Another server to use instead of `https://api.openai.com`; a trailing `/v1` is accepted |

Without `--provider`, yular uses Anthropic if `ANTHROPIC_API_KEY` is set, and
OpenAI otherwise. yular never prints the key, and removes it from error
messages that a server echoes it in.

### Options

| Option | Meaning |
|---|---|
| `PROMPT` or `-p, --prompt PROMPT` | Run this one prompt and exit. Without it, yular reads prompts line by line until `/exit` or end of input |
| `--provider anthropic\|openai` | The provider to use |
| `--model ID` | The model to use. Defaults: `claude-opus-5-5` for Anthropic, `gpt-6.2-astra` for OpenAI |
| `-y, --yes` | Approve every tool call without asking |
| `--max-steps N` | The most model calls one prompt may lead to (default 50) |
| `-C, --cwd DIR` | The directory to work in (default: the current directory) |

The model's answer goes to standard output; progress lines, questions, the
token count and errors go to standard error. The exit code is 0 when the last
prompt was answered, and not 0 when it failed or yular could not start.

### Example session

```text
$ export ANTHROPIC_API_KEY=...
$ yular "fix the bug in math_utils.py"
I'll look at the file first.
* read math_utils.py
  done
Allow edit math_utils.py? [y]es / [n]o / [a]lways: y
* edit math_utils.py
  done
Allow shell: cat math_utils.py? [y]es / [n]o / [a]lways: y
* shell: cat math_utils.py
  done
Fixed: `add` now returns a + b.
tokens: 270 input, 450 cached, 77 output
```

This is the task the end-to-end tests run, so the model's lines here come from
the mock server, not from a real model. The interface is in English only for
now.

At an approval prompt, `y` allows the call, `a` allows every later call of the
same tool in this session, and `n` denies it. Anything else you type also
denies it and is passed to the model as your reason, so you can say what to do
instead.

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
- **Plays well with what you already have.** It will read `AGENTS.md` and
  `CLAUDE.md` project instructions; skill and hook compatibility is planned.

See the [roadmap](docs/ROADMAP.md) for the order things will be built in.

## Layout

| Crate | Role |
|---|---|
| `yular-protocol` | Event, command and message types shared by the core and its front ends |
| `yular-providers` | Model provider clients (HTTP + streaming) |
| `yular-tools` | Built-in tools: read, write, edit, shell (search is planned) |
| `yular-permissions` | Permission rules and sandboxing (not started) |
| `yular-store` | Session storage (not started) |
| `yular-core` | The agent loop, session state, context management |
| `yular-tui` | Full-screen terminal interface (not started) |
| `yular-cli` | The `yular` binary, with a plain line-based interface |

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.

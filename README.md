# yular

**English** · [Türkçe](README.tr.md)

An open-source agent harness written in Rust: one core engine, with a terminal
interface and a desktop app on top of it.

*Yular* is the Turkish word for a halter, the piece of tack used to lead a
horse. A harness does the same job for a language model: it gives the model
tools, memory and limits, and keeps it pointed at the task.

> **Status: stage 1 of the [roadmap](docs/ROADMAP.md) is done.** The `yular`
> command line runs a model in a loop with four tools. On 2026-11-30 it ran
> against a live model for the first time, on macOS, signed in with a ChatGPT
> plan: in a real three-step task it read a file, found the bug, fixed it with
> `edit`, ran the test with `shell` and reported. **Not yet tried live:** the
> Anthropic API, the OpenAI API-key path, and any live run on Linux or
> Windows. Those are covered only by tests against local mock servers. There
> is **no sandbox yet**: tool calls run with your own user's permissions (see
> [Security notes](#security-notes)).

## What works today

- **Two providers, with an API key:** Anthropic (Messages API) and OpenAI
  (Responses API), both streaming.
- **OpenAI with a ChatGPT plan:** instead of an API key, you can sign in with
  a ChatGPT Plus or Pro account ([see below](#using-a-chatgpt-plan-instead-of-an-api-key)).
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

To have `yular` on your `PATH`, install it from the cloned repository:

```sh
cargo install --path crates/yular-cli
```

This builds a release binary and puts it in Cargo's bin directory
(`~/.cargo/bin`, or `%USERPROFILE%\.cargo\bin` on Windows), which rustup adds
to your `PATH`. Run the same command again to update it after a `git pull`.

### Environment variables

| Variable | Meaning |
|---|---|
| `ANTHROPIC_API_KEY` | API key for Anthropic |
| `OPENAI_API_KEY` | API key for OpenAI |
| `ANTHROPIC_BASE_URL` | Another server to use instead of `https://api.anthropic.com`, such as a proxy |
| `OPENAI_BASE_URL` | Another server to use instead of `https://api.openai.com`; a trailing `/v1` is accepted |

Without `--provider`, yular uses Anthropic if `ANTHROPIC_API_KEY` is set,
OpenAI if `OPENAI_API_KEY` is set, and otherwise OpenAI with a stored ChatGPT
sign-in. yular never prints a key, and removes it from error messages that a
server echoes it in.

### Options

| Option | Meaning |
|---|---|
| `PROMPT` or `-p, --prompt PROMPT` | Run this one prompt and exit. Without it, yular reads prompts line by line until `/exit` or end of input |
| `--provider anthropic\|openai` | The provider to use |
| `--model ID` | The model to use. Defaults: `claude-opus-5-5` for Anthropic, `gpt-6.2-astra` for OpenAI with an API key, `gpt-6.2-sol` for OpenAI with a ChatGPT sign-in |
| `-y, --yes` | Approve every tool call without asking |
| `--max-steps N` | The most model calls one prompt may lead to (default 50) |
| `-C, --cwd DIR` | The directory to work in (default: the current directory) |

The model's answer goes to standard output; progress lines, questions, the
token count and errors go to standard error. The exit code is 0 when the last
prompt was answered, and not 0 when it failed or yular could not start.

### Commands

| Command | Meaning |
|---|---|
| `yular login openai` | Sign in with ChatGPT to use your ChatGPT plan |
| `yular logout openai` | Sign out: revoke and remove the stored tokens |
| `yular logout openai --forget` | Also forget yular's registration with your account |
| `yular auth` | Show which credentials are set up, without showing any secret |

### Using a ChatGPT plan instead of an API key

Instead of an OpenAI API key, you can sign in with a ChatGPT Plus or Pro
account. yular uses the "Sign in with ChatGPT" flow that OpenAI documents for
open-source and locally run apps
([OpenAI's documentation](https://developers.openai.com/siwc/token-sharing-open-source)),
which OpenAI describes as a preview. Requests made this way count against your
ChatGPT plan's usage limits, not against an API account. You can review that
usage, limit it, or disconnect yular at
[ChatGPT settings → Usage](https://chatgpt.com/settings/usage).

```sh
yular login openai     # opens your browser; sign in and allow yular to use your plan
yular auth             # shows what is set up
yular "fix the bug"    # uses the sign-in when no API key is set
yular logout openai    # revokes and removes the tokens
```

- **Signing in.** The first time, yular registers itself with your account
  under the name `yular` (you can rename it before approving). The browser
  then returns to a temporary listener on `127.0.0.1`, so the sign-in has to
  be finished in a browser on the same computer. If the browser does not open
  by itself, yular prints the address to open.
- **The permission.** The sign-in page asks whether yular may use your
  ChatGPT plan. If you do not allow it, the sign-in is kept but not used; run
  `yular login openai` again to allow it, or set `OPENAI_API_KEY` instead.
- **Which credentials are used.** With `--provider openai`: `OPENAI_API_KEY`
  if it is set, otherwise the sign-in. Without `--provider`:
  `ANTHROPIC_API_KEY`, then `OPENAI_API_KEY`, then the sign-in. When the
  sign-in is used, yular says so in one line on standard error.
- **Models.** The default is `gpt-6.2-sol`, the model in OpenAI's examples
  for this flow; only the models your plan includes are available.
  `OPENAI_BASE_URL` does not apply: requests always go to
  `https://api.openai.com/v1/responses`.
- **Staying signed in.** Access tokens last one hour and are renewed
  automatically. Each renewal keeps the sign-in valid for another 30 days. If
  it can no longer be renewed (for example after 30 days without use, or
  after you disconnected yular in ChatGPT), yular tells you to run
  `yular login openai` again.
- **Signing out.** `yular logout openai` revokes the tokens and removes them,
  but keeps yular's registration with your account (which is not a secret),
  so the next sign-in does not register yular a second time. `--forget`
  removes the registration too. yular keeps one ChatGPT account at a time; to
  switch accounts, sign out with `--forget` and sign in again.

**Limits, according to OpenAI's documentation.** The flow is a preview, for
open-source and locally run apps. Only eligible Plus and Pro users can use
their plan with it. For Plus users, the five-hour usage limit is shared with
every other app that uses the plan. Requests must be streamed and are not
stored by OpenAI; several request options are not available (such as
temperature or a maximum output length, which yular leaves out on this route);
hosted tools such as image generation, file search and code interpreter are
not available (yular does not use them); audio and video input are not
supported. See OpenAI's
[preview limitations](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations).

**Where the credentials are stored.** In `credentials.json` in yular's
configuration directory: `~/.config/yular` on Linux (or
`$XDG_CONFIG_HOME/yular`), `~/Library/Application Support/yular` on macOS,
and `%APPDATA%\yular` on Windows. `yular auth` shows the exact path. The
file holds the tokens in plain text, as other command-line tools do. On macOS
and Linux only your user can read it; on Windows it is protected by your user
profile's permissions. Keeping them in the operating system's keychain is
planned for a later stage. Next to it, `host-id` holds a random identifier
for this computer, which the sign-in flow requires; it is not a secret.

**Your email address in the output.** yular shows the account's email
address shortened, for example `m…@example.com`, and paths in your home
directory starting with `~`, so that its output can be pasted into a bug
report. The full address is stored only in the credentials file.

**Tried against the live service on macOS only.** On 2026-11-30 yular
signed in with a real ChatGPT account on macOS and completed a real task with
it. On Linux and Windows the sign-in has been tested only against local mock
servers that imitate OpenAI's.

Signing in with a Claude subscription is not offered; Anthropic is used with
an API key.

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

## Security notes

- **There is no sandbox yet.** Tool calls run with your own user's
  permissions: `shell` can run any command you could run, and `write` and
  `edit` can change any file you can change.
- **The stored sign-in is a plain-text file.** yular's own `read` and `shell`
  tools could read it if a model were tricked into doing so, for example by
  instructions hidden in a file it reads. The approval prompts are what stand
  in the way, so do not use `--yes` on content you do not trust.
- **Planned:** keeping the sign-in in the operating system's keychain, and
  running tools in a sandbox.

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

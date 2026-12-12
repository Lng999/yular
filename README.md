# yular

**English** · [Türkçe](README.tr.md)

An open-source agent harness written in Rust: one core engine, with a terminal
interface and a desktop app on top of it.

*Yular* is the Turkish word for a halter, the piece of tack used to lead a
horse. A harness does the same job for a language model: it gives the model
tools, memory and limits, and keeps it pointed at the task.

> **Stage 2 is implemented.** The line-based CLI uses a session actor with
> saved history, permission decisions, interruption and project instructions.
> Tests exercise the core without a user interface and resume conversations in
> separate CLI processes against local mock providers. This change was checked
> on macOS; Linux and Windows still need CI verification. No live model or
> real sign-in was used for this stage. There is no sandbox yet.

## What works today

- **Two providers, with an API key:** Anthropic (Messages API) and OpenAI
  (Responses API), both streaming.
- **OpenAI with a ChatGPT plan:** instead of an API key, you can sign in with
  a ChatGPT Plus or Pro account ([see below](#using-a-chatgpt-plan-instead-of-an-api-key)).
- **Claude Pro / Max sign-in (unsanctioned):** `yular login anthropic` adds an
  optional subscription route ([risks and limits below](#using-a-claude-subscription-unsanctioned)).
- **Four tools:** `read` a file, `write` a file, `edit` part of a file, and run
  a `shell` command (bash or sh on macOS and Linux, PowerShell on Windows).
- **Permission decisions:** project reads normally run without asking; secret-looking
  files and outside reads ask, as do writes and commands. Deny rules and yular's
  protected paths still apply with `--yes`. Questions offer approval once,
  refusal, and the engine's specific remember choices.
- **Saved sessions:** every run saves its history. Use `--continue` to resume
  the newest session for the current directory, `--resume ID` to select one,
  and `yular sessions` to list them. `--ephemeral` keeps history in memory.
- **Project instructions:** user and project `AGENTS.md` files, with
  `CLAUDE.md` as the project fallback, are included in the system prompt.
- **Interruption:** Ctrl-C stops a turn and leaves a valid saved history.
- **One-shot and interactive modes:** give a prompt as an argument to run one
  task and exit, or start `yular` without one to type prompts line by line.

The full-screen terminal interface, desktop app, sandbox and context compaction
remain for later stages in the [roadmap](docs/ROADMAP.md).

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
OpenAI if `OPENAI_API_KEY` is set, then a stored ChatGPT sign-in, then a stored
Claude subscription sign-in. With an explicit provider, its API key wins over
its sign-in. yular never prints a key, and removes it from error messages that a
server echoes it in.

### Options

| Option | Meaning |
|---|---|
| `PROMPT` or `-p, --prompt PROMPT` | Run this one prompt and exit. Without it, yular reads prompts line by line until `/exit` or end of input |
| `--provider anthropic\|openai` | The provider to use |
| `--model ID` | The model to use. Defaults: `claude-opus-5-5` for Anthropic, `gpt-6.2-astra` for OpenAI with an API key, `gpt-6.2-sol` for OpenAI with a ChatGPT sign-in |
| `-y, --yes` | Allow tool calls without asking, except deny rules and protected paths |
| `-c, --continue` | Resume the most recently used session in the current directory |
| `-r, --resume ID` | Resume by a unique id prefix or suffix (at least four characters) |
| `--ephemeral` | Keep the session in memory only; cannot be combined with resume flags |
| `--max-steps N` | The most model calls one prompt may lead to (default 50) |
| `-C, --cwd DIR` | The directory to work in (default: the current directory) |
| `--json` | Print JSON Lines on standard output instead of text; see [JSON output for scripts](#json-output-for-scripts) |

The model's answer goes to standard output; progress lines, questions, the
token count and errors go to standard error. The exit code is 0 when the last
prompt was answered, and not 0 when it failed or yular could not start.

### Commands

| Command | Meaning |
|---|---|
| `yular login openai` | Sign in with ChatGPT to use your ChatGPT plan |
| `yular logout openai` | Sign out: revoke and remove the stored tokens |
| `yular logout openai --forget` | Also forget yular's registration with your account |
| `yular login anthropic` | Sign in with Claude Pro / Max through an unsanctioned route |
| `yular login anthropic --paste-code` | Use the console redirect and paste the authorization code without echo |
| `yular logout anthropic` | Remove yular's stored Claude tokens; server revocation is not available |
| `yular auth` | Show which credentials are set up, without showing any secret |
| `yular sessions [--all]` | List saved sessions in this directory, or all directories |

### Saved sessions

```sh
yular "investigate the failing test"
yular --continue "apply the fix"
yular sessions
yular --resume 12ab34cd "run the tests"
yular sessions --all
```

The list shows the last eight characters of each id, time since last use,
message count and title, newest first. `--all` includes other directories.
Sessions use a SQLite database, `sessions.db`, in yular's local data directory:
`~/.local/share/yular` on Linux (or `$XDG_DATA_HOME/yular`),
`~/Library/Application Support/yular` on macOS, and `%LOCALAPPDATA%\yular`
on Windows. Histories contain prompts, model responses and tool results; treat
the database as private. `--ephemeral` saves no session database.

Resuming uses the saved working directory, model and identical system prompt,
even if instruction files have since changed. An explicit `--model` changes
the saved model (and the selected provider); otherwise the saved provider must
be used. When another process has written to the session, the turn fails and
asks you to reopen it; histories are never merged. Every message write checks
the session revision, so a second process writing from an older history is
refused, including when it tries to replace pending input.

### Permissions and approval choices

Yular reads `permissions.toml` in its configuration directory (the same
directory as `credentials.json`) and `.yular/permissions.toml` under the
project root. The nearest ancestor with a `.git` entry is the root; without
one, the working directory is the root.

Rules are TOML `[[rule]]` tables. `effect` is `"allow"`, `"ask"` or `"deny"`;
`tool` is optional. A rule can have one target: `command` for an exact command,
`command_prefix` for a simple command prefix, or `path` for a glob relative
to the root (absolute and `~/` paths also work). For example:

```toml
[[rule]]
effect = "deny"
tool = "write"
path = "secrets/**"
```

A repository's own file can only restrict: its allow rules are ignored with a
warning. Invalid files stop startup rather than silently dropping a deny rule.
Protected configuration and data paths are denied for path-based tools, then
deny rules apply, then `--yes`, then ask rules, remembered/user allows, and
defaults. Reads inside the project are allowed by default except secret-looking
names such as `.env` and `*.key`. Other accesses ask.

At a question, `y` allows once; each numbered option shows exactly what will
be remembered and whether it lasts for the session or the project. `n` denies;
other text denies with that text as the reason. The old `a` answer no longer
allows anything. Project choices are saved under `grants/<project-hash>.toml`
in yular's data directory, outside the project. Session choices end when the
actor closes. If a choice cannot be saved, yular warns but still allows that
call. With non-terminal stdin, questions are denied and the model is told to
ask the user to rerun with `--yes`.

These rules are not a sandbox. An allowed command can read protected files,
use the network, execute build scripts or modify files; path rules do not
inspect shell command contents. Command-prefix denies do not cover alternate
spellings, compound commands, wrappers or aliases. File changes after a check,
hard links and Unicode-normalisation differences are also outside the engine's
guarantees. Read the [permission crate documentation](crates/yular-permissions/src/lib.rs)
for the decision order, matching details and limits.

### Project instructions

A new prompt contains the default instructions, then `AGENTS.md` in yular's
configuration directory, then one file for each directory from the project
root down to the working directory: `AGENTS.md` if present, otherwise
`CLAUDE.md`. User-level `CLAUDE.md` is not loaded. Paths label each file.
The CLI names loaded files and prints warnings once at startup.

Files are limited to 64 KiB each, with a truncation note, and the whole section
to 256 KiB. Invalid UTF-8 is skipped with a warning. Instructions are content;
they cannot change a permission decision. A resumed session reuses its stored
prompt and does not reread these files.

### Interrupting

Ctrl-C during a turn cancels it. A partial model response is discarded; tools
finish cancellation cleanup, and pending tool calls receive cancelled results.
The interactive prompt then accepts another message. A second Ctrl-C before
the turn ends waits up to one second for cleanup, then exits with code 130.
Ctrl-C at an idle prompt exits. A forced exit cannot guarantee that a running tool has finished cleanup. The CLI prints
usage after successful, failed and interrupted turns.

### JSON output for scripts

With `--json`, standard output carries one JSON object per line instead of
text, so other programs can drive yular. It works with a single prompt
(`yular --json "PROMPT"` or `yular --json -p PROMPT`) and without one, when
every line of standard input is one prompt. It cannot be combined with the
commands.

The first line describes the session: `type` is `"session"`, then
`protocol_version`, `session_id`, `provider`, `model`, `cwd`, `resumed`,
`message_count` and `warnings` (setup warnings, otherwise an empty list). It
is written once per run. Every following line is one event of the session
protocol, unchanged: `session_id`, `seq` (from 1, increasing by exactly 1) and
`event`, whose `type` is one of `turn_started`, `text_delta`,
`reasoning_delta`, `tool_call_requested`, `approval_requested`,
`approval_resolved`, `tool_call_started`, `tool_call_finished`,
`step_finished`, `turn_finished`, `turn_failed`, `turn_interrupted`,
`command_rejected` and `warning`. No event is left out. A turn ends with
`turn_finished`, `turn_failed` or `turn_interrupted`.

A run with two prompts on standard input, from the end-to-end tests (`cwd`
shortened):

```
{"type":"session","protocol_version":1,"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","provider":"anthropic","model":"claude-opus-5-5","cwd":"/home/me/project","resumed":false,"message_count":0,"warnings":[]}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":1,"event":{"type":"turn_started","turn":1}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"text_delta","text":"first answer"}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":3,"event":{"type":"step_finished","usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":4,"event":{"type":"turn_finished","turn":1,"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"steps":1}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":5,"event":{"type":"turn_started","turn":2}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":6,"event":{"type":"text_delta","text":"second answer"}}
...
```

The progress lines for people (tool calls, token counts, loaded instructions,
the banner and the `> ` prompt) are not printed; the events carry the same
facts. Standard error is used only for errors that no event carries, such as a
missing API key or an invalid permission file before the session opens. Exit
codes and Ctrl-C behave as with text output.

JSON output never asks a question, even when standard input is a terminal: a
call that needs approval is denied, and the model is told to ask for a rerun
with `--yes`. The `approval_requested`, `approval_resolved` and
`tool_call_finished` (with status `denied`) events show it. Allow calls with
`--yes` or with allow rules in the `permissions.toml` of yular's configuration
directory.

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

### Using a Claude subscription (unsanctioned)

`yular login anthropic` opens your browser for a separate Claude Pro / Max
sign-in. This route is **not sanctioned by Anthropic**. Anthropic's terms
restrict subscription sign-in to its own apps, so using it from yular may
break those terms and can get your account limited or suspended. Anthropic
can block the route at any time. Requests **may be billed as paid extra
usage instead of counting against your plan**; the reference implementations
report billing-shaped rejections even with valid subscriptions. A successful
sign-in does not establish how requests will be billed. **An Anthropic API
key is the supported route.**

```sh
yular login anthropic
yular auth
yular --provider anthropic "fix the bug"
yular logout anthropic
```

The browser returns to `http://localhost:54545/callback`, using another port
only if that port is busy. yular reserves both available loopback address
families. Use a browser on the same computer; a remote browser needs that
callback address forwarded. If there is no local browser or the callback is
not accepted, run `yular login anthropic --paste-code`. Open the printed URL
in a browser, then paste the returned `code#state` into yular. Terminal input
is hidden; the pasted value is never printed. This mode uses the console
redirect instead of a loopback listener. `login` and `logout` require a provider
argument.

- **Precedence and models.** `ANTHROPIC_API_KEY`, when set, wins over this
  sign-in; yular says so after login. The subscription default is
  `claude-opus-5-5`, following omp's default; your account must have access to
  the model. `ANTHROPIC_BASE_URL` applies only to the API-key route.
- **Storage and refresh.** Tokens are in `anthropic-subscription.json` in
  yular's own configuration directory, beside the ChatGPT credentials file.
  Writes are atomic, with owner-only file permissions on macOS/Linux and
  inherited directory permissions on Windows, just like ChatGPT sign-in.
  yular never reads, copies or modifies Claude Code's files or Keychain
  credentials. Expiring tokens refresh under a lock shared by processes;
  temporary renewal failures are retried on the next request. A rejected
  refresh token asks you to run `yular login anthropic` again; a fresh sign-in
  from another terminal recovers a running session.
- **Signing out.** Logout deletes yular's entire Claude credentials file;
  `--forget` has the same effect for this provider. Neither reference flow
  supplies a revocation endpoint, so yular does not claim server revocation.
- **Request compatibility.** The route adds the reference clients' headers
  and leading identity block and maps tool names only on the wire. yular's
  complete system prompt and `AGENTS.md` / `CLAUDE.md` instructions follow
  that block unchanged. The API-key route keeps its existing request shape.

**Not tried against the live service.** No Claude sign-in, refresh, model
request, usage query or billing check was attempted. Local mock tests cover
the browser round trip, storage, concurrent refresh, logout, request shape,
API-key precedence and error messages. These checks were run on macOS;
Linux and Windows execution remains unverified. Actual acceptance, model
eligibility and whether charges use plan limits or paid extra usage remain
unverified.

### Example session

```text
$ yular "fix the bug in math_utils.py"
I'll look at the file first.
* read math_utils.py
  done
Allow edit math_utils.py? [y]es / [1] Allow `edit` on this file for this session / [2] Allow `edit` on any file in this project for this session / [3] Always allow `edit` on any file in this project / [n]o: y
* edit math_utils.py
  done
Fixed: `add` now returns a + b.
tokens: 230 input, 300 cached, 62 output
```

This illustrates the event-driven line interface; text and counts depend on
the model response. The interface is in English only for now.

## Security notes

- Tool calls run with your user's permissions. Approval is not containment.
- Direct reads and writes of yular's configuration and data are protected by
  the permission engine. An allowed shell command can still access those
  files, including plain-text sign-in tokens and saved conversations.
- The `shell` child environment removes `ANTHROPIC_API_KEY` and
  `OPENAI_API_KEY` so commands such as `env` do not hand those variables to
  the model. Other inherited secrets and files are not isolated.
- Operating-system keychain storage and sandboxing remain planned.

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
- **Plays well with what you already have.** It reads `AGENTS.md` and
  `CLAUDE.md` project instructions; skill and hook compatibility is planned.

See the [roadmap](docs/ROADMAP.md) for the order things will be built in.

## Layout

| Crate | Role |
|---|---|
| `yular-protocol` | Event, command and message types shared by the core and its front ends |
| `yular-providers` | Model provider clients (HTTP + streaming) |
| `yular-tools` | Built-in tools: read, write, edit, shell (search is planned) |
| `yular-permissions` | Permission decisions and remembered grants (no sandbox) |
| `yular-store` | SQLite and in-memory session storage |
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

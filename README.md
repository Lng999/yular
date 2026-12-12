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
- **MCP servers:** the tools of the MCP servers listed in your own `mcp.toml`
  are offered next to the built-in ones, and every call asks first
  ([details and limits below](#mcp-servers)).
- **Interactive terminal interface:** typing plain `yular` in a terminal opens
  an inline interface with an input box, a status bar, slash commands, approval
  dialogs and a session picker, in English or Turkish
  ([details and verification status below](#the-interactive-interface)).
- **One-shot, line and script modes:** give a prompt as an argument to run one
  task and exit; pipe input to read one prompt per line; or add `--json` for
  machine-readable output.
- **Long sessions:** when the conversation grows too long for the model, its
  older part is replaced by a summary the model writes, automatically or with
  `/compact`, and the replaced messages stay in the database
  ([details and limits below](#long-sessions-and-compaction)).

The desktop app and sandbox remain for later stages in the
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
After that, typing `yular` in a terminal opens the
[interactive interface](#the-interactive-interface).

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

### The interactive interface

**When it opens.** Plain `yular` opens the interface when all of these hold:
no subcommand, no prompt (neither the argument nor `-p`), no `--json`, and both
standard input and standard output are terminals. Otherwise the line mode and
script mode work as before: `yular "…"`, `-p`, piped input and `--json` are
unchanged. It also opens without any stored credentials; sign in from inside
with `/login`.

**Layout.** The interface is inline: it does not use the alternate screen, so
finished output stays in the terminal's normal scrollback. A banner with the
mascot (a small horse head in a halter) and the version is printed at startup.
Below the output sit the input box and, while a turn runs, a status line with a
spinner, the elapsed time and an `esc to interrupt` hint. The bottom row is a
status bar: model, credential and directory (or `no session` and the directory)
on the left, and on the right `auto-approve` when `-y` is on, the language
code, the session's token counts and the last context size. On narrow
terminals the right side drops the context size, then the tokens, then the
language first.

The command-line options `--provider`, `--model`, `-y`, `--continue`,
`--resume`, `--ephemeral`, `-C` and `--max-steps` apply to the interface's
first session as well.

**Slash commands.** Typing `/` opens a menu of matching commands; unknown
commands are reported, while text that starts with a path such as
`/usr/bin/env` is sent as an ordinary message. Commands that replace the
session are refused while a turn runs (press Esc first) or while a sign-in or
other operation is in progress.

| Command | Alias | What it does |
|---|---|---|
| `/help` | | Show the commands and keys |
| `/login [anthropic\|openai]` | | Sign in to a provider; without a name, a picker asks |
| `/logout [anthropic\|openai] [--forget]` | | Sign out of a provider |
| `/status` | | Show the session and sign-in status |
| `/mcp` | | Show the MCP servers: each with its tools, or why it did not start |
| `/model [id]` | | Show or change the model |
| `/provider <anthropic\|openai> [model]` | | Switch the session to another provider |
| `/resume [id]` | `/sessions` | Resume a saved session; without an id, a picker (press `a` to switch between this directory and all directories) |
| `/compact` | | Summarize the older part of the conversation to free up context ([details](#long-sessions-and-compaction)) |
| `/new` | `/clear` | Start a new session |
| `/language [en\|tr]` | `/lang` | Change the interface language |
| `/exit` | `/quit` | Exit yular |

`/model` and `/provider` close the running session and reopen the same session
with the new model or provider, so its history is kept. There is no model
catalog: type the model id yourself. Inside the interface, `/login anthropic`
uses the browser route only; for the paste-code route run
`yular login anthropic --paste-code` outside the interface.

**Keys.**

| Key | What it does |
|---|---|
| Enter | Send the message. While a turn runs, the message is queued and sent when the turn ends |
| Shift+Enter, Alt+Enter, Ctrl+J, or `\` then Enter | New line |
| ↑ / ↓ | Move between lines of a multi-line input; on the top or bottom line, browse earlier messages. With the slash menu open, choose a command |
| Tab | Complete the selected slash command |
| Esc | Interrupt the running turn or cancel a `/compact`; close the slash menu; cancel a sign-in or sign-out in progress; go back from a picker or the reason box |
| Ctrl+C | Clear the input if it has text; otherwise interrupt the running turn or cancel a sign-in. On an empty idle prompt, press it twice within two seconds to exit |
| Ctrl+D | Exit when the input is empty; otherwise delete the character under the cursor |
| Ctrl+L | Clear and redraw the screen |
| ← → , Home, End, Backspace, Delete | Move and delete |
| Ctrl+A / Ctrl+E | Start / end of the line |
| Ctrl+U / Ctrl+K | Delete to the start / end of the line |
| Ctrl+W | Delete the word before the cursor |
| Ctrl+← / Ctrl+→ or Alt+B / Alt+F | Move by word |

The usual Ctrl+B, Ctrl+F, Ctrl+P, Ctrl+N and Ctrl+H also work. If a turn fails or
is interrupted, messages that were still queued return to the input box.

**Approval dialog.** When a tool call needs approval, the dialog replaces the
input box and shows what is asked, a preview or diff, and these choices:
**Yes** (once), one or more **Yes, and remember** choices that show what is
remembered and whether for this session or this project, **No**, and **No, and
tell yular what to do instead**, which opens a box for your reason (Enter sends
it, Esc goes back). Keys: ↑ ↓ or Tab to choose, Enter to confirm, `y` for yes,
`n` for no, a digit to pick that numbered choice, Esc to deny. Ctrl+C interrupts
the turn.

**Language.** The interface's own text is English or Turkish and starts in
English. `/language tr` (or `/lang tr`; without an argument a picker opens)
switches at once and saves the choice as `language = "en"` or `language = "tr"`
in `settings.toml` in yular's configuration directory, the same directory as
`credentials.json`. Line mode, `--help` and error texts that come from the
providers or the core stay in English.

**What is verified.** The interface's logic and its painter are covered by
unit tests and by a test-only virtual terminal. It has not yet been used by
hand in real terminals (Windows Terminal, Warp, or the macOS and Linux
terminals), and it has not yet been run through the interface against a live
model. Known limits: the Windows console delivers a paste as individual
keystrokes, so a fast burst of keys is handled with a heuristic; when the window
width changes, refresh the screen with Ctrl+L; in terminals that draw characters
such as `│ ─ • …` at double width (some CJK locales), the bottom area can shift.

### Options

| Option | Meaning |
|---|---|
| `PROMPT` or `-p, --prompt PROMPT` | Run this one prompt and exit. Without it, yular opens the [interactive interface](#the-interactive-interface) in a terminal, or reads prompts line by line when input is piped |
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
| `yular mcp` | Start the MCP servers in `mcp.toml`, list each with its tools or why it did not start, and stop them; exits with 1 if one did not start |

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

### MCP servers

yular can offer the model the tools of [MCP](https://modelcontextprotocol.io)
(Model Context Protocol) servers next to its own. The servers are listed in
`mcp.toml` in yular's configuration directory, the same directory as
`credentials.json` and `permissions.toml` (`%APPDATA%\yular` on Windows,
`~/.config/yular` on Linux, `~/Library/Application Support/yular` on macOS).
Without that file nothing changes. For example:

```toml
[servers.everything]
command = "npx"                     # the program; looked up on PATH (.cmd too on Windows)
args = ["-y", "@modelcontextprotocol/server-everything"]
env = { API_TOKEN = "..." }         # optional: added to the server's environment
cwd = "tools"                       # optional: relative to the working directory
enabled = true                      # optional: false keeps it configured but off
startup_timeout_secs = 120          # optional, default 30
tool_timeout_secs = 120             # optional, default 120
```

Only `command` is required. Server names may contain ASCII letters, digits,
`_` and `-`. A file that is not valid TOML is one warning and no server starts;
an unknown key is a warning; an entry with a mistake (no `command`, a value of
the wrong type) is skipped with a warning. None of this stops yular.

**When they run.** The enabled servers start together when yular starts,
before the first session opens; yular prints `Starting MCP servers: ...` on
standard error while it waits (not with `--json`). They run as long as yular
does: `/model`, `/provider`, `/resume` and `/new` keep the same servers, and the
servers are not reread or restarted while yular runs. On exit they are stopped
with every process they started, within a few seconds. `yular login`,
`logout`, `auth` and `sessions` start no server. A server that cannot be started
or does not finish its handshake in time costs only a warning: a progress line
in line mode, an entry in the `warnings` of the `--json` session header, and a
notice in the interactive interface. The session runs without its tools.

A server started through `npx` may first have to be downloaded, which can take
more than a minute on the first run. Give such a server a longer
`startup_timeout_secs` (say 120); the default 30 seconds covers the handshake
and the tool list together.

**Tool names.** The tool `echo` of the server `everything` is offered to the
model as `everything__echo` (server name, two underscores, tool name).
Characters other than ASCII letters, digits, `_` and `-` become `_`; a name
longer than 59 characters, or one that would clash with another, is shortened
and given a fixed 8-digit suffix, the same in every run. `/mcp` and `yular mcp`
show the exact names.

**Approval.** yular cannot tell what an MCP tool will do, so every call asks,
showing the server, the tool and its arguments (`everything: echo
{"message":"hi"}`). There is no "remember" choice for these calls. To allow a
tool for good, add an allow rule naming it to the `permissions.toml` of yular's
configuration directory:

```toml
[[rule]]
effect = "allow"
tool = "everything__echo"
```

A rule without `command`, `command_prefix` or `path` matches every call of its
tool. `-y` allows MCP calls too. As with every tool, allow rules in a
project's `.yular/permissions.toml` are ignored, while its deny and ask rules
apply (`effect = "deny"` with `tool = "everything__echo"` refuses that tool in
that project).

**Only your own configuration.** MCP servers are read only from the
`mcp.toml` in your configuration directory, never from the project. A
repository that could name a server would make yular run a program of its
choosing on the machine of everyone who opens it, before any question is
asked. Starting a server runs its command with your permissions; configure
only programs you trust. A server inherits yular's environment except
`ANTHROPIC_API_KEY` and `OPENAI_API_KEY`, which are removed as for `shell`
commands; give it what it needs with `env`.

**Untrusted output.** A server's tool descriptions, annotations and results
come from a program yular does not control, and reach the model as they are.
Treat them like any other content the model reads: they can try to steer the
model. Hints such as `readOnlyHint` never change a permission decision. Only
text is passed on; images, audio and binary resources are replaced by a short
note, and results longer than 30,000 characters are shortened in the middle.

**Protocol revisions.** yular speaks the MCP revisions that begin with the
`initialize` handshake: `2025-11-25`, `2025-06-18`, `2025-03-26` and
`2024-11-05`, over stdio only. The `2026-07-28` revision, which drops the
handshake, is not supported: such a server fails to start with its error in the
warning. yular uses only the servers' tools (no resources, prompts, sampling or
roots), reads the tool list once at startup and ignores later changes to it.

**Checking.** `yular mcp` starts the configured servers, prints each with the
server's own name and version and its tools (or why it did not start), stops
them and exits with 1 if any server did not start. Without `mcp.toml` it says
where the file is expected. In the interactive interface, `/mcp` shows the same
for the running servers.

**What is verified.** Tests cover the configuration file, a server that cannot
start and a configuration that cannot be used (end to end, with the real
binary), and an in-memory server whose tool is offered to the model, asked
about, called and answered, also after the session is reopened with another
model. By hand, on Windows, `yular mcp` started
`@modelcontextprotocol/server-everything` through `npx`, listed its 16 tools and
stopped it. No MCP tool has been called by a live model yet, and Linux and
macOS were not tried by hand.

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
Ctrl-C at an idle prompt exits. (This describes line mode; in the
[interactive interface](#the-interactive-interface), Ctrl+C and Esc interrupt a
turn, and Ctrl+C at an empty idle prompt must be pressed twice.) A forced exit cannot guarantee that a running tool has finished cleanup. The CLI prints
usage after successful, failed and interrupted turns.

### Temporary errors

When a model call fails for a reason that usually passes on its own (a rate
limit with HTTP 429; an overloaded or temporarily unavailable provider with
HTTP 500, 502, 503, 504 or 529; a broken connection or a network timeout),
yular waits and makes the same call again, up to 5 attempts in all. The waits double from
about one second (1, 2, 4 and 8 seconds, plus up to a tenth more so that
clients do not all come back at once; never more than 30 seconds). When the
provider says how long to wait (`retry-after`), that wait is used instead; if
it asks for more than 60 seconds, yular does not wait and the turn fails with
the requested delay in its message. Every wait is announced: line mode prints
`retrying in 2s (attempt 3 of 5): <error>` on standard error, the interactive
interface counts down in its status line and leaves a dim note in the
transcript, and `--json` emits a `retrying` event. Ctrl-C (or Esc in the
interactive interface) during a wait interrupts the turn as usual. Retries are
part of one model call and do not count against `--max-steps`.

Only a call that failed before any of its text or reasoning was shown is
retried. If a connection breaks in the middle of an answer, the turn fails as
before and the partial answer is discarded, because text already on the
screen cannot be taken back. Rejected credentials (401, 403), an invalid
request (400, 404, 413, 422) and a response yular cannot read are never
retried. A conversation too long for the model's context window is not retried
either; [compaction](#long-sessions-and-compaction) handles it instead. When
every attempt fails, the turn fails with the last error and says how many
attempts were made.

### Long sessions and compaction

Every model call sends the whole conversation, so a long session eventually
fills the model's context window, and the provider refuses it as too long;
every later call would be refused the same way. yular keeps such a session
going by *compacting* it: the older part of the conversation is replaced by a
summary that the same model writes, and the most recent messages are kept
word for word.

**When it happens.**

- **By hand:** `/compact` in the interactive interface, whenever no turn is
  running. It is not a turn: a status line says `Compacting the
  conversation…`, Esc cancels it and leaves the conversation as it was, and
  messages typed meanwhile are queued and sent after it.
- **Automatically:** when the input of the last model call, as the provider
  counted it (cached tokens included), was more than 150,000 tokens, before
  the next model call: at the start of a turn or between two of its steps.
- **To recover:** when the provider reports that a request does not fit in the
  context window, yular compacts once and makes the same call again. If it
  still does not fit, or compacting fails, the turn fails with an error that
  says to run `/compact` or start over with `/new`. The session is not stuck:
  `/compact` then summarizes further, the recent messages too if they are
  what does not fit.

Line mode prints a progress line when compacting starts and when it ends
(`compacted: 124 → 9 messages (tokens: …)`), the interface shows a status line
and a dim note, and `--json` emits the events described in
[JSON output for scripts](#json-output-for-scripts). Line mode has no
`/compact`; for that, open the session in the interface with
`yular --continue`.

**What is kept and what is summarized.** The kept part is about the last
20,000 tokens of the conversation, cut where no tool call is separated from its
result; it is sent exactly as before, reasoning and provider data included.
The summary is asked to keep the user's goal and explicit instructions and
preferences, the decisions made and why, the files read and changed and what
changed, the commands run and their important results, the errors met, and the
unfinished work and the next step. It comes first, in a message that tells the
model it is a summary of the earlier conversation. The summary call sends the
older part as plain text, without tools. If that is more than about 100,000
tokens, long tool outputs are shortened first, then the oldest messages are
left out; if the provider still finds the request too long, it is halved and
sent again. The summary's tokens count towards the session's total (as
`/status` shows), but not towards any turn.

**Nothing is deleted.** The replaced messages move to an archive in the same
session database (the `archived_messages` table), in the same write that saves
the compacted conversation. A resumed session opens with the compacted
conversation. There is no command to read the archive yet.

**Limits.**

- A summary is lossy: what it leaves out is gone from the model's view, though
  not from the database.
- Sizes are estimates: yular has no tokenizer and counts about four bytes per
  token for the kept part and the summary request. Only the 150,000 threshold
  is compared with the provider's own count.
- The threshold is fixed, because yular does not know each model's context
  window. 150,000 suits the common 200,000-token windows, with room for the
  32,000-token answer yular allows; models with larger windows are compacted
  earlier than they need to be, and for smaller windows the recovery steps in
  when the provider refuses a request. There is no option yet to change the
  threshold or turn automatic compaction off.
- If an automatic compaction does not bring the input below the threshold (for
  example because the system prompt and tool descriptions alone are that
  large), it is not repeated in the same turn.
- Tested against mock providers only. The "too long" errors yular recognizes
  are Anthropic's `prompt is too long` (and the older `exceed context limit`)
  and stop reason `model_context_window_exceeded`, and OpenAI's
  `context_length_exceeded` error code; none was triggered against the live
  services.

### JSON output for scripts

With `--json`, standard output carries one JSON object per line instead of
text, so other programs can drive yular. It works with a single prompt
(`yular --json "PROMPT"` or `yular --json -p PROMPT`) and without one, when
every line of standard input is one prompt. It cannot be combined with the
commands.

The first line describes the session: `type` is `"session"`, then
`protocol_version` (now `3`), `session_id`, `provider`, `model`, `cwd`,
`resumed`, `message_count` and `warnings` (setup warnings, including MCP
servers that did not start; otherwise an empty list). It is written once per run. Every following line is one event of the
session protocol, unchanged: `session_id`, `seq` (from 1, increasing by
exactly 1) and `event`, whose `type` is one of `turn_started`, `text_delta`,
`reasoning_delta`, `tool_call_requested`, `approval_requested`,
`approval_resolved`, `tool_call_started`, `tool_call_finished`, `retrying`,
`step_finished`, `turn_finished`, `turn_failed`, `turn_interrupted`,
`compaction_started`, `compaction_finished`, `compaction_failed`,
`compaction_interrupted`, `command_rejected` and `warning`. No event is left
out. A turn ends with `turn_finished`, `turn_failed` or `turn_interrupted`;
`retrying` and the compaction events never end one.

Version 2 of the protocol added `retrying`, sent before each wait described in
[Temporary errors](#temporary-errors): `attempt` is the attempt that just
failed (from 1), `max_attempts` the most the call gets, `delay_ms` the wait
before the next one and `error` why it failed, in the same shape as the error
of `turn_failed`:

```
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"retrying","attempt":1,"max_attempts":5,"delay_ms":1042,"error":{"kind":{"type":"overloaded"},"message":"provider overloaded: Overloaded","retry_after_ms":null}}}
```

Version 3 added the events of [compaction](#long-sessions-and-compaction).
`compaction_started` (with `trigger` and the current number of `messages`) is
followed by exactly one of `compaction_finished` (`trigger`,
`messages_before`, `messages_after`, and the `usage` of the summary call),
`compaction_failed` (`trigger`, `error`, `usage`; the conversation is
unchanged) or `compaction_interrupted` (`trigger`). `trigger` is
`{"type":"manual"}`, `{"type":"automatic"}` or `{"type":"recovery"}`. An
automatic or recovery compaction happens inside a turn, between its
`turn_started` and its ending; a manual one is not a turn. A turn that fails
because the conversation does not fit has the error kind
`{"type":"context_overflow"}`. The protocol's `compact` command starts a
manual compaction; line mode never sends it. A turn that recovered, from the
end-to-end tests:

```
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"compaction_started","trigger":{"type":"recovery"},"messages":3}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":3,"event":{"type":"compaction_finished","trigger":{"type":"recovery"},"messages_before":3,"messages_after":1,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
```

A run with two prompts on standard input, from the end-to-end tests (`cwd`
shortened):

```
{"type":"session","protocol_version":3,"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","provider":"anthropic","model":"claude-opus-5-5","cwd":"/home/me/project","resumed":false,"message_count":0,"warnings":[]}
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
the model response. Line-mode output is in English.

## Security notes

- Tool calls run with your user's permissions. Approval is not containment.
- Direct reads and writes of yular's configuration and data are protected by
  the permission engine. An allowed shell command can still access those
  files, including plain-text sign-in tokens and saved conversations.
- The `shell` child environment removes `ANTHROPIC_API_KEY` and
  `OPENAI_API_KEY` so commands such as `env` do not hand those variables to
  the model. Other inherited secrets and files are not isolated.
- MCP servers run as programs with your permissions, started from your own
  `mcp.toml` only; their tool descriptions and results are untrusted content
  for the model ([MCP servers](#mcp-servers)).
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
| `yular-mcp` | The MCP client: runs MCP servers over stdio and offers their tools as yular tools |
| `yular-store` | SQLite and in-memory session storage |
| `yular-core` | The agent loop, session state, context management |
| `yular-tui` | The inline interactive terminal interface (input box, slash commands, approval dialogs, session picker, English and Turkish); the CLI starts it |
| `yular-cli` | The `yular` binary: starts the interface in a terminal, and keeps the line mode and `--json` for prompts, pipes and scripts |

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.

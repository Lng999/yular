# Roadmap

**English** · [Türkçe](ROADMAP.tr.md)

The plan is a sequence of stages. Each one ends with a concrete check, and the
rule throughout is that yular gets used for its own development as early as
possible: if a stage's result is not good enough to work with, the next stage
does not start.

The first public release, v0.1, covers stages 0 to 5.

## Where things stand

- **Stage 0 is done.** The workspace builds, and CI checks formatting, lints
  and tests on macOS, Linux and Windows.
- **Stage 1 is done.** Both provider clients, the agent loop, the four tools
  and the line-based command line exist. End-to-end tests run the real binary
  against local mock servers that imitate both APIs: it reads a file, fixes a
  bug in it, runs a shell command and answers, on all three platforms. On
  2026-11-30 it ran against a live model for the first time, on macOS, signed
  in with a ChatGPT plan: in a real three-step task it read a file, found the
  bug, fixed it with `edit`, ran the test with `shell` and reported. That meets
  the stage's check ("it can find and fix a given bug in a small repository").
  Still not verified live: the Anthropic API, the OpenAI API-key path, and any
  live run on Linux or Windows; those are covered only by tests against mock
  servers.
- **Claude subscription sign-in is implemented as an unsanctioned option.**
  `yular login anthropic` uses yular's own OAuth login and credentials, with
  refresh, logout, API-key precedence and local mock coverage. Anthropic's
  terms restrict subscription sign-in to its own apps; using this route may
  break those terms and can get the account limited or suspended. Anthropic
  can block it at any time, and requests may incur paid extra usage. API keys
  remain the supported route. No Claude sign-in or request was tried live;
  actual acceptance and billing remain unverified. Tests ran on macOS;
  Linux/Windows execution remains unverified. See the [README](../README.md#using-a-claude-subscription-unsanctioned).
- **Stage 2 is implemented.** The CLI speaks the serializable command/event
  protocol to a session actor. History and turn summaries are saved to SQLite;
  a closed session resumes with the identical prompt. Permission rules,
  remembered grants, cooperative interruption and project instructions are
  wired into the core. Tests run the core without any UI and check resume
  across CLI processes using local mock providers. This change was verified on
  macOS; Linux/Windows CI and live runs of the new session path remain
  unverified. Windows console Ctrl-C behavior needs a real console check.
  There is no sandbox, event replay, input queue or context compaction.
- **Stage 3 is implemented (as of 2026-12-12).** Plain `yular` in a terminal
  opens an inline interface (`crates/yular-tui`): streamed output, approval
  dialogs, diff previews, a session picker, slash commands, queued input and
  English and Turkish text. The scriptable non-interactive mode (`--json`)
  already existed. The interface's logic and painter are tested with unit tests
  and a test-only virtual terminal. It has not been used by hand in a real
  terminal (Windows Terminal, Warp, macOS or Linux terminals), and no live model
  has been run through it, so the stage's check ("good enough for daily work")
  is still open. See the [README](../README.md#the-interactive-interface) for
  the known limits.
- **Stage 4 has started (as of 2026-12-12).** Done so far: Anthropic prompt
  cache breakpoints on both request paths (a cache hit has not been confirmed
  against the live service); connect (30 s) and idle (5 min) timeouts in every
  model client; retries with interruptible exponential backoff when a model
  call fails for a temporary reason (rate limit, overload, network, temporary
  5xx) before any of its output was shown, announced by a new `retrying`
  protocol event (protocol version 2; tested against mock servers only); an
  MCP client (`crates/yular-mcp`): the servers listed in the user's own
  `mcp.toml` (never a project file) start once with yular, their tools are
  offered next to the built-in ones, every call asks for approval unless a
  user allow rule names the tool, and `/mcp` and `yular mcp` report on them.
  Its limits: stdio servers only, tools only (no resources, prompts or
  sampling), the revisions with the `initialize` handshake up to `2025-11-25`
  (not `2026-07-28`), and a tool list read once at startup. It is tested
  against in-memory and failing servers and was run by hand with `yular mcp`
  on Windows; no live model has called an MCP tool yet. Context compaction:
  the older part of a long conversation is replaced by a summary the same
  model writes, while the most recent messages are kept word for word and the
  replaced ones are archived in the session database (format version 3). It
  happens with `/compact`, automatically before a model call once the last
  call's input passed 150,000 tokens, and as a recovery when the provider
  reports that a request does not fit, after which the same call is made once
  more; a session whose context overflows is no longer stuck. New `compact`
  command and compaction events (protocol version 3); tested against mock
  providers only, and the providers' "too long" errors have not been seen
  live. In progress: panic isolation and a total size limit for the
  `read` tool. Not done: a live cost display, background processes and
  sandboxing.

| Stage | What gets built | Done when | Status |
|---|---|---|---|
| **0. Groundwork** | Repository, licenses, workspace skeleton, CI on three platforms | The workspace builds and tests pass on macOS, Linux and Windows | Done |
| **1. Smallest working loop** | Streaming provider clients, the agent loop, four tools (read, write, edit, shell), plain terminal output | It can find and fix a given bug in a small repository | Done (live check on macOS with a ChatGPT plan) |
| **2. Core architecture** | The core/front-end protocol, session storage, the permission system, interrupting a running agent, project instruction files | A closed session resumes where it stopped; the core is tested without any interface | Implemented (macOS tests; Linux/Windows verification pending) |
| **3. Terminal interface** | Streaming output, permission dialogs, diff view, session list, a scriptable non-interactive mode | It is good enough for daily work | Implemented (manual verification in a real terminal pending) |
| **4. Robustness** | Context compaction, prompt caching, live cost display, error recovery, background processes, sandboxing, MCP client | A session of several hours neither crashes nor loses its thread | In progress |
| **5. First public release (v0.1)** | Documentation, release builds, one-command install | Someone new can install and use it with one command | Not started |
| **6. Desktop app** | A Tauri shell with the core embedded: chat, diff viewer, session tabs | The same session opens consistently from both interfaces | Not started |
| **7. Multiple models and sub-agents** | More providers, fallback chains, sub-agents in separate worktrees, a model routing table, budgets, running the core on another machine | A strong model plans, a cheaper one executes, and the cost breakdown is visible | Not started |
| **8. Beyond the basics** | Timeline with undo and forking, persistent memory, notifications and remote approval, remote machines as targets, skills and hooks, a built-in evaluation set | Added one at a time, in that order | Not started |

## Using stage 2

The CLI saves sessions by default. Use `yular --continue` for the most recent
session in the current directory, `yular --resume ID` for a unique prefix or
suffix, and `yular sessions [--all]` to list them. `--ephemeral` keeps history
only in memory. Ctrl-C interrupts a turn; a second Ctrl-C exits immediately.

Approval questions offer `y`, `n` and numbered remember choices for the session
or project. User rules live in the configuration directory's `permissions.toml`;
repository restrictions live in `.yular/permissions.toml`. Repository rules
cannot grant permissions. For example, `[[rule]]` with `effect = "deny"`,
`tool = "write"` and `path = "secrets/**"` refuses writes under that path.
Grants live in the data directory, outside the project. These checks do not
contain allowed commands or inspect their path accesses; the
[permission crate documentation](../crates/yular-permissions/src/lib.rs) lists
the matching rules and remaining gaps. The shell child environment removes
`ANTHROPIC_API_KEY` and `OPENAI_API_KEY`.

New sessions load the user's `AGENTS.md` and each project's `AGENTS.md` (or
`CLAUDE.md` fallback) from root to working directory, within byte limits.
Resumed sessions retain the original stored prompt. See the
[README](../README.md) for locations, examples and interruption details.

## Design commitments

- **The core knows no interface.** It emits events and accepts commands; every
  front end is a client of the same protocol.
- **Sub-agents always name their model.** Nothing silently inherits the most
  expensive one.
- **Supported authentication remains the default.** API keys are the supported
  Anthropic route, and ChatGPT sign-in follows OpenAI's documented flow for
  third-party apps. The optional Claude subscription route is an explicit,
  unsanctioned exception with account, availability and billing risks explained
  in the CLI and both README versions.
- **No telemetry.**

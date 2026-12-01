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
- **Stage 2 has not started.**

| Stage | What gets built | Done when | Status |
|---|---|---|---|
| **0. Groundwork** | Repository, licenses, workspace skeleton, CI on three platforms | The workspace builds and tests pass on macOS, Linux and Windows | Done |
| **1. Smallest working loop** | Streaming provider clients, the agent loop, four tools (read, write, edit, shell), plain terminal output | It can find and fix a given bug in a small repository | Done (live check on macOS with a ChatGPT plan) |
| **2. Core architecture** | The core/front-end protocol, session storage, the permission system, interrupting a running agent, project instruction files | A closed session resumes where it stopped; the core is tested without any interface | Not started |
| **3. Terminal interface** | Streaming output, permission dialogs, diff view, session list, a scriptable non-interactive mode | It is good enough for daily work | Not started |
| **4. Robustness** | Context compaction, prompt caching, live cost display, error recovery, background processes, sandboxing, MCP client | A session of several hours neither crashes nor loses its thread | Not started |
| **5. First public release (v0.1)** | Documentation, release builds, one-command install | Someone new can install and use it with one command | Not started |
| **6. Desktop app** | A Tauri shell with the core embedded: chat, diff viewer, session tabs | The same session opens consistently from both interfaces | Not started |
| **7. Multiple models and sub-agents** | More providers, fallback chains, sub-agents in separate worktrees, a model routing table, budgets, running the core on another machine | A strong model plans, a cheaper one executes, and the cost breakdown is visible | Not started |
| **8. Beyond the basics** | Timeline with undo and forking, persistent memory, notifications and remote approval, remote machines as targets, skills and hooks, a built-in evaluation set | Added one at a time, in that order | Not started |

## Design commitments

- **The core knows no interface.** It emits events and accepts commands; every
  front end is a client of the same protocol.
- **Sub-agents always name their model.** Nothing silently inherits the most
  expensive one.
- **Authentication uses only flows a provider officially supports.** API keys
  always work; account sign-in is added only where the provider permits it for
  third-party tools.
- **No telemetry.**

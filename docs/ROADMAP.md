# Roadmap

**English** · [Türkçe](ROADMAP.tr.md)

The plan is a sequence of stages. Each one ends with a concrete check, and the
rule throughout is that yular gets used for its own development as early as
possible: if a stage's result is not good enough to work with, the next stage
does not start.

The first public release, v0.1, covers stages 0 to 5.

| Stage | What gets built | Done when |
|---|---|---|
| **0. Groundwork** | Repository, licenses, workspace skeleton, CI on three platforms | The workspace builds and tests pass on macOS, Linux and Windows |
| **1. Smallest working loop** | Streaming provider clients, the agent loop, four tools (read, write, edit, shell), plain terminal output | It can find and fix a given bug in a small repository |
| **2. Core architecture** | The core/front-end protocol, session storage, the permission system, interrupting a running agent, project instruction files | A closed session resumes where it stopped; the core is tested without any interface |
| **3. Terminal interface** | Streaming output, permission dialogs, diff view, session list, a scriptable non-interactive mode | It is good enough for daily work |
| **4. Robustness** | Context compaction, prompt caching, live cost display, error recovery, background processes, sandboxing, MCP client | A session of several hours neither crashes nor loses its thread |
| **5. First public release (v0.1)** | Documentation, release builds, one-command install | Someone new can install and use it with one command |
| **6. Desktop app** | A Tauri shell with the core embedded: chat, diff viewer, session tabs | The same session opens consistently from both interfaces |
| **7. Multiple models and sub-agents** | More providers, fallback chains, sub-agents in separate worktrees, a model routing table, budgets, running the core on another machine | A strong model plans, a cheaper one executes, and the cost breakdown is visible |
| **8. Beyond the basics** | Timeline with undo and forking, persistent memory, notifications and remote approval, remote machines as targets, skills and hooks, a built-in evaluation set | Added one at a time, in that order |

## Design commitments

- **The core knows no interface.** It emits events and accepts commands; every
  front end is a client of the same protocol.
- **Sub-agents always name their model.** Nothing silently inherits the most
  expensive one.
- **Authentication uses only flows a provider officially supports.** API keys
  always work; account sign-in is added only where the provider permits it for
  third-party tools.
- **No telemetry.**

//! The interface as a state machine: input and events in, effects and
//! frames out.
//!
//! [`App`] holds everything the interface shows and decides everything it
//! does, but it never touches the terminal, the clock, the network or a
//! session. It is fed what happened (keys, protocol events, the results of
//! host calls, the time) and answers with [`Effect`]s, the work it wants
//! done, and with [`Frame`]s, what the screen should show. That keeps all of
//! its behaviour testable as plain function calls.
//!
//! # The run loop's contract
//!
//! The run loop (the "driver") owns the terminal, the [`Host`], the
//! [`SessionHandle`] and its event subscription. It follows these rules:
//!
//! **Starting.** Split the [`Startup`] with [`Startup::into_parts`]: keep the
//! handle (if any) and subscribe to it, and build the app with
//! [`App::new`]`(view, Instant::now())`. Render once.
//!
//! **The clock.** Before handing the app anything, call
//! [`App::tick`]`(Instant::now())`. The app never reads the clock itself;
//! elapsed times, the spinner and the "press Ctrl+C again" window all come
//! from the last tick.
//!
//! **Feeding it.** Deliver, in the order they happen:
//! - terminal input with [`App::input`];
//! - every [`EventEnvelope`] of the current session's subscription with
//!   [`App::event`] (the app ignores envelopes of any other session, so a
//!   late event from a closed session is harmless);
//! - if the subscription ends without the driver having closed the session,
//!   [`App::session_closed`];
//! - the results of host calls with the method named under each effect
//!   below.
//!
//! Each of these returns effects; carry them out in order.
//!
//! **Effects.**
//! - [`Effect::Send`]: `handle.send(command)`. If there is no handle or the
//!   send fails, call [`App::session_closed`].
//! - [`Effect::Open`] `{ request, close_current }`: if `close_current`, first
//!   stop forwarding the current session's events, send `Command::Shutdown`,
//!   await `handle.closed()` and drop the handle and its subscription. The
//!   wait is bounded (a tool call that ignores being stopped would otherwise
//!   hold the interface forever); a session that has not closed by then is
//!   left to finish on its own, and until it has, opening that same saved
//!   session again fails with an error instead (two running sessions would
//!   both write to it). Then run `host.open(request)`. On `Ok(opened)`,
//!   split it with [`Opened::into_parts`], keep and subscribe to the new
//!   handle, and give the view to [`App::open_finished`]`(Ok(view))`; on
//!   `Err(e)`, call [`App::open_finished`]`(Err(e))`. The app asks for at
//!   most one open at a time.
//! - [`Effect::ListSessions`] `{ all }`: `host.sessions(all)`, then
//!   [`App::sessions_listed`]`(result, now_ms)` with the wall-clock time in
//!   milliseconds since the Unix epoch (for "5m ago").
//! - [`Effect::Login`]`(provider)`: create an unbounded channel, run
//!   `host.login(provider, sender)`; pass every line received on the channel
//!   to [`App::host_progress`] as it arrives, and the final result to
//!   [`App::login_finished`]. Deliver all progress lines that arrived before
//!   the result first.
//! - [`Effect::Logout`] `{ provider, forget }`: the same with `host.logout`
//!   and [`App::logout_finished`].
//! - [`Effect::CancelHost`]: drop the running login, logout or session-list
//!   future at once, and never deliver its result or further progress. (The
//!   app has already said it was cancelled.)
//! - [`Effect::AuthStatus`]: `host.auth_status()`, then
//!   [`App::auth_status_received`].
//! - [`Effect::SaveLanguage`]`(language)`: `host.save_language(language)`,
//!   then [`App::language_saved`]. The app has already switched language.
//! - [`Effect::McpStatus`]: `host.mcp_status()`, then
//!   [`App::mcp_status_received`].
//! - [`Effect::ClearScreen`]: clear the screen and the scrollback if the
//!   terminal allows it, then redraw the live area (Ctrl+L).
//! - [`Effect::Exit`]: render one last frame (it holds the "resume with"
//!   line, for a session that is saved), then shut the session down
//!   (`Command::Shutdown`, await `closed()` for a bounded time, as above),
//!   restore the terminal and return.
//!
//! At most one of open, list, login and logout runs at a time; the app does
//! not ask for another until the first has been answered or cancelled. Auth
//! status, language saves and the MCP report may overlap with them. Host calls must run
//! concurrently with input handling (as tasks or in a `select!`), so Esc can
//! cancel a sign-in that waits for the browser.
//!
//! **Drawing.** After handling a batch of input, events or results, call
//! [`App::render`]`(width, height)` with the terminal's size and paint the
//! frame: print `commit` above the live area once (it is drained: the next
//! frame will not repeat it), then redraw `live` and place the cursor. A
//! zero width or height gives an empty frame and keeps the commit lines for
//! later.
//!
//! **Timers.** [`App::next_tick`] says when the app next needs a tick and a
//! redraw even if nothing else happens: about every 100 ms while a turn or a
//! host call runs (the spinner and the elapsed time), once when the "press
//! Ctrl+C again to exit" hint expires, and `None` when idle (sleep until
//! input). Ask it again after every update.
//!
//! [`Host`]: crate::host::Host
//! [`SessionHandle`]: yular_core::SessionHandle
//! [`Startup`]: crate::host::Startup
//! [`Startup::into_parts`]: crate::host::Startup::into_parts
//! [`Opened::into_parts`]: crate::host::Opened::into_parts
//!
//! # Choices this module makes
//!
//! - Input sent while a turn runs is queued here (the core refuses input
//!   during a turn), shown under the status line, and sent one message per
//!   turn as turns finish. If a turn fails or is interrupted, the queue is
//!   put back into the input box, ahead of anything typed since, so nothing
//!   is sent that the user did not see go through.
//! - Commands that replace the session (`/model`, `/provider`, `/resume`,
//!   `/new`, `/login`, `/logout`) are refused while a turn runs, with a hint
//!   to press Esc first; they are also refused while another host call runs.
//! - `/compact` sends `Command::Compact` and is treated like a turn while it
//!   runs (input is queued, Esc cancels it, the commands above are refused),
//!   but it is no turn: it ends with the compaction's own ending event, and
//!   does not count as one. Compactions inside a turn (automatic, or to
//!   recover from a conversation that no longer fits) show the same status
//!   line and closing note within that turn.
//! - Replacing the session always closes the current one first; if opening
//!   the new one fails, there is no session, and the old one's id is shown
//!   for `/resume`.
//! - A reply is printed into the scrollback block by block as it streams: a
//!   block is final once a blank line outside a code fence follows it. Only
//!   the unfinished last block stays in the live area.

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use yular_protocol::{
    AccessInfo, ApprovalDecision, ApprovalRequest, Command, CompactionTrigger, ErrorKind, Event,
    EventEnvelope, GrantScope, SessionId, StopReason, ToolCall, Usage,
};

use crate::editor::Editor;
use crate::frame::Frame;
use crate::host::{
    AuthProvider, HostError, HostErrorKind, McpServerState, McpStatus, OpenRequest, OpenTarget,
    SessionSummary, SessionView, StartupView,
};
use crate::i18n::{Language, Text};
use crate::input::{Input, Key, KeyCode};
use crate::slash::{self, CommandSpec, SlashCommand, SlashError};
use crate::style::{Line, Style, truncate};
use crate::view::transcript::{self, Banner, Entry, Tone, ToolEntry};
use crate::view::{self, ACCENT, BOLD, MUTED, WARNING};

/// How long after a first Ctrl+C a second one exits.
pub const EXIT_WINDOW: Duration = Duration::from_secs(2);
/// The most messages of a resumed session printed when it opens.
pub const HISTORY_SHOWN: usize = 20;
/// The most rows the input box grows to before it scrolls.
const MAX_INPUT_ROWS: usize = 10;
/// Rows of the slash menu.
const MENU_ROWS: usize = 6;
/// Rows of a picker's list.
const PICKER_ROWS: usize = 8;
/// Rows of a diff or preview inside the approval dialog.
const DIALOG_PREVIEW_ROWS: usize = 12;

/// Work the app wants done; see the module documentation for how the driver
/// carries out each one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send this command to the open session.
    Send(Command),
    /// Open a session, closing the current one first if `close_current`.
    Open {
        /// What to open.
        request: OpenRequest,
        /// Shut the current session down (and await it) before opening.
        close_current: bool,
    },
    /// List the saved sessions: this directory's, or with `all` every one.
    ListSessions {
        /// Every directory, not only the current one.
        all: bool,
    },
    /// Sign in to a provider, reporting progress.
    Login(AuthProvider),
    /// Sign out of a provider, reporting progress.
    Logout {
        /// Which provider.
        provider: AuthProvider,
        /// Also forget what the provider keeps.
        forget: bool,
    },
    /// Fetch the sign-in report.
    AuthStatus,
    /// Save the interface language.
    SaveLanguage(Language),
    /// Fetch the report on the MCP servers.
    McpStatus,
    /// Drop the running login, logout or session listing.
    CancelHost,
    /// Clear the screen and redraw.
    ClearScreen,
    /// Leave the interface.
    Exit,
}

/// The open session, as shown.
#[derive(Debug, Clone)]
struct Session {
    id: SessionId,
    provider: String,
    model: String,
    credential: String,
    cwd: String,
    message_count: u64,
    resumable: bool,
}

impl Session {
    fn short_id(&self) -> &str {
        short_id(&self.id)
    }
}

/// The last eight characters of a session id: random, so unique in practice,
/// and accepted by `--resume` and `/resume`.
fn short_id(id: &SessionId) -> &str {
    let id = id.as_str();
    let mut start = id.len().saturating_sub(8);
    while !id.is_char_boundary(start) {
        start += 1;
    }
    &id[start..]
}

/// What a running turn is doing, for the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Thinking,
    Working,
    /// A model call failed for a temporary reason; the core makes it again
    /// at `until`. Once that time has passed the next attempt is under way,
    /// which reads as thinking until its first delta arrives.
    Retrying {
        until: Instant,
        /// The attempt that comes next, counting from 1.
        attempt: u32,
        max_attempts: u32,
    },
    /// The core is replacing the older part of the conversation with a
    /// summary.
    Compacting,
}

/// A turn that was started and has not ended, or a compaction asked for
/// with `/compact`: both keep the session busy in the same way (input is
/// queued, Esc stops them, the session cannot be replaced meanwhile).
#[derive(Debug, Clone)]
struct Turn {
    started: Instant,
    /// `TurnStarted` (or `CompactionStarted`) arrived; until then a
    /// rejection means it never began.
    confirmed: bool,
    phase: Phase,
    output_tokens: u64,
    interrupting: bool,
    /// This is a compaction asked for with `/compact`, not a turn: it ends
    /// with the compaction's own ending event.
    compaction: bool,
}

impl Turn {
    fn new(now: Instant, confirmed: bool, phase: Phase, compaction: bool) -> Turn {
        Turn {
            started: now,
            confirmed,
            phase,
            output_tokens: 0,
            interrupting: false,
            compaction,
        }
    }
}

/// Why a session is being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    New,
    Resume,
    Reopen,
}

/// A host call that must finish before the next one starts.
#[derive(Debug, Clone)]
enum Blocking {
    Open { previous: Option<SessionId> },
    Sessions { all: bool },
    Login(AuthProvider),
    Logout(AuthProvider),
}

/// What a picker chooses.
#[derive(Debug, Clone)]
enum PickerKind {
    Login,
    Logout {
        forget: bool,
    },
    Language,
    Sessions {
        list: Vec<SessionSummary>,
        all: bool,
        now_ms: i64,
    },
}

#[derive(Debug, Clone)]
struct Picker {
    kind: PickerKind,
    selected: usize,
}

/// One answer the approval dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Allow,
    Remember(usize),
    Deny,
    DenyWithReason,
}

#[derive(Debug, Clone)]
struct Approval {
    request: ApprovalRequest,
    selected: usize,
    /// The reason being typed, after "No, and tell yular what to do".
    reason: Option<Editor>,
}

impl Approval {
    fn choices(&self) -> Vec<Choice> {
        let mut choices = vec![Choice::Allow];
        choices.extend((0..self.request.options.len()).map(Choice::Remember));
        choices.push(Choice::Deny);
        choices.push(Choice::DenyWithReason);
        choices
    }
}

/// What replaces the input box.
#[derive(Debug, Clone)]
enum Overlay {
    None,
    Approval(Box<Approval>),
    Picker(Picker),
}

/// The reply being streamed: its text, and how much of it is already
/// printed for good.
///
/// Splitting depends only on the text, never on how it arrived, so the
/// pieces are the same however the deltas were cut.
#[derive(Debug, Clone, Default)]
struct Reply {
    text: String,
    /// Bytes already taken as finished pieces.
    done: usize,
    /// Bytes of whole lines already looked at.
    scanned: usize,
    /// The open code fence at `scanned`: its character and length.
    fence: Option<(char, usize)>,
    /// Pieces taken so far; the first carries the bullet.
    pieces: usize,
}

impl Reply {
    /// Takes the blocks that are finished: everything up to a blank line
    /// outside a code fence.
    fn take_finished(&mut self) -> Vec<Entry> {
        let mut out = Vec::new();
        while let Some(newline) = self.text[self.scanned..].find('\n') {
            let start = self.scanned;
            let end = start + newline;
            self.scanned = end + 1;
            let line = &self.text[start..end];
            let trimmed = line.trim_start();
            match self.fence {
                Some((mark, length)) => {
                    let run = trimmed.chars().take_while(|c| *c == mark).count();
                    if run >= length && trimmed[run * mark.len_utf8()..].trim().is_empty() {
                        self.fence = None;
                    }
                }
                None => {
                    if let Some(fence) = fence_start(trimmed) {
                        self.fence = Some(fence);
                    } else if line.trim().is_empty() {
                        let piece = self.text[self.done..start].to_owned();
                        self.done = self.scanned;
                        if !piece.trim().is_empty() {
                            out.push(self.piece(piece));
                        }
                    }
                }
            }
        }
        out
    }

    /// Takes everything left, finished or not, and starts over.
    fn finish(&mut self) -> Vec<Entry> {
        let mut out = self.take_finished();
        let rest = self.text[self.done..].to_owned();
        if !rest.trim().is_empty() {
            out.push(self.piece(rest));
        }
        *self = Reply::default();
        out
    }

    fn piece(&mut self, text: String) -> Entry {
        let first = self.pieces == 0;
        self.pieces += 1;
        Entry::Reply { text, first }
    }

    /// The unfinished part, shown live.
    fn tail(&self) -> &str {
        &self.text[self.done..]
    }
}

/// The fence a line opens, if it opens one: three or more backticks or
/// tildes.
fn fence_start(trimmed: &str) -> Option<(char, usize)> {
    let mark = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = trimmed.chars().take_while(|c| *c == mark).count();
    (run >= 3).then_some((mark, run))
}

/// The interface's state; see the module documentation.
pub struct App {
    version: String,
    language: Language,
    /// The working directory at startup, shown when there is no session.
    cwd: String,
    allow_all: bool,
    /// The time of the last tick.
    now: Instant,
    /// When the app was made; the spinner counts from here.
    epoch: Instant,
    session: Option<Session>,
    /// Without a session: whether signing in is the way to get one, because
    /// the last attempt to open one found no credentials. Otherwise (no
    /// session matched, the session closed by itself) the hints do not send
    /// the user to `/login`.
    sign_in_needed: bool,
    editor: Editor,
    /// The width the editor was last laid out at, for moving up and down.
    editor_width: usize,
    overlay: Overlay,
    menu_selected: usize,
    /// The input for which Esc closed the slash menu; typing reopens it.
    menu_closed_for: Option<String>,
    turn: Option<Turn>,
    queue: Vec<String>,
    reply: Reply,
    /// Tool calls announced and not yet finished, in order.
    calls: Vec<ToolCall>,
    /// Ids of calls running now.
    running: Vec<String>,
    blocking: Option<Blocking>,
    /// The session's token counts in this run.
    usage: Usage,
    /// The last step's whole context: every input token and the output.
    context: Option<u64>,
    /// Turns finished in this run of the session.
    turns: u64,
    /// When Ctrl+C was pressed on an empty, idle input.
    exit_armed: Option<Instant>,
    /// Recorded and not yet printed.
    entries: Vec<Entry>,
    /// Something has been printed, so the next block needs a blank line.
    printed: bool,
    exiting: bool,
    effects: Vec<Effect>,
}

impl App {
    /// The app at startup, at time `now`. The banner, startup notices and,
    /// for a resumed session, its history are printed by the first frame.
    pub fn new(startup: StartupView, now: Instant) -> App {
        let mut app = App {
            version: startup.version,
            language: startup.language,
            cwd: startup.cwd,
            allow_all: startup.allow_all,
            now,
            epoch: now,
            session: None,
            sign_in_needed: false,
            editor: Editor::new(),
            editor_width: 0,
            overlay: Overlay::None,
            menu_selected: 0,
            menu_closed_for: None,
            turn: None,
            queue: Vec::new(),
            reply: Reply::default(),
            calls: Vec::new(),
            running: Vec::new(),
            blocking: None,
            usage: Usage::default(),
            context: None,
            turns: 0,
            exit_armed: None,
            entries: Vec::new(),
            printed: false,
            exiting: false,
            effects: Vec::new(),
        };
        let session = startup
            .initial
            .as_ref()
            .ok()
            .map(|view| format!("{} · {}", view.model, view.credential));
        let cwd = match &startup.initial {
            Ok(view) => view.cwd.clone(),
            Err(_) => app.cwd.clone(),
        };
        app.sign_in_needed = startup
            .initial
            .as_ref()
            .is_err_and(|error| error.kind == HostErrorKind::SignInNeeded);
        app.entries.push(Entry::Banner(Banner {
            version: app.version.clone(),
            session,
            cwd,
            sign_in_needed: app.sign_in_needed,
        }));
        for notice in startup.notices {
            app.note_text(notice, Tone::Warning);
        }
        match startup.initial {
            Ok(view) => {
                let announce = view.resumed;
                app.adopt(view, None, announce);
            }
            Err(error) => {
                app.note_text(
                    app.language
                        .fill(Text::ErrorLine, &[("message", &error.message)]),
                    Tone::Danger,
                );
                if error.kind == HostErrorKind::SignInNeeded {
                    app.note(Text::StartHint, Tone::Muted);
                }
            }
        }
        app
    }

    // --- Accessors -------------------------------------------------------------

    /// The interface language now.
    pub fn language(&self) -> Language {
        self.language
    }

    /// The open session's id, if there is one.
    pub fn session_id(&self) -> Option<&SessionId> {
        self.session.as_ref().map(|session| &session.id)
    }

    /// Whether a turn is running.
    pub fn is_busy(&self) -> bool {
        self.turn.is_some()
    }

    /// Whether the app has asked to exit.
    pub fn is_exiting(&self) -> bool {
        self.exiting
    }

    /// The inputs sent so far, oldest first, for saving between runs.
    pub fn input_history(&self) -> &[String] {
        self.editor.history()
    }

    /// Replaces the input history, for example with one loaded from disk.
    pub fn set_input_history(&mut self, entries: Vec<String>) {
        self.editor.set_history(entries);
    }

    // --- Time ------------------------------------------------------------------

    /// Sets the clock. Call before every other method, with the current time.
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
        if self
            .exit_armed
            .is_some_and(|armed| now.saturating_duration_since(armed) >= EXIT_WINDOW)
        {
            self.exit_armed = None;
        }
    }

    /// How long until the app needs a tick and a redraw with nothing else
    /// happening, or `None` if it can wait for input.
    pub fn next_tick(&self) -> Option<Duration> {
        if self.turn.is_some() || self.blocking.is_some() || !self.running.is_empty() {
            return Some(view::SPINNER_STEP);
        }
        self.exit_armed
            .map(|armed| (armed + EXIT_WINDOW).saturating_duration_since(self.now))
    }

    // --- Input -----------------------------------------------------------------

    /// Handles what came from the terminal.
    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        if !self.exiting {
            match input {
                Input::Key(key) => self.key(key),
                Input::Paste(text) => self.paste(&text),
                Input::Resize { .. } => {}
            }
        }
        self.take_effects()
    }

    fn paste(&mut self, text: &str) {
        match &mut self.overlay {
            Overlay::None => self.edit_main(|editor| editor.insert_str(text)),
            Overlay::Approval(approval) => {
                if let Some(reason) = &mut approval.reason {
                    reason.insert_str(text);
                }
            }
            Overlay::Picker(_) => {}
        }
    }

    fn key(&mut self, key: Key) {
        let armed = self.exit_armed.take();
        if is_ctrl(key, 'c') {
            self.ctrl_c(armed);
            return;
        }
        if is_ctrl(key, 'l') {
            self.effects.push(Effect::ClearScreen);
            return;
        }
        match self.overlay {
            Overlay::Approval(_) => self.approval_key(key),
            Overlay::Picker(_) => self.picker_key(key),
            Overlay::None => self.main_key(key),
        }
    }

    fn ctrl_c(&mut self, armed: Option<Instant>) {
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::Approval(_) => {
                self.interrupt();
                return;
            }
            Overlay::Picker(_) => return,
            Overlay::None => {}
        }
        if !self.editor.is_empty() {
            self.edit_main(Editor::clear);
        } else if self.turn.is_some() {
            self.interrupt();
        } else if self.cancellable() {
            self.cancel_host();
        } else if armed.is_some_and(|at| self.now.saturating_duration_since(at) < EXIT_WINDOW) {
            self.exit();
        } else {
            self.exit_armed = Some(self.now);
        }
    }

    fn main_key(&mut self, key: Key) {
        let menu = self.menu();
        match key.code {
            KeyCode::Esc => {
                if menu.is_some() {
                    self.menu_closed_for = Some(self.editor.text().to_owned());
                } else if self.turn.is_some() {
                    self.interrupt();
                } else if self.cancellable() {
                    self.cancel_host();
                }
            }
            KeyCode::Enter if key.shift || key.alt => self.edit_main(Editor::newline),
            KeyCode::Char('j') if key.ctrl => self.edit_main(Editor::newline),
            KeyCode::Char('d') if key.ctrl && self.editor.is_empty() => self.exit(),
            KeyCode::Enter => {
                let before = &self.editor.text()[..self.editor.cursor()];
                if before.ends_with('\\') {
                    self.edit_main(|editor| {
                        editor.backspace();
                        editor.newline();
                    });
                    return;
                }
                if let Some(spec) = menu.and_then(|m| m.get(self.menu_selected).copied()) {
                    let typed = slash::command_word(self.editor.text()).unwrap_or_default();
                    if !spec.is_named(typed) {
                        self.editor.set_text(&format!("/{}", spec.name));
                    }
                }
                self.submit();
            }
            KeyCode::Tab => {
                if let Some(spec) = menu.and_then(|m| m.get(self.menu_selected).copied()) {
                    let completed = if spec.args.is_empty() {
                        format!("/{}", spec.name)
                    } else {
                        format!("/{} ", spec.name)
                    };
                    self.edit_main(|editor| editor.set_text(&completed));
                }
            }
            KeyCode::Up | KeyCode::Down if menu.is_some() => {
                let count = menu.map_or(0, |m| m.len());
                if count > 0 {
                    self.menu_selected = if key.code == KeyCode::Up {
                        (self.menu_selected + count - 1) % count
                    } else {
                        (self.menu_selected + 1) % count
                    };
                }
            }
            _ => {
                let width = self.editor_width;
                self.edit_main(|editor| {
                    edit(editor, key, width);
                });
            }
        }
    }

    /// Changes the main editor, resetting the slash menu if the text changed.
    fn edit_main(&mut self, change: impl FnOnce(&mut Editor)) {
        let before = self.editor.text().to_owned();
        change(&mut self.editor);
        if self.editor.text() != before {
            self.menu_selected = 0;
            self.menu_closed_for = None;
        }
    }

    /// The slash menu's matches, if the menu is open: the input is a command
    /// word being typed and Esc has not closed the menu for it.
    fn menu(&self) -> Option<Vec<&'static CommandSpec>> {
        let text = self.editor.text();
        if !matches!(self.overlay, Overlay::None)
            || text.contains(char::is_whitespace)
            || self.menu_closed_for.as_deref() == Some(text)
        {
            return None;
        }
        let word = slash::command_word(text)?;
        Some(slash::matching(word))
    }

    fn submit(&mut self) {
        let text = self.editor.text().to_owned();
        if text.trim().is_empty() {
            return;
        }
        match slash::parse(&text) {
            Some(parsed) => {
                self.editor.submit();
                self.reset_menu();
                self.entries.push(Entry::User(text.trim().to_owned()));
                match parsed {
                    Ok(command) => self.run(command),
                    Err(error) => self.slash_error(error),
                }
            }
            None => self.prompt(text),
        }
    }

    fn reset_menu(&mut self) {
        self.menu_selected = 0;
        self.menu_closed_for = None;
    }

    fn prompt(&mut self, text: String) {
        if self.session.is_none() {
            let key = if self.blocking.is_some() {
                Text::BusyHost
            } else if self.sign_in_needed {
                Text::NoSessionPrompt
            } else {
                Text::NoSessionPromptOther
            };
            self.note(key, Tone::Warning);
            return;
        }
        self.editor.submit();
        self.reset_menu();
        if self.turn.is_some() {
            self.queue.push(text);
        } else {
            self.send_prompt(text);
        }
    }

    fn send_prompt(&mut self, text: String) {
        self.entries
            .push(Entry::User(text.trim_end_matches('\n').to_owned()));
        self.effects.push(Effect::Send(Command::SendInput { text }));
        self.turn = Some(Turn::new(self.now, false, Phase::Thinking, false));
    }

    /// `/compact`: asks the session to summarise the older part of the
    /// conversation. Until it ends, the app is busy as during a turn.
    fn compact(&mut self) {
        if self.can_switch(true) {
            self.effects.push(Effect::Send(Command::Compact));
            self.turn = Some(Turn::new(self.now, false, Phase::Compacting, true));
        }
    }

    fn interrupt(&mut self) {
        if let Some(turn) = &mut self.turn {
            if !turn.interrupting {
                turn.interrupting = true;
                self.effects.push(Effect::Send(Command::Interrupt));
            }
        }
    }

    fn cancellable(&self) -> bool {
        matches!(
            self.blocking,
            Some(Blocking::Login(_) | Blocking::Logout(_) | Blocking::Sessions { .. })
        )
    }

    fn cancel_host(&mut self) {
        match self.blocking.take() {
            Some(Blocking::Login(_)) => self.note(Text::SignInCancelled, Tone::Muted),
            Some(Blocking::Logout(_)) => self.note(Text::SignOutCancelled, Tone::Muted),
            _ => {}
        }
        self.effects.push(Effect::CancelHost);
    }

    fn exit(&mut self) {
        // A session kept only in memory is gone once yular exits.
        if let Some(session) = self.session.as_ref().filter(|session| session.resumable) {
            let text = self
                .language
                .fill(Text::ResumeHint, &[("id", session.short_id())]);
            self.note_text(text, Tone::Muted);
        }
        self.exiting = true;
        self.effects.push(Effect::Exit);
    }

    // --- Slash commands ---------------------------------------------------------

    fn slash_error(&mut self, error: SlashError) {
        let text = match error {
            SlashError::Unknown(name) => {
                self.language.fill(Text::UnknownCommand, &[("name", &name)])
            }
            SlashError::BadArgument { command, argument } => {
                let first = self.language.fill(
                    Text::BadArgument,
                    &[("name", command.name), ("argument", &argument)],
                );
                let usage = self
                    .language
                    .fill(Text::Usage, &[("usage", &command.usage())]);
                format!("{first} {usage}")
            }
            SlashError::MissingArgument(command) => {
                let first = self
                    .language
                    .fill(Text::MissingArgument, &[("name", command.name)]);
                let usage = self
                    .language
                    .fill(Text::Usage, &[("usage", &command.usage())]);
                format!("{first} {usage}")
            }
        };
        self.note_text(text, Tone::Danger);
    }

    fn run(&mut self, command: SlashCommand) {
        match command {
            SlashCommand::Help => self.entries.push(Entry::Help),
            SlashCommand::Exit => self.exit(),
            SlashCommand::Status => self.status(),
            SlashCommand::Mcp => self.effects.push(Effect::McpStatus),
            SlashCommand::Compact => self.compact(),
            SlashCommand::Language(None) => {
                let selected = Language::ALL
                    .iter()
                    .position(|language| *language == self.language)
                    .unwrap_or(0);
                self.open_picker(PickerKind::Language, selected);
            }
            SlashCommand::Language(Some(language)) => self.set_language(language),
            SlashCommand::Model(None) => match &self.session {
                Some(session) => {
                    let text = self
                        .language
                        .fill(Text::ModelCurrent, &[("model", &session.model)]);
                    self.note_text(text, Tone::Muted);
                }
                None => self.note(Text::StartHint, Tone::Warning),
            },
            SlashCommand::Model(Some(model)) => {
                if self.can_switch(true) {
                    self.reopen(None, Some(model));
                }
            }
            SlashCommand::Provider { provider, model } => {
                if self.can_switch(true) {
                    self.reopen(Some(provider), model);
                }
            }
            SlashCommand::Resume(None) => {
                if self.can_switch(false) {
                    self.list_sessions(false);
                }
            }
            SlashCommand::Resume(Some(id)) => {
                if self.can_switch(false) {
                    self.resume(id);
                }
            }
            SlashCommand::New => {
                if self.can_switch(false) {
                    let provider = self.current_provider();
                    self.open(OpenTarget::New, provider, None, Purpose::New);
                }
            }
            SlashCommand::Login(provider) => {
                if self.can_switch(false) {
                    match provider {
                        Some(provider) => self.login(provider),
                        None => self.open_picker(PickerKind::Login, 0),
                    }
                }
            }
            SlashCommand::Logout { provider, forget } => {
                if self.can_switch(false) {
                    match provider {
                        Some(provider) => self.logout(provider, forget),
                        None => self.open_picker(PickerKind::Logout { forget }, 0),
                    }
                }
            }
        }
    }

    /// Whether a command that replaces the session may run now; says why
    /// not if it may not.
    fn can_switch(&mut self, needs_session: bool) -> bool {
        let refusal = if let Some(turn) = &self.turn {
            Some(if turn.compaction {
                Text::BusyCompacting
            } else {
                Text::BusyTurn
            })
        } else if self.blocking.is_some() {
            Some(Text::BusyHost)
        } else if needs_session && self.session.is_none() {
            Some(Text::StartHint)
        } else {
            None
        };
        match refusal {
            Some(key) => {
                self.note(key, Tone::Warning);
                false
            }
            None => true,
        }
    }

    fn current_provider(&self) -> Option<AuthProvider> {
        self.session
            .as_ref()
            .and_then(|session| AuthProvider::parse(&session.provider))
    }

    fn status(&mut self) {
        let language = self.language;
        let mut lines = vec![language.fill(Text::StatusVersion, &[("version", &self.version)])];
        match &self.session {
            Some(session) => {
                let key = if session.resumable {
                    Text::StatusSession
                } else {
                    Text::StatusSessionUnsaved
                };
                lines.push(language.fill(key, &[("id", session.id.as_str())]));
                lines.push(language.fill(Text::StatusModel, &[("model", &session.model)]));
                lines.push(language.fill(Text::StatusProvider, &[("provider", &session.provider)]));
                lines.push(language.fill(
                    Text::StatusCredential,
                    &[("credential", &session.credential)],
                ));
                lines.push(language.fill(Text::StatusDirectory, &[("cwd", &session.cwd)]));
                lines.push(language.fill(
                    Text::StatusMessages,
                    &[
                        ("count", &session.message_count.to_string()),
                        ("turns", &self.turns.to_string()),
                    ],
                ));
            }
            None => {
                lines.push(language.text(Text::StatusNoSession).to_owned());
                lines.push(language.fill(Text::StatusDirectory, &[("cwd", &self.cwd)]));
            }
        }
        lines.push(language.fill(
            Text::StatusTokens,
            &[
                ("input", &view::tokens(total_input(&self.usage))),
                ("output", &view::tokens(self.usage.output_tokens)),
                ("context", &view::tokens(self.context.unwrap_or(0))),
            ],
        ));
        lines.push(
            language
                .text(if self.allow_all {
                    Text::StatusAutoApproveOn
                } else {
                    Text::StatusAutoApproveOff
                })
                .to_owned(),
        );
        lines.push(language.fill(
            Text::StatusLanguage,
            &[("language", self.language.native_name())],
        ));
        for line in lines {
            self.note_text(line, Tone::Muted);
        }
        self.effects.push(Effect::AuthStatus);
    }

    fn set_language(&mut self, language: Language) {
        self.language = language;
        let text = language.fill(
            Text::LanguageChanged,
            &[("language", language.native_name())],
        );
        self.note_text(text, Tone::Success);
        self.effects.push(Effect::SaveLanguage(language));
    }

    fn open_picker(&mut self, kind: PickerKind, selected: usize) {
        self.overlay = Overlay::Picker(Picker { kind, selected });
    }

    fn list_sessions(&mut self, all: bool) {
        self.blocking = Some(Blocking::Sessions { all });
        self.effects.push(Effect::ListSessions { all });
    }

    fn resume(&mut self, id: String) {
        let open = self
            .session
            .as_ref()
            .is_some_and(|session| session.id.as_str() == id || session.short_id() == id);
        if open {
            self.note(Text::SessionAlreadyOpen, Tone::Muted);
        } else {
            self.open(OpenTarget::Resume(id), None, None, Purpose::Resume);
        }
    }

    fn reopen(&mut self, provider: Option<AuthProvider>, model: Option<String>) {
        if let Some(id) = self.session.as_ref().map(|session| session.id.clone()) {
            self.open(OpenTarget::Current(id), provider, model, Purpose::Reopen);
        }
    }

    /// Asks for a session to be opened, closing the current one.
    fn open(
        &mut self,
        target: OpenTarget,
        provider: Option<AuthProvider>,
        model: Option<String>,
        purpose: Purpose,
    ) {
        let previous = self.session.take().map(|session| session.id);
        let close_current = previous.is_some();
        if purpose != Purpose::Reopen && close_current {
            self.entries.push(Entry::Divider);
        }
        self.blocking = Some(Blocking::Open { previous });
        self.effects.push(Effect::Open {
            request: OpenRequest {
                target,
                provider,
                model,
            },
            close_current,
        });
    }

    fn login(&mut self, provider: AuthProvider) {
        self.blocking = Some(Blocking::Login(provider));
        self.effects.push(Effect::Login(provider));
    }

    fn logout(&mut self, provider: AuthProvider, forget: bool) {
        self.blocking = Some(Blocking::Logout(provider));
        self.effects.push(Effect::Logout { provider, forget });
    }

    // --- Dialogs ---------------------------------------------------------------

    fn picker_key(&mut self, key: Key) {
        let Overlay::Picker(picker) = &mut self.overlay else {
            return;
        };
        let count = picker_items(&picker.kind, self.language).len();
        match key.code {
            KeyCode::Esc => self.overlay = Overlay::None,
            KeyCode::Up if count > 0 => picker.selected = (picker.selected + count - 1) % count,
            KeyCode::Down if count > 0 => picker.selected = (picker.selected + 1) % count,
            KeyCode::Enter => {
                let selected = picker.selected;
                self.pick(selected);
            }
            KeyCode::Char('a') if !key.ctrl && !key.alt => {
                if let PickerKind::Sessions { all, .. } = picker.kind {
                    self.overlay = Overlay::None;
                    self.list_sessions(!all);
                }
            }
            KeyCode::Char(digit @ '1'..='9') if !key.ctrl && !key.alt => {
                let index = digit as usize - '1' as usize;
                if index < count {
                    self.pick(index);
                }
            }
            _ => {}
        }
    }

    fn pick(&mut self, index: usize) {
        let Overlay::Picker(picker) = std::mem::replace(&mut self.overlay, Overlay::None) else {
            return;
        };
        match picker.kind {
            PickerKind::Login => {
                if let Some(provider) = AuthProvider::ALL.get(index) {
                    self.login(*provider);
                }
            }
            PickerKind::Logout { forget } => {
                if let Some(provider) = AuthProvider::ALL.get(index) {
                    self.logout(*provider, forget);
                }
            }
            PickerKind::Language => {
                if let Some(language) = Language::ALL.get(index) {
                    self.set_language(*language);
                }
            }
            PickerKind::Sessions { list, .. } => {
                if let Some(summary) = list.get(index) {
                    self.resume(summary.id.to_string());
                }
            }
        }
    }

    fn approval_key(&mut self, key: Key) {
        let width = self.editor_width;
        let Overlay::Approval(approval) = &mut self.overlay else {
            return;
        };
        if let Some(reason) = &mut approval.reason {
            match key.code {
                KeyCode::Esc => approval.reason = None,
                KeyCode::Enter if key.shift || key.alt => reason.newline(),
                KeyCode::Char('j') if key.ctrl => reason.newline(),
                KeyCode::Enter => {
                    let text = reason.text().trim().to_owned();
                    let reason = (!text.is_empty()).then_some(text);
                    self.decide(ApprovalDecision::Deny { reason });
                }
                _ => {
                    edit(reason, key, width);
                }
            }
            return;
        }
        let choices = approval.choices();
        let count = choices.len();
        let plain = !key.ctrl && !key.alt;
        let chosen = match key.code {
            KeyCode::Up => {
                approval.selected = (approval.selected + count - 1) % count;
                None
            }
            KeyCode::Down | KeyCode::Tab => {
                approval.selected = (approval.selected + 1) % count;
                None
            }
            KeyCode::Enter => choices.get(approval.selected).copied(),
            KeyCode::Esc => Some(Choice::Deny),
            KeyCode::Char('y' | 'Y') if plain => Some(Choice::Allow),
            KeyCode::Char('n' | 'N') if plain => Some(Choice::Deny),
            KeyCode::Char(digit @ '1'..='9') if plain => {
                choices.get(digit as usize - '1' as usize).copied()
            }
            _ => None,
        };
        match chosen {
            Some(Choice::Allow) => self.decide(ApprovalDecision::Allow),
            Some(Choice::Remember(index)) => {
                let option_id = approval.request.options[index].id.clone();
                self.decide(ApprovalDecision::AllowAndRemember { option_id });
            }
            Some(Choice::Deny) => self.decide(ApprovalDecision::Deny { reason: None }),
            Some(Choice::DenyWithReason) => {
                approval.selected = count - 1;
                approval.reason = Some(Editor::new());
            }
            None => {}
        }
    }

    fn decide(&mut self, decision: ApprovalDecision) {
        let Overlay::Approval(approval) = std::mem::replace(&mut self.overlay, Overlay::None)
        else {
            return;
        };
        let language = self.language;
        let (text, tone) = match &decision {
            ApprovalDecision::Allow => {
                (language.text(Text::TraceAllowed).to_owned(), Tone::Success)
            }
            ApprovalDecision::AllowAndRemember { option_id } => {
                let label = approval
                    .request
                    .options
                    .iter()
                    .find(|option| &option.id == option_id)
                    .map_or(option_id.as_str(), |option| option.label.as_str());
                (
                    language.fill(Text::TraceRemembered, &[("label", label)]),
                    Tone::Success,
                )
            }
            ApprovalDecision::Deny { reason: None } => {
                (language.text(Text::TraceDenied).to_owned(), Tone::Warning)
            }
            ApprovalDecision::Deny {
                reason: Some(reason),
            } => (
                language.fill(Text::TraceDeniedReason, &[("reason", reason)]),
                Tone::Warning,
            ),
        };
        let summary = format!("{} — {text}", approval.request.summary);
        self.note_text(summary, tone);
        self.effects.push(Effect::Send(Command::ResolveApproval {
            request_id: approval.request.request_id,
            decision,
        }));
    }

    // --- Protocol events ------------------------------------------------------------

    /// Handles an event of the open session. Events of any other session are
    /// ignored.
    pub fn event(&mut self, envelope: EventEnvelope) -> Vec<Effect> {
        let current = self
            .session
            .as_ref()
            .is_some_and(|session| session.id == envelope.session_id);
        if current && !self.exiting {
            self.handle_event(envelope.event);
        }
        self.take_effects()
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::TurnStarted { .. } => match &mut self.turn {
                Some(turn) => turn.confirmed = true,
                None => {
                    self.turn = Some(Turn::new(self.now, true, Phase::Thinking, false));
                }
            },
            Event::CompactionStarted { trigger, .. } => {
                self.flush_reply();
                match &mut self.turn {
                    Some(turn) => {
                        turn.phase = Phase::Compacting;
                        if turn.compaction {
                            turn.confirmed = true;
                        }
                    }
                    // Asked for by another front end of the same session.
                    None => {
                        self.turn = Some(Turn::new(self.now, true, Phase::Compacting, true));
                    }
                }
                // A compaction the user did not ask for says why it happens.
                match trigger {
                    CompactionTrigger::Manual => {}
                    CompactionTrigger::Automatic => {
                        self.note(Text::CompactingAutomatic, Tone::Muted);
                    }
                    CompactionTrigger::Recovery => {
                        self.note(Text::CompactingRecovery, Tone::Muted);
                    }
                }
            }
            Event::CompactionFinished {
                messages_before,
                messages_after,
                usage,
                ..
            } => {
                self.usage.add(&usage);
                // The last step measured the history before it was replaced.
                self.context = None;
                let text = self.language.fill(
                    Text::Compacted,
                    &[
                        ("before", &messages_before.to_string()),
                        ("after", &messages_after.to_string()),
                    ],
                );
                self.note_text(text, Tone::Muted);
                self.end_compaction(true);
            }
            Event::CompactionFailed { error, usage, .. } => {
                self.usage.add(&usage);
                let text = self.language.fill(
                    Text::CompactionFailed,
                    &[("message", error.message.lines().next().unwrap_or(""))],
                );
                self.note_text(text, Tone::Danger);
                self.end_compaction(false);
            }
            Event::CompactionInterrupted { .. } => {
                self.note(Text::CompactionCancelled, Tone::Warning);
                self.end_compaction(false);
            }
            Event::TextDelta { text } => {
                self.reply.text.push_str(&text);
                let pieces = self.reply.take_finished();
                self.entries.extend(pieces);
                self.set_phase(Phase::Working);
            }
            Event::ReasoningDelta { .. } => self.set_phase(Phase::Thinking),
            Event::ToolCallRequested { call } => {
                self.flush_reply();
                self.calls.push(call);
            }
            Event::ApprovalRequested { request } => {
                self.flush_reply();
                self.overlay = Overlay::Approval(Box::new(Approval {
                    request,
                    selected: 0,
                    reason: None,
                }));
            }
            Event::ApprovalResolved { request_id, .. } => {
                if let Overlay::Approval(approval) = &self.overlay {
                    if approval.request.request_id == request_id {
                        self.overlay = Overlay::None;
                    }
                }
            }
            Event::ToolCallStarted { id } => {
                self.flush_reply();
                self.running.push(id);
                self.set_phase(Phase::Working);
            }
            Event::ToolCallFinished {
                id,
                status,
                content,
            } => {
                self.flush_reply();
                self.running.retain(|running| *running != id);
                let call = self
                    .calls
                    .iter()
                    .position(|call| call.id == id)
                    .map(|index| self.calls.remove(index));
                let entry = match call {
                    Some(call) => ToolEntry {
                        name: Some(call.name),
                        summary: call.summary,
                        input: call.input,
                        status,
                        content,
                    },
                    None => ToolEntry {
                        name: None,
                        summary: self.language.fill(Text::ToolUnknownCall, &[("id", &id)]),
                        input: serde_json::Value::Null,
                        status,
                        content,
                    },
                };
                self.entries.push(Entry::Tool(entry));
            }
            Event::Retrying {
                attempt,
                max_attempts,
                delay_ms,
                error,
            } => {
                // The failed attempt streamed nothing (the core retries only
                // those), so there is no partial reply to take back.
                self.flush_reply();
                let next = attempt.saturating_add(1);
                let text = self.language.fill(
                    Text::RetryNote,
                    &[
                        ("message", error.message.lines().next().unwrap_or("")),
                        ("attempt", &next.to_string()),
                        ("max", &max_attempts.to_string()),
                    ],
                );
                self.note_text(text, Tone::Muted);
                self.set_phase(Phase::Retrying {
                    until: self.now + Duration::from_millis(delay_ms),
                    attempt: next,
                    max_attempts,
                });
            }
            Event::StepFinished { usage } => {
                self.usage.add(&usage);
                self.context = Some(total_input(&usage) + usage.output_tokens);
                if let Some(turn) = &mut self.turn {
                    turn.output_tokens += usage.output_tokens;
                }
            }
            Event::TurnFinished { stop_reason, .. } => {
                self.end_turn();
                self.turns += 1;
                match stop_reason {
                    StopReason::MaxTokens => self.note(Text::TurnMaxTokens, Tone::Warning),
                    StopReason::Refusal => self.note(Text::TurnRefusal, Tone::Warning),
                    _ => {}
                }
                if !self.queue.is_empty() {
                    let next = self.queue.remove(0);
                    self.send_prompt(next);
                }
            }
            Event::TurnFailed { error, .. } => {
                self.end_turn();
                let text = self
                    .language
                    .fill(Text::ErrorLine, &[("message", &error.message)]);
                self.note_text(text, Tone::Danger);
                let seconds = error.retry_after_ms.map(|ms| ms.div_ceil(1000).to_string());
                let hint = match (error.kind, seconds) {
                    (ErrorKind::Auth, _) => Some(self.language.text(Text::HintAuth).to_owned()),
                    (ErrorKind::RateLimited, Some(seconds)) => Some(
                        self.language
                            .fill(Text::HintRateLimitedAfter, &[("seconds", &seconds)]),
                    ),
                    (ErrorKind::RateLimited, None) => {
                        Some(self.language.text(Text::HintRateLimited).to_owned())
                    }
                    (ErrorKind::Overloaded, _) => {
                        Some(self.language.text(Text::HintOverloaded).to_owned())
                    }
                    (ErrorKind::Network, _) => {
                        Some(self.language.text(Text::HintNetwork).to_owned())
                    }
                    (ErrorKind::StepLimit, _) => {
                        Some(self.language.text(Text::HintStepLimit).to_owned())
                    }
                    (ErrorKind::ContextOverflow, _) => {
                        Some(self.language.text(Text::HintContextOverflow).to_owned())
                    }
                    _ => None,
                };
                if let Some(hint) = hint {
                    self.note_text(hint, Tone::Muted);
                }
                self.restore_queue();
            }
            Event::TurnInterrupted { .. } => {
                self.end_turn();
                self.note(Text::Interrupted, Tone::Warning);
                self.restore_queue();
            }
            Event::CommandRejected { reason } => {
                if self.turn.as_ref().is_some_and(|turn| !turn.confirmed) {
                    self.turn = None;
                    self.restore_queue();
                }
                let text = self
                    .language
                    .fill(Text::RejectedLine, &[("reason", &reason)]);
                self.note_text(text, Tone::Muted);
            }
            Event::Warning { message } => {
                let text = self
                    .language
                    .fill(Text::WarningLine, &[("message", &message)]);
                self.note_text(text, Tone::Warning);
            }
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        if let Some(turn) = &mut self.turn {
            turn.phase = phase;
        }
    }

    fn flush_reply(&mut self) {
        let pieces = self.reply.finish();
        self.entries.extend(pieces);
    }

    /// After a compaction's ending event: a `/compact` is over, and like a
    /// turn it sends the next queued message if it succeeded, or puts the
    /// queue back into the input box if not. A compaction inside a turn
    /// leaves the turn running.
    fn end_compaction(&mut self, succeeded: bool) {
        match &mut self.turn {
            Some(turn) if turn.compaction => {
                self.end_turn();
                if !succeeded {
                    self.restore_queue();
                } else if !self.queue.is_empty() {
                    let next = self.queue.remove(0);
                    self.send_prompt(next);
                }
            }
            Some(turn) => turn.phase = Phase::Thinking,
            None => {}
        }
    }

    fn end_turn(&mut self) {
        self.flush_reply();
        if matches!(self.overlay, Overlay::Approval(_)) {
            self.overlay = Overlay::None;
        }
        self.running.clear();
        self.calls.clear();
        self.turn = None;
    }

    /// Puts queued messages back into the input box, ahead of what is there.
    fn restore_queue(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let mut text = std::mem::take(&mut self.queue).join("\n");
        if !self.editor.is_empty() {
            text.push('\n');
            text.push_str(self.editor.text());
        }
        self.edit_main(|editor| editor.set_text(&text));
    }

    /// The session's event stream ended without the driver closing it.
    pub fn session_closed(&mut self) -> Vec<Effect> {
        if self.session.take().is_some() && !self.exiting {
            self.sign_in_needed = false;
            self.end_turn();
            self.note(Text::SessionLost, Tone::Danger);
            self.restore_queue();
        }
        self.take_effects()
    }

    // --- Host results -----------------------------------------------------------

    /// The result of [`Effect::Open`].
    pub fn open_finished(&mut self, result: Result<SessionView, HostError>) -> Vec<Effect> {
        let previous = match self.blocking.take() {
            Some(Blocking::Open { previous }) => previous,
            other => {
                self.blocking = other;
                None
            }
        };
        match result {
            Ok(view) => self.adopt(view, previous, true),
            Err(error) => {
                self.sign_in_needed = error.kind == HostErrorKind::SignInNeeded;
                let text = self
                    .language
                    .fill(Text::OpenFailed, &[("message", &error.message)]);
                self.note_text(text, Tone::Danger);
                if let Some(previous) = previous {
                    let text = self
                        .language
                        .fill(Text::PreviousSession, &[("id", short_id(&previous))]);
                    self.note_text(text, Tone::Muted);
                } else if error.kind == HostErrorKind::SignInNeeded {
                    self.note(Text::StartHint, Tone::Muted);
                }
            }
        }
        self.take_effects()
    }

    /// Makes `view` the open session; with `announce`, says so (and prints a
    /// resumed session's history).
    fn adopt(&mut self, view: SessionView, previous: Option<SessionId>, announce: bool) {
        let reopened = previous.as_ref() == Some(&view.id);
        if !reopened {
            self.usage = Usage::default();
            self.context = None;
            self.turns = 0;
        }
        let session = Session {
            id: view.id,
            provider: view.provider,
            model: view.model,
            credential: view.credential,
            cwd: view.cwd,
            message_count: view.message_count,
            resumable: view.resumable,
        };
        if announce {
            let id = session.short_id().to_owned();
            let args = [
                ("id", id.as_str()),
                ("model", session.model.as_str()),
                ("credential", session.credential.as_str()),
                ("count", &session.message_count.to_string()),
            ];
            let key = if reopened {
                Text::SessionReopened
            } else if view.resumed {
                if !view.history.is_empty() {
                    let earlier = view.history.len().saturating_sub(HISTORY_SHOWN);
                    self.entries.push(Entry::History {
                        messages: view.history[earlier..].to_vec(),
                        earlier,
                    });
                }
                Text::SessionResumed
            } else {
                Text::SessionNew
            };
            let text = self.language.fill(key, &args);
            self.note_text(text, Tone::Muted);
        }
        self.session = Some(session);
        if let Some(notice) = view.notice {
            self.note_text(notice, Tone::Muted);
        }
        for warning in view.warnings {
            let text = self
                .language
                .fill(Text::WarningLine, &[("message", &warning)]);
            self.note_text(text, Tone::Warning);
        }
    }

    /// The result of [`Effect::ListSessions`]; `now_ms` is the wall-clock
    /// time, for showing how long ago each session changed.
    pub fn sessions_listed(
        &mut self,
        result: Result<Vec<SessionSummary>, HostError>,
        now_ms: i64,
    ) -> Vec<Effect> {
        let Some(Blocking::Sessions { all }) = self.blocking else {
            return self.take_effects();
        };
        self.blocking = None;
        match result {
            Ok(list) => self.open_picker(PickerKind::Sessions { list, all, now_ms }, 0),
            Err(error) => {
                let text = self
                    .language
                    .fill(Text::SessionsFailed, &[("message", &error.message)]);
                self.note_text(text, Tone::Danger);
            }
        }
        self.take_effects()
    }

    /// The result of [`Effect::Login`]. After signing in, a session is
    /// opened if there was none, and the open session is reopened if it uses
    /// this provider, so the new credentials take effect.
    pub fn login_finished(&mut self, result: Result<(), HostError>) -> Vec<Effect> {
        let Some(Blocking::Login(provider)) = self.blocking else {
            return self.take_effects();
        };
        self.blocking = None;
        match result {
            Ok(()) => {
                let name = provider_label(provider, self.language);
                let text = self.language.fill(Text::SignedIn, &[("provider", name)]);
                self.note_text(text, Tone::Success);
                match self.session.as_ref().map(|s| s.provider.clone()) {
                    None => self.open(OpenTarget::New, Some(provider), None, Purpose::New),
                    Some(current) if current == provider.name() => self.reopen(None, None),
                    Some(current) => {
                        let text = self.language.fill(
                            Text::OtherProvider,
                            &[("current", &current), ("provider", provider.name())],
                        );
                        self.note_text(text, Tone::Muted);
                    }
                }
            }
            Err(error) => {
                let text = self
                    .language
                    .fill(Text::SignInFailed, &[("message", &error.message)]);
                self.note_text(text, Tone::Danger);
            }
        }
        self.take_effects()
    }

    /// The result of [`Effect::Logout`]. If the open session used this
    /// provider, it is reopened, which fails (leaving no session) unless
    /// other credentials remain.
    pub fn logout_finished(&mut self, result: Result<(), HostError>) -> Vec<Effect> {
        let Some(Blocking::Logout(provider)) = self.blocking else {
            return self.take_effects();
        };
        self.blocking = None;
        match result {
            Ok(()) => {
                let name = provider_label(provider, self.language);
                let text = self.language.fill(Text::SignedOut, &[("provider", name)]);
                self.note_text(text, Tone::Success);
                let uses_it = self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.provider == provider.name());
                if uses_it {
                    self.reopen(None, None);
                }
            }
            Err(error) => {
                let text = self
                    .language
                    .fill(Text::SignOutFailed, &[("message", &error.message)]);
                self.note_text(text, Tone::Danger);
            }
        }
        self.take_effects()
    }

    /// A progress line of a running login or logout, shown as it is.
    pub fn host_progress(&mut self, line: String) -> Vec<Effect> {
        self.note_text(line, Tone::Muted);
        self.take_effects()
    }

    /// The result of [`Effect::AuthStatus`], shown under `/status`.
    pub fn auth_status_received(&mut self, lines: Vec<String>) -> Vec<Effect> {
        self.note(Text::StatusSignIn, Tone::Muted);
        for line in lines {
            self.note_text(format!("  {line}"), Tone::Muted);
        }
        self.take_effects()
    }

    /// The result of [`Effect::McpStatus`], shown under `/mcp`: each server
    /// with its tools or why it did not start, or, with none configured,
    /// where they would be configured and how.
    pub fn mcp_status_received(&mut self, status: McpStatus) -> Vec<Effect> {
        let language = self.language;
        let path = status.config_path.as_str();
        if status.servers.is_empty() {
            let key = if status.config_found {
                Text::McpNoServers
            } else {
                Text::McpNotConfigured
            };
            self.note_text(language.fill(key, &[("path", path)]), Tone::Muted);
        } else {
            self.note_text(
                language.fill(Text::McpHeading, &[("path", path)]),
                Tone::Muted,
            );
        }
        for server in &status.servers {
            let name = server.name.as_str();
            match &server.state {
                McpServerState::Connected {
                    server: own,
                    version,
                } => {
                    let line = language.fill(
                        Text::McpConnected,
                        &[("name", name), ("server", own), ("version", version)],
                    );
                    self.note_text(format!("  {line}"), Tone::Success);
                    let tools = if server.tools.is_empty() {
                        language.text(Text::McpNoTools).to_owned()
                    } else {
                        language.fill(
                            Text::McpTools,
                            &[
                                ("count", &server.tools.len().to_string()),
                                ("tools", &server.tools.join(", ")),
                            ],
                        )
                    };
                    self.note_text(format!("    {tools}"), Tone::Muted);
                }
                McpServerState::Failed { reason } => {
                    let line =
                        language.fill(Text::McpFailed, &[("name", name), ("reason", reason)]);
                    self.note_text(format!("  {line}"), Tone::Danger);
                }
                McpServerState::Disabled => {
                    let line = language.fill(Text::McpDisabled, &[("name", name)]);
                    self.note_text(format!("  {line}"), Tone::Muted);
                }
            }
        }
        for problem in &status.problems {
            let text = language.fill(Text::WarningLine, &[("message", problem)]);
            self.note_text(text, Tone::Warning);
        }
        let connected = status
            .servers
            .iter()
            .any(|server| matches!(server.state, McpServerState::Connected { .. }));
        if status.servers.is_empty() {
            self.note(Text::McpAddHint, Tone::Muted);
        } else if connected {
            self.note(Text::McpApproval, Tone::Muted);
        }
        self.take_effects()
    }

    /// The result of [`Effect::SaveLanguage`]. The language has already
    /// changed; a failure only means it will not be remembered.
    pub fn language_saved(&mut self, result: Result<(), HostError>) -> Vec<Effect> {
        if let Err(error) = result {
            let text = self
                .language
                .fill(Text::LanguageSaveFailed, &[("message", &error.message)]);
            self.note_text(text, Tone::Warning);
        }
        self.take_effects()
    }

    // --- Drawing ----------------------------------------------------------------

    /// What to show at this size. The commit lines are handed out once: the
    /// next frame does not repeat them. At a zero width or height nothing is
    /// drawn and the commit lines wait for a usable size.
    pub fn render(&mut self, width: usize, height: usize) -> Frame {
        let mut frame = Frame::default();
        if width == 0 || height == 0 {
            return frame;
        }
        self.editor_width = view::editor_width(width);
        for entry in std::mem::take(&mut self.entries) {
            if entry.gap_before() && self.printed {
                frame.commit.push(Line::new());
            }
            frame.commit.extend(entry.lines(self.language, width));
            self.printed = true;
        }
        let (live, cursor) = self.live(width, height);
        frame.live = live;
        frame.cursor = cursor;
        frame
    }

    /// The live area, top to bottom: the reply still arriving and the tools
    /// running, the status line, the queue, the input box (or a dialog), the
    /// slash menu or a hint, and the status bar. If it is taller than the
    /// terminal allows, rows are dropped from the top.
    fn live(&self, width: usize, height: usize) -> (Vec<Line>, Option<(usize, usize)>) {
        let limit = if height > 1 { height - 1 } else { height };
        let language = self.language;
        let mut lines: Vec<Line> = Vec::new();

        let tail = self.reply.tail();
        if !tail.trim().is_empty() {
            let first = self.reply.pieces == 0;
            if first {
                lines.push(Line::new());
            }
            lines.extend(transcript::reply(tail, first, width));
        }
        let since = self.now.saturating_duration_since(self.epoch);
        let pulse = (since.as_millis() / 500) % 2 == 0;
        for (index, id) in self.running.iter().enumerate() {
            if index == 0 && tail.trim().is_empty() {
                lines.push(Line::new());
            }
            let summary = self
                .calls
                .iter()
                .find(|call| &call.id == id)
                .map_or(id.as_str(), |call| call.summary.as_str());
            lines.extend(transcript::running_tool(summary, pulse, width));
        }
        if let Some(status) = self.status_line(width) {
            lines.push(Line::new());
            lines.push(status);
        }
        for text in &self.queue {
            let first = text.lines().next().unwrap_or_default();
            let line = Line::styled("  ↳ ", MUTED)
                .with(first, Style::new())
                .with(format!("  · {}", language.text(Text::Queued)), MUTED);
            lines.push(truncate(&line, width));
        }

        let input_rows = height.saturating_sub(8).clamp(1, MAX_INPUT_ROWS);
        let (block, cursor, hint) = match &self.overlay {
            Overlay::None => {
                let (block, cursor) = view::input_box(&self.editor, width, input_rows, MUTED, "> ");
                (block, cursor, None)
            }
            Overlay::Approval(approval) => {
                let (block, cursor) = self.approval_view(approval, width, height);
                (block, cursor, Some(Text::ApproveHint))
            }
            Overlay::Picker(picker) => {
                let hint = match picker.kind {
                    PickerKind::Sessions { all: false, .. } => Text::PickerSessionHint,
                    PickerKind::Sessions { all: true, .. } => Text::PickerSessionHintAll,
                    _ => Text::PickerHint,
                };
                (self.picker_view(picker, width), None, Some(hint))
            }
        };
        let offset = lines.len();
        lines.extend(block);
        let mut cursor = cursor.map(|(row, col)| (row + offset, col));

        match (hint, self.menu()) {
            (Some(hint), _) => lines.push(view::hint(language.text(hint), width)),
            (None, Some(matches)) => {
                let selected = self.menu_selected.min(matches.len().saturating_sub(1));
                lines.extend(view::menu(&matches, selected, language, width, MENU_ROWS));
            }
            (None, None) => {
                let key = if self.exit_armed.is_some() {
                    Text::HintExitAgain
                } else if self.turn.is_some() {
                    Text::HintBusy
                } else {
                    Text::HintIdle
                };
                lines.push(view::hint(language.text(key), width));
            }
        }
        lines.push(view::status_bar(&self.bar(), width));

        if lines.len() > limit {
            let cut = lines.len() - limit;
            lines.drain(..cut);
            cursor = cursor.and_then(|(row, col)| row.checked_sub(cut).map(|row| (row, col)));
        }
        for line in &mut lines {
            if line.width() > width {
                *line = truncate(line, width);
            }
        }
        (lines, cursor)
    }

    fn status_line(&self, width: usize) -> Option<Line> {
        let language = self.language;
        let spin = view::spinner(self.now.saturating_duration_since(self.epoch));
        if let Some(turn) = &self.turn {
            if let (
                false,
                Phase::Retrying {
                    until,
                    attempt,
                    max_attempts,
                },
            ) = (turn.interrupting, turn.phase)
            {
                let left = until.saturating_duration_since(self.now);
                if !left.is_zero() {
                    // Rounded up, so the countdown never shows 0 while waiting.
                    let seconds = left.as_millis().div_ceil(1000).to_string();
                    let label = language.fill(Text::RetryingIn, &[("seconds", &seconds)]);
                    let details = [
                        language.fill(
                            Text::RetryAttempt,
                            &[
                                ("attempt", &attempt.to_string()),
                                ("max", &max_attempts.to_string()),
                            ],
                        ),
                        language.text(Text::EscToInterrupt).to_owned(),
                    ];
                    return Some(view::status_line(spin, &label, &details, width, WARNING));
                }
            }
            let label = match (turn.interrupting, turn.phase) {
                (true, _) => Text::Interrupting,
                (false, Phase::Thinking | Phase::Retrying { .. }) => Text::Thinking,
                (false, Phase::Working) => Text::Working,
                (false, Phase::Compacting) => Text::Compacting,
            };
            let mut details = vec![view::elapsed(
                self.now.saturating_duration_since(turn.started),
                language,
            )];
            if turn.output_tokens > 0 {
                details.push(language.fill(
                    Text::TurnTokens,
                    &[("tokens", &view::tokens(turn.output_tokens))],
                ));
            }
            // While the approval dialog is open, Esc answers it instead.
            if !turn.interrupting && !matches!(self.overlay, Overlay::Approval(_)) {
                // Esc cancels a `/compact`; inside a turn it stops the turn.
                let esc = if turn.compaction {
                    Text::EscToCancel
                } else {
                    Text::EscToInterrupt
                };
                details.push(language.text(esc).to_owned());
            }
            return Some(view::status_line(
                spin,
                language.text(label),
                &details,
                width,
                ACCENT,
            ));
        }
        let (label, cancel) = match self.blocking.as_ref()? {
            Blocking::Login(_) => (Text::WaitingForBrowser, true),
            Blocking::Logout(_) => (Text::SigningOut, true),
            Blocking::Sessions { .. } => (Text::LoadingSessions, true),
            Blocking::Open { .. } => (Text::OpeningSession, false),
        };
        let details = if cancel {
            vec![language.text(Text::EscToCancel).to_owned()]
        } else {
            Vec::new()
        };
        Some(view::status_line(
            spin,
            language.text(label),
            &details,
            width,
            ACCENT,
        ))
    }

    fn bar(&self) -> view::Bar {
        let left = match &self.session {
            Some(session) => vec![
                session.model.clone(),
                session.credential.clone(),
                session.cwd.clone(),
            ],
            None => vec![
                self.language.text(Text::BarNoSession).to_owned(),
                self.cwd.clone(),
            ],
        };
        let input = total_input(&self.usage);
        let tokens =
            (input + self.usage.output_tokens > 0).then_some((input, self.usage.output_tokens));
        view::Bar {
            left,
            tokens,
            context: self.context,
            auto_approve: self.allow_all,
            language: self.language,
        }
    }

    /// The approval dialog: what is asked, a preview, and the answers; with
    /// the reason being typed under them.
    fn approval_view(
        &self,
        approval: &Approval,
        width: usize,
        height: usize,
    ) -> (Vec<Line>, Option<(usize, usize)>) {
        let language = self.language;
        let framed = view::framed(width);
        let inner = if framed { width - 4 } else { width };
        let request = &approval.request;
        let title = match &request.access {
            AccessInfo::Read { .. } => language.text(Text::ApproveRead).to_owned(),
            AccessInfo::Write { .. } => language.text(Text::ApproveWrite).to_owned(),
            AccessInfo::Execute { .. } => language.text(Text::ApproveExecute).to_owned(),
            AccessInfo::Unknown => {
                language.fill(Text::ApproveUnknown, &[("tool", &request.tool_name)])
            }
        };
        let mut content = vec![Line::styled(title, WARNING.bold())];
        content.extend(view::para(&request.summary, BOLD, inner, "", ""));

        let rows = height.saturating_sub(16).min(DIALOG_PREVIEW_ROWS);
        let field = |key: &str| request.input.get(key).and_then(serde_json::Value::as_str);
        let mut preview = Vec::new();
        if rows > 0 {
            match (request.tool_name.as_str(), &request.access) {
                ("edit", _) => {
                    if let (Some(old), Some(new)) = (field("old_string"), field("new_string")) {
                        let path = field("path").unwrap_or_default();
                        preview = transcript::diff_block(path, old, new, language, inner, rows);
                    }
                }
                ("write", _) => {
                    if let Some(text) = field("content") {
                        preview = transcript::write_preview(text, language, inner, rows);
                    }
                }
                (_, AccessInfo::Execute { command }) if command.lines().count() > 1 => {
                    preview = command
                        .lines()
                        .take(rows)
                        .map(|line| truncate(&Line::styled(format!("  {line}"), MUTED), inner))
                        .collect();
                }
                _ => {}
            }
        }
        content.extend(preview);
        content.push(Line::new());
        content.push(Line::plain(language.text(Text::ApproveQuestion)));
        let items: Vec<(String, String)> = approval
            .choices()
            .iter()
            .map(|choice| (self.choice_label(request, *choice), String::new()))
            .collect();
        let count = items.len();
        content.extend(view::choices(&items, approval.selected, count));

        let mut cursor = None;
        if let Some(reason) = &approval.reason {
            content.push(Line::new());
            content.extend(view::para(
                language.text(Text::ApproveReasonPrompt),
                MUTED,
                inner,
                "",
                "",
            ));
            let editor_width = view::editor_width(width);
            let layout = reason.layout(editor_width);
            let max_rows = 4;
            let start = (layout.cursor_row + 1).saturating_sub(max_rows);
            let end = (start + max_rows).min(layout.lines.len());
            let prompt = if inner >= 3 { "> " } else { "" };
            let row_base = content.len();
            for (index, text) in layout.lines[start..end].iter().enumerate() {
                let lead = if index + start == 0 {
                    prompt
                } else {
                    &"  "[..prompt.len()]
                };
                content.push(Line::styled(lead, ACCENT.bold()).with(text, Style::new()));
            }
            let border = usize::from(framed);
            let col = 2 * border + prompt.len() + layout.cursor_col;
            cursor = Some((
                row_base + layout.cursor_row - start + border,
                col.min(width.saturating_sub(1)),
            ));
        }
        (view::boxed(content, width, WARNING), cursor)
    }

    fn choice_label(&self, request: &ApprovalRequest, choice: Choice) -> String {
        let language = self.language;
        match choice {
            Choice::Allow => language.text(Text::ApproveYes).to_owned(),
            Choice::Remember(index) => {
                let option = &request.options[index];
                let scope = match option.scope {
                    GrantScope::Session => Text::ScopeSession,
                    GrantScope::Project => Text::ScopeProject,
                };
                language.fill(
                    Text::ApproveRemember,
                    &[("label", &option.label), ("scope", language.text(scope))],
                )
            }
            Choice::Deny => language.text(Text::ApproveNo).to_owned(),
            Choice::DenyWithReason => language.text(Text::ApproveNoTell).to_owned(),
        }
    }

    fn picker_view(&self, picker: &Picker, width: usize) -> Vec<Line> {
        let language = self.language;
        let title = match &picker.kind {
            PickerKind::Login => Text::PickLoginProvider,
            PickerKind::Logout { .. } => Text::PickLogoutProvider,
            PickerKind::Language => Text::PickLanguage,
            PickerKind::Sessions { all: false, .. } => Text::PickSession,
            PickerKind::Sessions { all: true, .. } => Text::PickSessionAll,
        };
        let mut content = vec![Line::styled(language.text(title), BOLD)];
        let items = picker_items(&picker.kind, language);
        if items.is_empty() {
            let empty = match picker.kind {
                PickerKind::Sessions { all: true, .. } => Text::NoSessionsAll,
                _ => Text::NoSessionsHere,
            };
            content.push(Line::styled(language.text(empty), MUTED));
        } else {
            content.extend(view::choices(&items, picker.selected, PICKER_ROWS));
        }
        view::boxed(content, width, ACCENT)
    }

    // --- Helpers ------------------------------------------------------------------

    fn note(&mut self, key: Text, tone: Tone) {
        let text = self.language.text(key).to_owned();
        self.note_text(text, tone);
    }

    fn note_text(&mut self, text: String, tone: Tone) {
        self.entries.push(Entry::Note { text, tone });
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
}

/// What a picker lists: a label and a muted detail per row.
fn picker_items(kind: &PickerKind, language: Language) -> Vec<(String, String)> {
    match kind {
        PickerKind::Login | PickerKind::Logout { .. } => AuthProvider::ALL
            .iter()
            .map(|provider| {
                (
                    provider_label(*provider, language).to_owned(),
                    provider.name().to_owned(),
                )
            })
            .collect(),
        PickerKind::Language => Language::ALL
            .iter()
            .map(|language| {
                (
                    language.native_name().to_owned(),
                    language.code().to_owned(),
                )
            })
            .collect(),
        PickerKind::Sessions { list, all, now_ms } => list
            .iter()
            .map(|summary| {
                let title: Vec<&str> = summary.title.split_whitespace().collect();
                let title = if title.is_empty() {
                    language.text(Text::Untitled).to_owned()
                } else {
                    title.join(" ")
                };
                let age = view::ago(summary.updated_at_ms, *now_ms, language);
                let row = language.fill(
                    Text::SessionRow,
                    &[("age", &age), ("count", &summary.message_count.to_string())],
                );
                let mut detail = format!("{} · {row}", short_id(&summary.id));
                if *all {
                    detail.push_str(" · ");
                    detail.push_str(&summary.cwd);
                }
                (title, detail)
            })
            .collect(),
    }
}

fn provider_label(provider: AuthProvider, language: Language) -> &'static str {
    language.text(match provider {
        AuthProvider::Anthropic => Text::ProviderAnthropic,
        AuthProvider::OpenAi => Text::ProviderOpenAi,
    })
}

/// Every input token of a usage: fresh, read from the cache and written to
/// it.
fn total_input(usage: &Usage) -> u64 {
    usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens
}

fn is_ctrl(key: Key, c: char) -> bool {
    key.ctrl && !key.alt && matches!(key.code, KeyCode::Char(k) if k.eq_ignore_ascii_case(&c))
}

/// The editing keys shared by the input box and the reason box: moving,
/// deleting and typing. `width` is the editor's layout width, for up and down.
fn edit(editor: &mut Editor, key: Key, width: usize) {
    let word = key.ctrl || key.alt;
    match key.code {
        KeyCode::Left if word => editor.move_word_left(),
        KeyCode::Left => editor.move_left(),
        KeyCode::Right if word => editor.move_word_right(),
        KeyCode::Right => editor.move_right(),
        KeyCode::Up => editor.up(width),
        KeyCode::Down => editor.down(width),
        KeyCode::Home => editor.move_home(),
        KeyCode::End => editor.move_end(),
        KeyCode::Backspace if word => editor.delete_word_before(),
        KeyCode::Backspace => editor.backspace(),
        KeyCode::Delete => editor.delete(),
        KeyCode::Char(c) if key.ctrl => match c {
            'a' => editor.move_home(),
            'e' => editor.move_end(),
            'u' => editor.kill_to_line_start(),
            'k' => editor.kill_to_line_end(),
            'w' => editor.delete_word_before(),
            'h' => editor.backspace(),
            'd' => editor.delete(),
            'b' => editor.move_left(),
            'f' => editor.move_right(),
            'p' => editor.up(width),
            'n' => editor.down(width),
            _ => {}
        },
        KeyCode::Char(c) if key.alt => match c {
            'b' => editor.move_word_left(),
            'f' => editor.move_word_right(),
            _ => {}
        },
        KeyCode::Char(c) => editor.insert_char(c),
        _ => {}
    }
}

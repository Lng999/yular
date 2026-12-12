//! The run loop: the one place where the state machine, the terminal, the
//! host and the session meet.
//!
//! [`run`] takes over the real terminal and follows the contract in the
//! [`app`](crate::app) module's documentation. Everything it does after
//! switching the terminal's modes is in [`drive`], which reads its input from
//! any stream and paints to any writer, so tests drive the whole loop without
//! a terminal.
//!
//! # Concurrency
//!
//! The loop is a single task that waits, with `tokio::select!`, on whatever
//! can happen next:
//!
//! - the terminal's input (and the moment held-back keys settle; see
//!   [`paste`]);
//! - the open session's events;
//! - the one host call that blocks others (open, list, login, logout) and the
//!   progress lines it sends;
//! - host calls that may overlap with it (the sign-in report, saving the
//!   language, the MCP report);
//! - the app's next tick.
//!
//! Host calls are futures owned by the loop, never awaited on their own, so
//! input keeps being handled while they run, and cancelling one is dropping
//! it. After each thing handled, the frame is rendered and painted (the
//! painter skips frames that did not change).

mod paste;

use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::stream::{FuturesUnordered, Stream, StreamExt};
use tokio::sync::mpsc;
use yular_core::SessionHandle;
use yular_protocol::{Command, EventEnvelope, SessionId};

use crate::app::{App, Effect};
use crate::host::{
    Host, HostError, McpStatus, OpenRequest, OpenTarget, Opened, SessionSummary, Startup,
};
use crate::i18n::Text;
use crate::input::{Input, KeyCode};
use crate::term::{self, InputStream, Painter, TerminalGuard};

use self::paste::PasteDetector;

/// The size assumed when the terminal cannot say its own.
const FALLBACK_SIZE: (u16, u16) = (80, 24);
/// The most session events handled before the screen is painted again, so a
/// fast stream is painted in batches but still painted.
const EVENT_BATCH: usize = 256;
/// The longest the loop waits for a session to close, on the way out and
/// before opening another.
///
/// Closing normally takes moments: the running turn is cancelled and the
/// session's ending saved. But a tool call is waited for until it returns,
/// and one that ignores being told to stop would hold the interface, and on
/// the way out the terminal still in raw mode, forever. Past this, the session
/// is left to finish on its own. The line mode gives up after a second for
/// the same reason; the interface allows a little more, since it may go on
/// to open the same saved session.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Runs the interactive interface on this process's terminal until the user
/// leaves it.
///
/// Switches the terminal into raw mode, paints the interface inline in the
/// normal screen, and reads the keyboard, until `/exit`, Ctrl+D or a second
/// Ctrl+C; then shuts the session down and puts the terminal back. The
/// terminal is put back on every way out: a returned error, an early return,
/// and a panic (see [`TerminalGuard`]). Errors are returned only after it is.
///
/// Call it only when [`term::is_interactive`] says both stdin and stdout are
/// terminals, and let nothing else read stdin or write to stdout while it
/// runs.
pub async fn run(host: Arc<dyn Host>, startup: Startup) -> io::Result<()> {
    let mut guard = match TerminalGuard::enter() {
        Ok(guard) => guard,
        Err(error) => {
            if let Ok(opened) = startup.initial {
                shut_down(&opened.session, CLOSE_WAIT).await;
            }
            return Err(error);
        }
    };
    let terminal = Terminal {
        input: InputStream::new(),
        out: io::stdout(),
        colors: term::colors_enabled(),
        size: term::size().unwrap_or(FALLBACK_SIZE),
        // Elsewhere bracketed paste marks pastes, and guessing could only
        // get typing wrong (keys bunched up by a slow SSH link, say).
        detect_paste: cfg!(windows),
        close_wait: CLOSE_WAIT,
    };
    let result = drive(host, startup, terminal).await;
    let restored = guard.restore();
    result.and(restored)
}

/// What [`drive`] reads from and paints to.
pub(crate) struct Terminal<I, W> {
    /// The terminal's input.
    pub(crate) input: I,
    /// Where frames are painted.
    pub(crate) out: W,
    /// Whether to paint in colour.
    pub(crate) colors: bool,
    /// The size at the start, as `(columns, rows)`; [`Input::Resize`] changes
    /// it.
    pub(crate) size: (u16, u16),
    /// Whether to tell pastes from typing by their speed; see [`paste`].
    pub(crate) detect_paste: bool,
    /// How long to wait for a session to close: [`CLOSE_WAIT`], or less in
    /// tests.
    pub(crate) close_wait: Duration,
}

/// The run loop on any input and output, the terminal's modes being already
/// set: runs until the app exits or the input ends, then shuts the session
/// down. An error writing the frames or reading the input ends it too; the
/// session is still shut down, and the error returned.
pub(crate) async fn drive<I, W>(
    host: Arc<dyn Host>,
    startup: Startup,
    terminal: Terminal<I, W>,
) -> io::Result<()>
where
    I: Stream<Item = io::Result<Input>> + Unpin,
    W: Write,
{
    let (mut driver, mut input) = Driver::new(host, startup, terminal);
    let result = driver.run(&mut input).await;
    if result.is_err() {
        // The output may be what failed; there is nothing more to report.
        let _ = driver.painter.finish();
    }
    driver.close().await;
    result
}

/// Sends `Shutdown` and waits, for at most `wait`, until the session has
/// saved its ending. Says whether it did.
async fn shut_down(handle: &SessionHandle, wait: Duration) -> bool {
    let _ = handle.send(Command::Shutdown);
    tokio::time::timeout(wait, handle.closed()).await.is_ok()
}

/// Opens `request`, unless it is a session in `lingering`: one told to shut
/// down that has not closed yet.
///
/// Two running sessions on one saved session would both write to it. So the
/// session that was open is never reopened while it lingers, and a session
/// resumed by a fragment of its id that turns out to be a lingering one is
/// shut down again before it is used. Saying so beats waiting longer: the
/// user can try again once the old session's tool call has returned.
async fn open_unless_lingering(
    host: &dyn Host,
    request: OpenRequest,
    lingering: &[SessionId],
    refusal: &str,
) -> Result<Opened, HostError> {
    if let OpenTarget::Current(id) = &request.target {
        if lingering.contains(id) {
            return Err(HostError::new(refusal));
        }
    }
    let opened = host.open(request).await?;
    if lingering.contains(&opened.session.info().id) {
        let _ = opened.session.send(Command::Shutdown);
        return Err(HostError::new(refusal));
    }
    Ok(opened)
}

/// The open session and its event subscription.
struct Live {
    handle: SessionHandle,
    events: mpsc::UnboundedReceiver<EventEnvelope>,
}

impl Live {
    fn new(handle: SessionHandle) -> Self {
        let events = handle.subscribe();
        Live { handle, events }
    }
}

/// A host call's result, on its way back to the app.
enum Done {
    Opened {
        result: Result<Opened, HostError>,
        /// The session closed first, if it did not close in time.
        lingering: Option<SessionHandle>,
    },
    Listed(Result<Vec<SessionSummary>, HostError>),
    LoggedIn(Result<(), HostError>),
    LoggedOut(Result<(), HostError>),
    AuthStatus(Vec<String>),
    LanguageSaved(Result<(), HostError>),
    McpStatus(McpStatus),
}

type HostFuture = Pin<Box<dyn Future<Output = Done> + Send>>;

/// The host call that must finish before the next one starts.
struct Blocking {
    /// Opening cannot be cancelled: the old session is already shut down,
    /// and the new one must not be left running unseen.
    cancellable: bool,
    future: HostFuture,
    /// Progress lines of a login or logout.
    progress: Option<mpsc::UnboundedReceiver<String>>,
}

/// What happened to the blocking call.
enum Step {
    Progress(String),
    Done(Done),
}

struct Driver<W: Write> {
    host: Arc<dyn Host>,
    app: App,
    session: Option<Live>,
    /// Sessions told to shut down that had not closed when the wait ran out;
    /// see [`open_unless_lingering`].
    lingering: Vec<SessionHandle>,
    close_wait: Duration,
    painter: Painter<W>,
    size: (u16, u16),
    paste: PasteDetector,
    blocking: Option<Blocking>,
    /// Host calls that may overlap with the blocking one.
    side: FuturesUnordered<HostFuture>,
    /// The next paint clears the screen first (Ctrl+L).
    refresh: bool,
    exiting: bool,
    /// When the app next wants a tick.
    tick_at: Option<Instant>,
}

impl<W: Write> Driver<W> {
    /// The loop's state at the start, and the input it reads.
    fn new<I>(host: Arc<dyn Host>, startup: Startup, terminal: Terminal<I, W>) -> (Self, I) {
        let (handle, view) = startup.into_parts();
        let driver = Driver {
            host,
            app: App::new(view, Instant::now()),
            session: handle.map(Live::new),
            lingering: Vec::new(),
            close_wait: terminal.close_wait,
            painter: Painter::new(terminal.out, terminal.colors),
            size: terminal.size,
            paste: PasteDetector::new(terminal.detect_paste),
            blocking: None,
            side: FuturesUnordered::new(),
            refresh: false,
            exiting: false,
            tick_at: None,
        };
        (driver, terminal.input)
    }

    async fn run<I>(&mut self, input: &mut I) -> io::Result<()>
    where
        I: Stream<Item = io::Result<Input>> + Unpin,
    {
        self.paint()?;
        loop {
            let paste_at = self.paste.deadline();
            let tick_at = self.tick_at;
            tokio::select! {
                next = input.next() => match next {
                    Some(Ok(next)) => {
                        let now = Instant::now();
                        let settled = self.paste.push(normalize(next), now);
                        self.inputs(settled);
                    }
                    Some(Err(error)) => return Err(error),
                    // Nothing more can be typed, so nothing more can happen
                    // that anyone would see.
                    None => {
                        let settled = self.paste.flush();
                        self.inputs(settled);
                        self.paint()?;
                        self.painter.finish()?;
                        return Ok(());
                    }
                },
                () = sleep_until(paste_at) => {
                    let settled = self.paste.expire(Instant::now());
                    self.inputs(settled);
                }
                event = next_event(&mut self.session) => match event {
                    Some(envelope) => {
                        self.event(envelope);
                        for _ in 1..EVENT_BATCH {
                            let Some(next) = self
                                .session
                                .as_mut()
                                .and_then(|live| live.events.try_recv().ok())
                            else {
                                break;
                            };
                            self.event(next);
                        }
                    }
                    None => {
                        // The session ended without being asked to.
                        self.session = None;
                        self.app.tick(Instant::now());
                        let effects = self.app.session_closed();
                        self.apply(effects);
                    }
                },
                step = next_step(&mut self.blocking) => match step {
                    Step::Progress(line) => self.progress(line),
                    Step::Done(done) => {
                        // Lines sent before the result go first.
                        if let Some(mut lines) = self.blocking.take().and_then(|b| b.progress) {
                            while let Ok(line) = lines.try_recv() {
                                self.progress(line);
                            }
                        }
                        self.done(done);
                    }
                },
                Some(done) = self.side.next(), if !self.side.is_empty() => self.done(done),
                () = sleep_until(tick_at) => self.app.tick(Instant::now()),
            }
            self.paint()?;
            if self.exiting {
                self.painter.finish()?;
                return Ok(());
            }
        }
    }

    /// Hands settled inputs to the app.
    fn inputs(&mut self, inputs: Vec<Input>) {
        for input in inputs {
            if let Input::Resize { width, height } = input {
                self.size = (width, height);
            }
            self.app.tick(Instant::now());
            let effects = self.app.input(input);
            self.apply(effects);
        }
    }

    fn event(&mut self, envelope: EventEnvelope) {
        self.app.tick(Instant::now());
        let effects = self.app.event(envelope);
        self.apply(effects);
    }

    fn progress(&mut self, line: String) {
        self.app.tick(Instant::now());
        let effects = self.app.host_progress(line);
        self.apply(effects);
    }

    /// Hands a host call's result to the app.
    fn done(&mut self, done: Done) {
        self.app.tick(Instant::now());
        let effects = match done {
            Done::Opened { result, lingering } => {
                self.lingering.extend(lingering);
                match result {
                    Ok(opened) => {
                        let (handle, view) = opened.into_parts();
                        self.session = Some(Live::new(handle));
                        self.app.open_finished(Ok(view))
                    }
                    Err(error) => self.app.open_finished(Err(error)),
                }
            }
            Done::Listed(result) => self.app.sessions_listed(result, now_ms()),
            Done::LoggedIn(result) => self.app.login_finished(result),
            Done::LoggedOut(result) => self.app.logout_finished(result),
            Done::AuthStatus(lines) => self.app.auth_status_received(lines),
            Done::LanguageSaved(result) => self.app.language_saved(result),
            Done::McpStatus(status) => self.app.mcp_status_received(status),
        };
        self.apply(effects);
    }

    /// Carries out effects in order, and those they lead to.
    fn apply(&mut self, effects: Vec<Effect>) {
        let mut queue = VecDeque::from(effects);
        while let Some(effect) = queue.pop_front() {
            let more = self.effect(effect);
            queue.extend(more);
        }
    }

    fn effect(&mut self, effect: Effect) -> Vec<Effect> {
        let host = self.host.clone();
        match effect {
            Effect::Send(command) => {
                let sent = self
                    .session
                    .as_ref()
                    .is_some_and(|live| live.handle.send(command).is_ok());
                if sent {
                    return Vec::new();
                }
                self.session = None;
                return self.app.session_closed();
            }
            Effect::Open { request, .. } => {
                // The app asks to close the session it knows of. Whatever
                // the loop still holds is closed in any case: two handles on
                // one saved session would both write to it.
                let old = self.session.take().map(|live| {
                    // Dropping the subscription stops forwarding its events.
                    let Live { handle, .. } = live;
                    handle
                });
                self.lingering
                    .retain(|handle| handle.closed().now_or_never().is_none());
                let mut busy: Vec<SessionId> = self
                    .lingering
                    .iter()
                    .map(|handle| handle.info().id.clone())
                    .collect();
                let refusal = self.app.language().text(Text::SessionStillClosing);
                let wait = self.close_wait;
                self.blocking = Some(Blocking {
                    cancellable: false,
                    progress: None,
                    future: Box::pin(async move {
                        let mut lingering = None;
                        if let Some(old) = old {
                            if !shut_down(&old, wait).await {
                                busy.push(old.info().id.clone());
                                lingering = Some(old);
                            }
                        }
                        let result =
                            open_unless_lingering(host.as_ref(), request, &busy, refusal).await;
                        Done::Opened { result, lingering }
                    }),
                });
            }
            Effect::ListSessions { all } => {
                self.blocking = Some(Blocking {
                    cancellable: true,
                    progress: None,
                    future: Box::pin(async move { Done::Listed(host.sessions(all).await) }),
                });
            }
            Effect::Login(provider) => {
                let (sender, receiver) = mpsc::unbounded_channel();
                self.blocking = Some(Blocking {
                    cancellable: true,
                    progress: Some(receiver),
                    future: Box::pin(
                        async move { Done::LoggedIn(host.login(provider, sender).await) },
                    ),
                });
            }
            Effect::Logout { provider, forget } => {
                let (sender, receiver) = mpsc::unbounded_channel();
                self.blocking = Some(Blocking {
                    cancellable: true,
                    progress: Some(receiver),
                    future: Box::pin(async move {
                        Done::LoggedOut(host.logout(provider, forget, sender).await)
                    }),
                });
            }
            Effect::CancelHost => {
                if self.blocking.as_ref().is_some_and(|b| b.cancellable) {
                    // Dropping the future cancels the call; its result and
                    // any further progress are never seen.
                    self.blocking = None;
                }
            }
            Effect::AuthStatus => {
                self.side.push(Box::pin(async move {
                    Done::AuthStatus(host.auth_status().await)
                }));
            }
            Effect::SaveLanguage(language) => {
                self.side.push(Box::pin(async move {
                    Done::LanguageSaved(host.save_language(language).await)
                }));
            }
            Effect::McpStatus => {
                self.side.push(Box::pin(
                    async move { Done::McpStatus(host.mcp_status().await) },
                ));
            }
            Effect::ClearScreen => self.refresh = true,
            Effect::Exit => self.exiting = true,
        }
        Vec::new()
    }

    /// Renders the app at the current size and paints it, then works out
    /// when the next tick is due.
    fn paint(&mut self) -> io::Result<()> {
        let (width, height) = self.size;
        if width > 0 && height > 0 {
            let frame = self.app.render(usize::from(width), usize::from(height));
            if std::mem::take(&mut self.refresh) {
                self.painter.refresh(&frame, width, height)?;
            } else {
                self.painter.paint(&frame, width, height)?;
            }
        }
        self.tick_at = self.app.next_tick().map(|wait| Instant::now() + wait);
        Ok(())
    }

    /// Shuts the session down: the open one, and one still being opened.
    /// Each wait is bounded by `close_wait`; a session that has not closed by
    /// then is left behind, as are lingering ones, so the terminal is put back
    /// soon whatever a tool call does.
    async fn close(&mut self) {
        if let Some(blocking) = self.blocking.take() {
            if !blocking.cancellable {
                if let Done::Opened {
                    result: Ok(opened), ..
                } = blocking.future.await
                {
                    shut_down(&opened.session, self.close_wait).await;
                }
            }
        }
        if let Some(live) = self.session.take() {
            let Live { handle, events } = live;
            drop(events);
            shut_down(&handle, self.close_wait).await;
        }
    }
}

/// Makes Ctrl and Alt shortcuts work whatever the case of the letter: with
/// Shift or Caps Lock, terminals report Ctrl+C as Ctrl and `'C'`.
fn normalize(input: Input) -> Input {
    match input {
        Input::Key(mut key) if key.ctrl || key.alt => {
            if let KeyCode::Char(c) = key.code {
                key.code = KeyCode::Char(c.to_ascii_lowercase());
            }
            Input::Key(key)
        }
        other => other,
    }
}

/// The next event of the open session, `None` when its subscription ended;
/// without a session, never.
async fn next_event(session: &mut Option<Live>) -> Option<EventEnvelope> {
    match session {
        Some(live) => live.events.recv().await,
        None => std::future::pending().await,
    }
}

/// The next progress line or the result of the blocking host call; without
/// one, never.
async fn next_step(blocking: &mut Option<Blocking>) -> Step {
    let Some(blocking) = blocking else {
        return std::future::pending().await;
    };
    tokio::select! {
        biased;
        Some(line) = next_line(&mut blocking.progress) => Step::Progress(line),
        done = &mut blocking.future => Step::Done(done),
    }
}

async fn next_line(progress: &mut Option<mpsc::UnboundedReceiver<String>>) -> Option<String> {
    match progress {
        Some(lines) => lines.recv().await,
        None => None,
    }
}

/// Sleeps until `at`; with `None`, forever.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// The wall-clock time in milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests;

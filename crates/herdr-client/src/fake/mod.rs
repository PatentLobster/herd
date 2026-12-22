//! An in-process fake herdr server for tests.
//!
//! It listens on a Unix socket in a fresh temporary directory and speaks
//! herdr's framing: one request line per connection, one response line, then
//! close; `events.subscribe` keeps the connection open and pushes event lines
//! (`src/api/server.rs:328-520`, `:914-994` in herdr 0.9.5).
//!
//! Requests are answered by a small in-memory session ([`Model`]). A test can
//! override any answer with [`FakeHerdr::script`], push events with
//! [`FakeHerdr::emit`], force the `events_lost` error with
//! [`FakeHerdr::send_events_lost`], drop connections, stop and restart the
//! server, and remove methods to imitate an older herdr. Every request is logged with the
//! answer it got ([`FakeHerdr::exchanges`]).
//!
//! Events are delivered the way herdr delivers them
//! (`src/api/server.rs:963-990`, `src/api/subscriptions.rs`,
//! `src/api/event_hub.rs`): everything the model emits goes into one bounded
//! history, and every subscription connection drains that history on a timer,
//! one subscription entry after the other in the order of the request. So
//! events of different kinds do not arrive in the order they were emitted,
//! and an entry that is listed twice delivers twice. The only difference is
//! the timer: 10 ms here, 100 ms in herdr ([`FakeHerdr::set_drain_interval`]).
//!
//! The fake never talks to a real herdr and never touches a path outside the
//! directory it created.

mod model;
mod terminal;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

use crate::events::{Event, PaneAgentStatusChangedEvent, Subscription};
use crate::methods::{contract, Method};
use crate::types::{AgentPromptParams, AgentSessionInfo, AgentStartParams, AgentStatus};
use crate::wire::MAX_REQUEST_LINE_BYTES;
use crate::Client;

use model::Emit;
pub use model::{Model, AGENT_KINDS, RESTORE_ERROR_MESSAGE};

/// What `agent.start` leads to, set with [`FakeHerdr::on_agent_start`]. The
/// plan stays in force until it is replaced.
///
/// Every outcome first does what a start does at once: the launch line
/// (`[kind] + args`) on the screen, the agent as the pane's foreground
/// process, a named row with `launch_pending: true` and status `unknown`.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    /// For `Ready`: how long after the answer the agent becomes ready. For
    /// `BlockedAtDialog`, `Timeout` and `ExitAtOnce`: how long until the
    /// state changes and the error answer is written (herdr answers a start
    /// at a dialog after about 3.5 s). Not used by
    /// `Hang`.
    pub delay: Duration,
    pub outcome: LaunchOutcome,
}

impl Default for LaunchPlan {
    /// `Ready { status: Idle, screen: None, session: None }` after 0 ms.
    fn default() -> Self {
        Self {
            delay: Duration::ZERO,
            outcome: LaunchOutcome::Ready {
                status: AgentStatus::Idle,
                screen: None,
                session: None,
            },
        }
    }
}

/// See [`LaunchPlan`].
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchOutcome {
    /// `agent.start` answers `agent_started` at once (the row still
    /// `launch_pending`); after the delay the row is no longer pending,
    /// `interactive_ready`, has `status` (a status event goes out as with
    /// [`FakeHerdr::set_agent_status`]), the screen is replaced when
    /// `screen` is given and the agent session is set when `session` is.
    Ready {
        status: AgentStatus,
        screen: Option<String>,
        session: Option<AgentSessionInfo>,
    },
    /// A start dialog herdr recognises: after the delay the screen becomes
    /// `screen`, the
    /// named row stays in `agent.list` as `blocked` with
    /// `launch_pending: true`, and `agent.start` answers `agent_not_ready`.
    BlockedAtDialog { screen: String },
    /// After the delay `agent.start` answers herdr's `timeout`; the agent
    /// runs on without its name, `working`, `interactive_ready` unset.
    Timeout,
    /// `agent.start` never answers; the client runs into its own timeout and
    /// does not know the outcome. The row stays `launch_pending`.
    Hang,
    /// The harness exits at once (a usage error): after the delay the agent
    /// row is gone, the shell is back in the foreground, and `agent.start`
    /// answers `timeout`.
    ExitAtOnce,
}

/// What `agent.prompt` leads to, set with [`FakeHerdr::on_agent_prompt`].
/// Stays in force until replaced. herdr's refusals (`agent_blocked`,
/// `agent_not_ready`, `agent_not_found`, `empty_agent_prompt`) come first
/// whatever the plan. An exit line (`/exit`, `/quit`) ignores the plan
/// except `DropConnection`: no turn starts and the agent leaves shortly
/// after the answer.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PromptPlan {
    /// The text goes on the screen and the agent is `working` at once
    /// (the default; the fake's behaviour before plans existed).
    #[default]
    StayWorking,
    /// The text goes on the screen and the answer is written; the status
    /// stays until `working_after`, then is `working` for `working_for`,
    /// then `then`, and the screen is replaced by `screen_after` when given.
    /// Each change emits a status event.
    Turn {
        working_after: Duration,
        working_for: Duration,
        then: AgentStatus,
        screen_after: Option<String>,
    },
    /// The text goes on the screen, the status does not change (no turn
    /// started, the case `composer_dirty` is for).
    NoTurn,
    /// The text goes on the screen and the connection is closed without an
    /// answer; the client cannot tell whether the prompt arrived.
    DropConnection,
}

/// A scripted answer for one request.
#[derive(Debug, Clone)]
pub enum Reply {
    /// A success response with this `result` object.
    Result(Value),
    /// An error response.
    Error { code: String, message: String },
    /// This exact line instead of a response (a newline is added).
    RawLine(String),
    /// Close the connection without answering.
    Close,
    /// Never answer; hold the connection until the client goes away.
    Hang,
    /// Wait, then answer with the inner reply.
    Delay(Duration, Box<Reply>),
}

impl Reply {
    pub fn error(code: &str, message: &str) -> Self {
        Reply::Error {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

/// How the fake answers a method it does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownMethodStyle {
    /// Like herdr 0.9.5: code `invalid_request`, serde's
    /// ``unknown variant `x`, expected one of `a`, `b` `` text.
    SerdeListing,
    /// Code `unknown_method`, message `unknown method: x`, no listing.
    UnknownMethodCode,
    /// Code `invalid_request` with a message that names nothing.
    Opaque,
}

/// A request the fake received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedRequest {
    pub id: String,
    pub method: String,
    pub params: Value,
}

/// A request with the response line the fake wrote for it, as JSON (`None`: no line was
/// written, or not yet). For `events.subscribe` it is the acknowledgement.
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    pub request: RecordedRequest,
    pub answer: Option<Value>,
}

/// Where a request sits in the request log, for writing its answer later. The epoch
/// changes with [`FakeHerdr::clear_requests`], so a late answer never lands on another
/// request.
#[derive(Debug, Clone, Copy)]
struct Slot {
    index: usize,
    epoch: u64,
}

enum Push {
    Line(String),
    /// Bytes exactly as given, without a newline.
    Bytes(Vec<u8>),
    /// Send this line, then close the connection.
    LineThenClose(String),
    Close,
}

struct SubscriberEntry {
    key: u64,
    request_id: String,
    /// The entries of the request, in request order.
    entries: Vec<Entry>,
    tx: mpsc::UnboundedSender<Push>,
}

/// One subscription entry of a connection, with its own place in the
/// history (herdr: `ActiveSubscription`, `src/api/subscriptions.rs:38-98`).
struct Entry {
    subscription: Subscription,
    /// Sequence of the last history event this entry has looked at.
    last_sequence: u64,
    /// Set for `pane.agent_status_changed` entries.
    status: Option<StatusWatch>,
}

/// What a per-pane status entry remembers between drains
/// (herdr: `ActiveAgentStatusChangedSubscription`).
struct StatusWatch {
    last: PaneAgentStatusChangedEvent,
    /// Sent with the first drain when the pane already had the filtered
    /// status at subscribe time (`src/api/subscriptions.rs:214-225`).
    initial: Option<PaneAgentStatusChangedEvent>,
}

/// herdr drains each subscription every 100 ms (`CONNECTION_POLL_INTERVAL`,
/// `src/api/server.rs:30`). The fake's default is shorter to keep tests fast.
const DEFAULT_DRAIN_INTERVAL: Duration = Duration::from_millis(10);

/// herdr keeps the last 512 events (`EventHub::MAX_EVENTS`,
/// `src/api/event_hub.rs:19`).
const HERDR_HISTORY_LIMIT: usize = 512;

const EVENTS_LOST_MESSAGE: &str =
    "event subscription fell behind retained history; resubscribe and resync with session.snapshot";

struct State {
    model: Model,
    scripts: HashMap<String, VecDeque<Reply>>,
    methods: Vec<String>,
    removed: BTreeSet<String>,
    unknown_style: UnknownMethodStyle,
    requests: Vec<RecordedRequest>,
    /// The answer of each request in `requests`, same index.
    answers: Vec<Option<Value>>,
    log_epoch: u64,
    subscribers: Vec<SubscriberEntry>,
    next_subscriber: u64,
    /// The retained event history: `(sequence, event)`, oldest first.
    history: VecDeque<(u64, Emit)>,
    /// Sequence of the newest event ever emitted.
    sequence: u64,
    history_limit: usize,
    drain_interval: Duration,
    subscription_lifetime: Option<Duration>,
    launch_plan: LaunchPlan,
    prompt_plan: PromptPlan,
    kind_lag: KindLag,
    terminals: terminal::Terminals,
}

/// How long herdr lists an agent with its name but no kind, set with
/// [`FakeHerdr::set_kind_lag`]. Zero (the default) for both: the kind is there from the start
/// until the agent leaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindLag {
    /// After `agent.start` answers: the kind shows only after this long.
    pub at_start: Duration,
    /// After an exit line: the kind goes when the agent starts to leave, and the agent row
    /// stays this long without it.
    pub at_exit: Duration,
}

struct Shared {
    state: Mutex<State>,
    changed: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A handle on the fake's request log ([`FakeHerdr::request_log`]); it stays readable while
/// the fake is borrowed elsewhere.
#[derive(Clone)]
pub struct RequestLog(Arc<Shared>);

impl RequestLog {
    /// Every request received so far with the answer the fake wrote for it, in order.
    pub fn exchanges(&self) -> Vec<Exchange> {
        let state = self.0.lock();
        state
            .requests
            .iter()
            .enumerate()
            .map(|(index, request)| Exchange {
                request: request.clone(),
                answer: state.answers.get(index).cloned().flatten(),
            })
            .collect()
    }

    /// How many requests the fake received so far.
    pub fn len(&self) -> usize {
        self.0.lock().requests.len()
    }

    /// Reads the session model, for example to check at the end of a test (or in a drop
    /// guard) that the screens of panes nobody may type into are unchanged.
    pub fn with_model<T>(&self, f: impl FnOnce(&Model) -> T) -> T {
        f(&self.0.lock().model)
    }

    /// Whether the fake received no request yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The fake server. Dropping it stops the server and removes its socket and
/// temporary directory.
pub struct FakeHerdr {
    shared: Arc<Shared>,
    socket: PathBuf,
    /// The client socket next to `socket`, for terminal streams.
    terminal_socket: PathBuf,
    owned_dir: Option<PathBuf>,
    accept: Option<JoinHandle<()>>,
    terminal_accept: Option<JoinHandle<()>>,
}

impl FakeHerdr {
    /// Starts a fake on `herdr.sock` in a new private temporary directory.
    pub async fn start() -> std::io::Result<Self> {
        let dir = private_temp_dir()?;
        let socket = dir.join("herdr.sock");
        let mut fake = Self::bind(socket, Some(dir))?;
        fake.spawn_accept()?;
        Ok(fake)
    }

    /// Starts a fake on a socket path chosen by the test. The parent
    /// directory must exist; the fake removes only the socket file itself.
    pub async fn start_at(socket: impl Into<PathBuf>) -> std::io::Result<Self> {
        let mut fake = Self::bind(socket.into(), None)?;
        fake.spawn_accept()?;
        Ok(fake)
    }

    fn bind(socket: PathBuf, owned_dir: Option<PathBuf>) -> std::io::Result<Self> {
        // sun_path holds 104 bytes on macOS (108 on Linux), including the NUL.
        if socket.as_os_str().len() > 103 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "socket path too long for a Unix socket: {}",
                    socket.display()
                ),
            ));
        }
        Ok(Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    model: Model::default(),
                    scripts: HashMap::new(),
                    methods: schema_methods(),
                    removed: BTreeSet::new(),
                    unknown_style: UnknownMethodStyle::SerdeListing,
                    requests: Vec::new(),
                    answers: Vec::new(),
                    log_epoch: 0,
                    subscribers: Vec::new(),
                    next_subscriber: 1,
                    history: VecDeque::new(),
                    sequence: 0,
                    history_limit: HERDR_HISTORY_LIMIT,
                    drain_interval: DEFAULT_DRAIN_INTERVAL,
                    subscription_lifetime: None,
                    launch_plan: LaunchPlan::default(),
                    prompt_plan: PromptPlan::default(),
                    kind_lag: KindLag::default(),
                    terminals: terminal::Terminals::default(),
                }),
                changed: Notify::new(),
            }),
            terminal_socket: crate::terminal::client_socket_path(&socket),
            socket,
            owned_dir,
            accept: None,
            terminal_accept: None,
        })
    }

    fn spawn_accept(&mut self) -> std::io::Result<()> {
        let listener = UnixListener::bind(&self.socket)?;
        let shared = Arc::clone(&self.shared);
        self.accept = Some(tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let shared = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let _ = serve(stream, shared).await;
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        }));
        // The client socket for terminal streams, next to it. It is the fake's once the API
        // socket is, so a file left there by an earlier fake goes. Best effort: a path too long
        // for a Unix socket leaves the fake without terminal streams, as before it had any.
        let _ = std::fs::remove_file(&self.terminal_socket);
        if self.terminal_socket.as_os_str().len() <= 103 {
            if let Ok(terminals) = UnixListener::bind(&self.terminal_socket) {
                let shared = Arc::clone(&self.shared);
                self.terminal_accept = Some(tokio::spawn(async move {
                    loop {
                        match terminals.accept().await {
                            Ok((stream, _)) => {
                                tokio::spawn(terminal::serve(stream, Arc::clone(&shared)));
                            }
                            Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                        }
                    }
                }));
            }
        }
        Ok(())
    }

    /// The socket path to hand to [`Client::new`].
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// The client socket terminal streams go through, next to [`FakeHerdr::socket_path`].
    pub fn terminal_socket_path(&self) -> &Path {
        &self.terminal_socket
    }

    /// A client for this fake.
    pub fn client(&self) -> Client {
        Client::new(&self.socket)
    }

    // -- server lifecycle --------------------------------------------------------

    /// Stops listening, closes every subscription and removes the socket
    /// file, as when the herdr server exits. State is kept.
    pub async fn stop(&mut self) {
        if let Some(task) = self.accept.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = self.terminal_accept.take() {
            task.abort();
            let _ = task.await;
        }
        self.drop_subscribers();
        self.drop_terminals();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.terminal_socket);
    }

    /// Listens again on the same path after [`FakeHerdr::stop`].
    pub async fn restart(&mut self) -> std::io::Result<()> {
        if self.accept.is_none() {
            self.spawn_accept()?;
        }
        Ok(())
    }

    /// A herdr restart as herdr does it:
    /// [`FakeHerdr::stop`], then every pane gets a new terminal (new
    /// terminal id, tty and shell pid, a fresh shell in the foreground) and
    /// loses its agent row, agent session, environment, screen, keys,
    /// metadata and tokens; workspaces, tabs, pane ids, labels, cwd, layout
    /// and focus are kept, as is a `restore_error`. The event history is
    /// emptied. Then the fake listens again on the same path.
    ///
    /// Scripts, launch and prompt plans, removed methods and the request
    /// log are test settings and stay. A launch or prompt plan still
    /// waiting from before the restart does nothing afterwards.
    pub async fn restart_like_herdr(&mut self) -> std::io::Result<()> {
        self.stop().await;
        {
            let mut state = self.shared.lock();
            state.model.restart_like_herdr();
            state.history.clear();
        }
        self.restart().await
    }

    // -- launch and prompt plans -------------------------------------------------

    /// Sets what `agent.start` leads to from now on. See [`LaunchPlan`].
    pub fn on_agent_start(&self, plan: LaunchPlan) {
        self.shared.lock().launch_plan = plan;
    }

    /// Sets how long herdr lists an agent herd starts or makes exit with its name but no kind
    /// (`agent: null`), as herdr 0.9.5 lists Codex 0.154.0.
    /// Stays in force until replaced. See [`KindLag`].
    pub fn set_kind_lag(&self, lag: KindLag) {
        self.shared.lock().kind_lag = lag;
    }

    /// Sets what `agent.prompt` leads to from now on. See [`PromptPlan`].
    pub fn on_agent_prompt(&self, plan: PromptPlan) {
        self.shared.lock().prompt_plan = plan;
    }

    // -- scripting ---------------------------------------------------------------

    /// Queues a one-shot reply for the next request of `method`. Queued
    /// replies win over the model and are used in order.
    pub fn script(&self, method: &str, reply: Reply) {
        self.shared
            .lock()
            .scripts
            .entry(method.to_owned())
            .or_default()
            .push_back(reply);
    }

    /// Makes the fake answer `method` like a server that does not have it.
    pub fn remove_method(&self, method: &str) {
        self.shared.lock().removed.insert(method.to_owned());
    }

    /// Undoes [`FakeHerdr::remove_method`].
    pub fn restore_method(&self, method: &str) {
        self.shared.lock().removed.remove(method);
    }

    pub fn set_unknown_method_style(&self, style: UnknownMethodStyle) {
        self.shared.lock().unknown_style = style;
    }

    /// Method names the fake currently accepts, in herdr's order.
    pub fn methods(&self) -> Vec<String> {
        let state = self.shared.lock();
        state
            .methods
            .iter()
            .filter(|name| !state.removed.contains(*name))
            .cloned()
            .collect()
    }

    /// Reads or changes the session model.
    pub fn with_model<T>(&self, f: impl FnOnce(&mut Model) -> T) -> T {
        f(&mut self.shared.lock().model)
    }

    // -- request log -------------------------------------------------------------

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.lock().requests.clone()
    }

    /// Method names of the received requests, in order.
    pub fn request_methods(&self) -> Vec<String> {
        self.shared
            .lock()
            .requests
            .iter()
            .map(|request| request.method.clone())
            .collect()
    }

    /// Every request received so far with the answer the fake wrote for it, in order.
    pub fn exchanges(&self) -> Vec<Exchange> {
        self.request_log().exchanges()
    }

    /// A handle on the request log that a test can keep apart from the fake, for example
    /// in a drop guard that audits the log when the test panics.
    pub fn request_log(&self) -> RequestLog {
        RequestLog(self.shared.clone())
    }

    pub fn clear_requests(&self) {
        let mut state = self.shared.lock();
        state.requests.clear();
        state.answers.clear();
        state.log_epoch += 1;
    }

    // -- events ------------------------------------------------------------------

    /// Number of open subscription connections.
    pub fn subscriber_count(&self) -> usize {
        self.shared.lock().subscribers.len()
    }

    /// Waits until exactly `count` subscription connections are open.
    pub async fn wait_for_subscribers(&self, count: usize) {
        loop {
            let notified = self.shared.changed.notified();
            if self.subscriber_count() == count {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
        }
    }

    /// Puts an event into the history, as if the session had emitted it.
    /// Returns how many subscription connections have an entry it matches;
    /// they receive it with their next drain. `Event::PaneAgentStatusChanged`
    /// goes to the per-pane status entries of its pane.
    pub fn emit(&self, event: &Event) -> usize {
        let mut state = self.shared.lock();
        record(&mut state, Emit::Lifecycle(event.clone()))
    }

    /// Sets an agent's status in the model and emits the status change.
    /// Returns how many subscription connections have a per-pane status
    /// entry for that pane that lets the new status through.
    pub fn set_agent_status(&self, pane_id: &str, status: AgentStatus) -> usize {
        let mut state = self.shared.lock();
        match state.model.set_agent_status(pane_id, status) {
            Some(change) => record(&mut state, Emit::Status(change)),
            None => 0,
        }
    }

    /// Writes one raw line to every subscriber, matching or not. Events
    /// emitted before this call are written first.
    pub fn emit_raw_line(&self, line: &str) -> usize {
        let mut state = self.shared.lock();
        drain_all(&mut state);
        state
            .subscribers
            .iter()
            .filter(|subscriber| subscriber.tx.send(Push::Line(line.to_owned())).is_ok())
            .count()
    }

    /// Writes raw bytes to every subscriber without adding a newline, to
    /// deliver a line in pieces. Events emitted before this call are written
    /// first.
    pub fn emit_raw_bytes(&self, bytes: &[u8]) -> usize {
        let mut state = self.shared.lock();
        drain_all(&mut state);
        state
            .subscribers
            .iter()
            .filter(|subscriber| subscriber.tx.send(Push::Bytes(bytes.to_vec())).is_ok())
            .count()
    }

    /// Sets how many events the history keeps. herdr keeps the last 512
    /// (`src/api/event_hub.rs:19`); `None` restores that. A subscription
    /// entry that is more than this many events behind when its connection
    /// drains gets `events_lost`, exactly as in herdr
    /// (`events_after_checked`, `src/api/event_hub.rs:46-66`). To make a
    /// subscriber fall behind in a test, set a small limit and a long
    /// [`FakeHerdr::set_drain_interval`], then emit more events than the
    /// limit.
    pub fn set_event_history_limit(&self, limit: Option<usize>) {
        let mut state = self.shared.lock();
        state.history_limit = limit.unwrap_or(HERDR_HISTORY_LIMIT).max(1);
        trim_history(&mut state);
    }

    /// Sets how often each subscription connection drains the history.
    /// herdr uses 100 ms; the fake's default is 10 ms. A connection picks
    /// the new interval up after its next drain.
    pub fn set_drain_interval(&self, interval: Duration) {
        self.shared.lock().drain_interval = interval;
    }

    /// With `Some(lifetime)`, every subscription accepted from now on is
    /// closed by the server after that time (`Duration::ZERO`: right after
    /// the acknowledgement). Imitates a herdr that keeps dropping
    /// subscriptions. `None` (the default) keeps them open.
    pub fn set_subscription_lifetime(&self, lifetime: Option<Duration>) {
        self.shared.lock().subscription_lifetime = lifetime;
    }

    /// Sends herdr's `events_lost` error (with the subscriber's own request
    /// id) to every subscriber and closes those connections. Events emitted
    /// before this call are written first.
    /// herdr: `src/api/subscriptions.rs:326-334`, `src/api/server.rs:969-978`.
    pub fn send_events_lost(&self) -> usize {
        let mut state = self.shared.lock();
        drain_all(&mut state);
        let subscribers = std::mem::take(&mut state.subscribers);
        self.shared.changed.notify_waiters();
        subscribers
            .iter()
            .filter(|subscriber| {
                let line = error_line(&subscriber.request_id, "events_lost", EVENTS_LOST_MESSAGE);
                subscriber.tx.send(Push::LineThenClose(line)).is_ok()
            })
            .count()
    }

    /// Closes every subscription connection without an error line. Events
    /// emitted before this call are written first.
    pub fn close_subscribers(&self) -> usize {
        let mut state = self.shared.lock();
        drain_all(&mut state);
        drop(state);
        self.drop_subscribers()
    }

    /// Closes every subscription connection at once, as when the server
    /// goes away: events that were not drained yet are not written.
    fn drop_subscribers(&self) -> usize {
        let mut state = self.shared.lock();
        let subscribers = std::mem::take(&mut state.subscribers);
        self.shared.changed.notify_waiters();
        subscribers
            .iter()
            .filter(|subscriber| subscriber.tx.send(Push::Close).is_ok())
            .count()
    }
}

impl Drop for FakeHerdr {
    fn drop(&mut self) {
        if let Some(task) = self.accept.take() {
            task.abort();
        }
        if let Some(task) = self.terminal_accept.take() {
            task.abort();
        }
        self.drop_subscribers();
        self.drop_terminals();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.terminal_socket);
        if let Some(dir) = self.owned_dir.take() {
            // Not recursive: only the directory this fake created, and only
            // when nothing else is left in it.
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Creates `<temp>/herdr-fake-<pid>-<n>` with mode 0700.
fn private_temp_dir() -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or_default();
    for _ in 0..16 {
        let name = format!(
            "herdr-fake-{}-{}-{nanos:x}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
                }
                return Ok(dir);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::other(
        "could not create a private temporary directory",
    ))
}

/// Method names of herdr 0.9.5, read from the vendored schema.
fn schema_methods() -> Vec<String> {
    let schema: Value = serde_json::from_str(crate::VENDORED_SCHEMA_JSON).unwrap_or(Value::Null);
    schema["schemas"]["request"]["oneOf"]
        .as_array()
        .map(|branches| {
            branches
                .iter()
                .filter_map(|branch| branch["properties"]["method"]["const"].as_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn success_line(id: &str, result: &Value) -> String {
    json!({ "id": id, "result": result }).to_string()
}

fn error_line(id: &str, code: &str, message: &str) -> String {
    json!({ "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// herdr is built without serde_json's `arbitrary_precision` feature, which
/// another crate of a workspace may switch on for every crate (Cargo unifies
/// features). Under that feature serde_json words a number in a type error as
/// `number`; herdr words it as serde's `Unexpected` does (`integer `0``).
/// The fake rewrites the one case it can place, params that are a bare number,
/// so its answers read like herdr's whatever features the build has.
fn herdr_wording(message: String, params: &Value) -> String {
    let Value::Number(n) = params else {
        return message;
    };
    let Some(rest) = message.strip_prefix("invalid type: number") else {
        return message;
    };
    let unexpected = if let Some(u) = n.as_u64() {
        format!("integer `{u}`")
    } else if let Some(i) = n.as_i64() {
        format!("integer `{i}`")
    } else if let Some(f) = n.as_f64() {
        // serde adds `.0` to a float that prints without a decimal point.
        let mut s = f.to_string();
        if f.is_finite() && !s.contains(['.', 'e', 'E']) {
            s.push_str(".0");
        }
        format!("floating point `{s}`")
    } else {
        return message;
    };
    format!("invalid type: {unexpected}{rest}")
}

/// serde_json reports flattened-enum decode errors at the end of the line
/// (`... at line 1 column N`); the fake does the same.
fn position(text: &str) -> String {
    format!(" at line 1 column {}", text.chars().count())
}

fn unknown_method_line(
    id: &str,
    method: &str,
    methods: &[String],
    style: UnknownMethodStyle,
    text: &str,
) -> String {
    match style {
        UnknownMethodStyle::SerdeListing => {
            let listing = methods
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            error_line(
                id,
                "invalid_request",
                &format!(
                    "invalid request: unknown variant `{method}`, expected one of {listing}{}",
                    position(text)
                ),
            )
        }
        UnknownMethodStyle::UnknownMethodCode => {
            error_line(id, "unknown_method", &format!("unknown method: {method}"))
        }
        UnknownMethodStyle::Opaque => error_line(id, "invalid_request", "invalid request"),
    }
}

/// The 27 subscription types of herdr 0.9.5, read from the vendored schema.
fn schema_subscription_types() -> Vec<String> {
    let schema: Value = serde_json::from_str(crate::VENDORED_SCHEMA_JSON).unwrap_or(Value::Null);
    schema["schemas"]["request"]["$defs"]["Subscription"]["oneOf"]
        .as_array()
        .map(|branches| {
            branches
                .iter()
                .filter_map(|branch| branch["properties"]["type"]["const"].as_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// How herdr's request decoding rejects a subscription entry it cannot
/// decode. herdr's `Subscription` is `#[serde(tag = "type")]`
/// (`src/api/schema/events.rs:16-18`), so an unknown type is answered with
/// serde's listing of all subscription types, like an unknown method.
fn bad_subscription_message(entry: &Value, text: &str) -> String {
    let types = schema_subscription_types();
    let detail = match entry.get("type").and_then(Value::as_str) {
        None => "missing field `type`".to_owned(),
        Some(kind) if !types.iter().any(|known| known == kind) => {
            let listing = types
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("unknown variant `{kind}`, expected one of {listing}")
        }
        // A known type whose fields do not fit.
        Some(kind) => {
            let required: &[&str] = match kind {
                "pane.output_matched" => &["pane_id", "source", "match"],
                "pane.agent_status_changed" | "pane.scroll_changed" => &["pane_id"],
                _ => &[],
            };
            match required.iter().find(|field| entry.get(**field).is_none()) {
                Some(field) => format!("missing field `{field}`"),
                // Not serde's words: the fake does not rebuild every type error.
                None => format!("invalid value in subscription `{kind}`"),
            }
        }
    };
    format!("invalid request: {detail}{}", position(text))
}

/// Whether a history event is what a subscription entry asks for.
fn wants(subscription: &Subscription, emit: &Emit) -> bool {
    match (subscription, emit) {
        (Subscription::Lifecycle(kind), Emit::Lifecycle(event)) => {
            event.lifecycle_kind() == Some(*kind)
        }
        (
            Subscription::PaneOutputMatched { pane_id, .. },
            Emit::Lifecycle(Event::PaneOutputMatched(matched)),
        ) => matched.pane_id == *pane_id,
        (
            Subscription::PaneScrollChanged { pane_id },
            Emit::Lifecycle(Event::PaneScrollChanged(scroll)),
        ) => scroll.pane_id == *pane_id,
        (
            Subscription::PaneAgentStatusChanged {
                pane_id,
                agent_status,
            },
            Emit::Status(change),
        ) => {
            *pane_id == change.pane_id
                && agent_status
                    .as_ref()
                    .map_or(true, |wanted| *wanted == change.agent_status)
        }
        _ => false,
    }
}

fn status_line(change: &PaneAgentStatusChangedEvent) -> String {
    Event::PaneAgentStatusChanged(change.clone())
        .to_envelope()
        .to_string()
}

fn trim_history(state: &mut State) {
    while state.history.len() > state.history_limit {
        state.history.pop_front();
    }
}

/// Appends an event to the history (herdr: `EventHub::push`). Nothing is
/// written here: each connection picks it up with its next drain. Returns
/// how many connections have an entry the event matches.
fn record(state: &mut State, emit: Emit) -> usize {
    // A status change always travels as a status change, also when a test
    // hands it over as an `Event`.
    let emit = match emit {
        Emit::Lifecycle(Event::PaneAgentStatusChanged(change)) => Emit::Status(change),
        other => other,
    };
    let matching = state
        .subscribers
        .iter()
        .filter(|subscriber| {
            subscriber
                .entries
                .iter()
                .any(|entry| wants(&entry.subscription, &emit))
        })
        .count();
    state.sequence += 1;
    state.history.push_back((state.sequence, emit));
    trim_history(state);
    matching
}

/// One drain of one connection (herdr: the loop body of
/// `stream_subscriptions`, `src/api/server.rs:963-990`, and `poll_batch`,
/// `src/api/subscriptions.rs:276-318`): for each entry in request order,
/// everything new in the history that the entry matches. An entry that has
/// fallen out of the retained history ends the connection with `events_lost`.
fn drain_one(state: &mut State, key: u64) {
    let Some(position) = state
        .subscribers
        .iter()
        .position(|subscriber| subscriber.key == key)
    else {
        return;
    };
    let first_retained = state.history.front().map(|(sequence, _)| *sequence);
    let current = state.sequence;
    let mut lines = Vec::new();
    let mut lost = false;
    {
        let State {
            subscribers,
            history,
            model,
            ..
        } = &mut *state;
        for entry in &mut subscribers[position].entries {
            // Entries that read the history can fall behind it
            // (`events_after_checked`, `src/api/event_hub.rs:46-66`); the
            // sampling entries (output, scroll) cannot.
            let reads_history = matches!(
                entry.subscription,
                Subscription::Lifecycle(_) | Subscription::PaneAgentStatusChanged { .. }
            );
            if reads_history
                && first_retained.is_some_and(|first| entry.last_sequence < first.saturating_sub(1))
            {
                lost = true;
                break;
            }
            let mut matched = false;
            for (_, emit) in history
                .iter()
                .filter(|(sequence, _)| *sequence > entry.last_sequence)
            {
                // A status change of the watched pane updates what the entry
                // remembers even when the filter holds it back
                // (`event_from_history`, `src/api/subscriptions.rs:423-470`).
                if let (
                    Some(watch),
                    Emit::Status(change),
                    Subscription::PaneAgentStatusChanged { pane_id, .. },
                ) = (entry.status.as_mut(), emit, &entry.subscription)
                {
                    if change.pane_id == *pane_id {
                        watch.last = change.clone();
                        watch.initial = None;
                    }
                }
                if wants(&entry.subscription, emit) {
                    matched = true;
                    lines.push(match emit {
                        Emit::Lifecycle(event) => event.to_envelope().to_string(),
                        Emit::Status(change) => status_line(change),
                    });
                }
            }
            entry.last_sequence = current;
            if matched {
                continue;
            }
            // Nothing from the history: a status entry looks at the pane
            // itself (`poll_snapshot`, `src/api/subscriptions.rs:472-527`).
            let (Some(watch), Subscription::PaneAgentStatusChanged { agent_status, .. }) =
                (entry.status.as_mut(), &entry.subscription)
            else {
                continue;
            };
            if let Some(initial) = watch.initial.take() {
                lines.push(status_line(&initial));
                continue;
            }
            let Some(now) = model.status_snapshot(&watch.last.pane_id) else {
                continue;
            };
            // herdr fires when the status OR the presentation (title,
            // display agent, state labels) changed (`:505-515`).
            let changed = now.agent_status != watch.last.agent_status
                || now.title != watch.last.title
                || now.display_agent != watch.last.display_agent
                || now.state_labels != watch.last.state_labels;
            watch.last = now.clone();
            let passes = agent_status
                .as_ref()
                .map_or(true, |wanted| *wanted == now.agent_status);
            if changed && passes {
                lines.push(status_line(&now));
            }
        }
    }
    let subscriber = &state.subscribers[position];
    for line in lines {
        let _ = subscriber.tx.send(Push::Line(line));
    }
    if lost {
        let line = error_line(&subscriber.request_id, "events_lost", EVENTS_LOST_MESSAGE);
        let _ = subscriber.tx.send(Push::LineThenClose(line));
        state.subscribers.remove(position);
    }
}

fn drain_all(state: &mut State) {
    let keys: Vec<u64> = state
        .subscribers
        .iter()
        .map(|subscriber| subscriber.key)
        .collect();
    for key in keys {
        drain_one(state, key);
    }
}

async fn write_line(stream: &mut UnixStream, line: &str) -> std::io::Result<()> {
    stream.write_all(line.as_bytes()).await?;
    stream.write_all(b"\n").await?;
    stream.flush().await
}

/// What to do with one request once the state lock is released.
enum Action {
    Line(String),
    Scripted(Reply),
    /// Wait, change the state, then write the line the change returns.
    Later {
        delay: Duration,
        change: Box<dyn FnOnce(&mut State) -> String + Send>,
    },
    Subscribe {
        ack: String,
        rx: mpsc::UnboundedReceiver<Push>,
        key: u64,
        lifetime: Option<Duration>,
    },
}

async fn serve(stream: UnixStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut raw = Vec::new();
    let read = (&mut reader)
        .take(MAX_REQUEST_LINE_BYTES as u64 + 1)
        .read_until(b'\n', &mut raw)
        .await?;
    if read == 0 || raw.last() != Some(&b'\n') {
        // Closed before a full line, or over herdr's size limit: no response.
        return Ok(());
    }
    let Ok(text) = String::from_utf8(raw) else {
        return Ok(());
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }

    let mut slot = None;
    let action = plan(text, &shared, &mut slot);
    let mut stream = reader.into_inner();
    perform(action, &mut stream, &shared, slot).await
}

/// Keeps the answer line of a logged request (see [`FakeHerdr::exchanges`]).
fn record_answer(shared: &Shared, slot: Option<Slot>, line: &str) {
    let Some(slot) = slot else { return };
    let mut state = shared.lock();
    if state.log_epoch != slot.epoch {
        return;
    }
    if let Some(answer) = state.answers.get_mut(slot.index) {
        *answer = serde_json::from_str(line).ok();
    }
}

fn plan(text: &str, shared: &Arc<Shared>, slot: &mut Option<Slot>) -> Action {
    // herdr answers undecodable lines with an empty id unless a top-level
    // string id can be recovered (`src/api/server.rs:350-376`).
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(err) => {
            return Action::Line(error_line(
                "",
                "invalid_request",
                &format!("invalid request: {err}"),
            ))
        }
    };
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let Some(method) = value
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Action::Line(error_line(
            &id,
            "invalid_request",
            "invalid request: missing field `method`",
        ));
    };
    let params = value.get("params").cloned();

    let mut state = shared.lock();
    state.requests.push(RecordedRequest {
        id: id.clone(),
        method: method.clone(),
        params: params.clone().unwrap_or(Value::Null),
    });
    state.answers.push(None);
    *slot = Some(Slot {
        index: state.requests.len() - 1,
        epoch: state.log_epoch,
    });
    shared.changed.notify_waiters();

    if let Some(reply) = state.scripts.get_mut(&method).and_then(VecDeque::pop_front) {
        return match (reply, method.as_str()) {
            (Reply::Result(result), "events.subscribe") => {
                subscribe(&mut state, shared, &id, params, Some(result), text)
            }
            (reply, _) => Action::Scripted(reply),
        };
    }

    let known = state.methods.contains(&method) && !state.removed.contains(&method);
    if !known {
        let methods: Vec<String> = state
            .methods
            .iter()
            .filter(|name| !state.removed.contains(*name))
            .cloned()
            .collect();
        return Action::Line(unknown_method_line(
            &id,
            &method,
            &methods,
            state.unknown_style,
            text,
        ));
    }
    let Some(params) = params else {
        return Action::Line(error_line(
            &id,
            "invalid_request",
            "invalid request: missing field `params`",
        ));
    };
    let Some(typed) = Method::from_wire(&method) else {
        return Action::Line(error_line(
            &id,
            "fake_not_implemented",
            &format!("the fake herdr server does not implement {method}"),
        ));
    };
    // Decode the params the way herdr does before dispatching.
    if let Err(err) = contract::roundtrip_params(typed, params.clone()) {
        return Action::Line(error_line(
            &id,
            "invalid_request",
            &format!(
                "invalid request: {}{}",
                herdr_wording(err.to_string(), &params),
                position(text)
            ),
        ));
    }
    match typed {
        Method::EventsSubscribe => {
            return subscribe(&mut state, shared, &id, Some(params), None, text)
        }
        Method::AgentStart => return start_agent(&mut state, shared, &id, params),
        Method::AgentPrompt => return prompt_agent(&mut state, shared, &id, params),
        _ => {}
    }

    let mut emitted = Vec::new();
    let line = match state.model.handle(typed, params, &mut emitted) {
        Ok(result) => success_line(&id, &result),
        Err((code, message)) => error_line(&id, &code, &message),
    };
    for emit in emitted {
        record(&mut state, emit);
    }
    Action::Line(line)
}

/// herdr's answer when an agent did not come up within `timeout_ms`.
const STARTUP_TIMEOUT_MESSAGE: &str = "timed out waiting for agent startup";

/// Runs `change` on the state after `delay`, in its own task.
fn schedule(
    shared: &Arc<Shared>,
    delay: Duration,
    change: impl FnOnce(&mut State) + Send + 'static,
) {
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        change(&mut shared.lock());
    });
}

fn bad_params(id: &str, err: &serde_json::Error) -> Action {
    Action::Line(error_line(
        id,
        "invalid_request",
        &format!("invalid request: {err}"),
    ))
}

/// `agent.start`: the model's start, then the launch plan.
fn start_agent(state: &mut State, shared: &Arc<Shared>, id: &str, params: Value) -> Action {
    let params: AgentStartParams = match serde_json::from_value(params) {
        Ok(params) => params,
        Err(err) => return bad_params(id, &err),
    };
    let mut emitted = Vec::new();
    let started = state.model.start_agent(params, &mut emitted);
    for emit in emitted {
        record(state, emit);
    }
    let (result, key) = match started {
        Ok(started) => started,
        Err((code, message)) => return Action::Line(error_line(id, &code, &message)),
    };
    let lag = state.kind_lag.at_start;
    if !lag.is_zero() {
        state.model.set_kind_reported_of(&key, false);
        let k = key.clone();
        schedule(shared, lag, move |state: &mut State| {
            state.model.set_kind_reported_of(&k, true);
        });
    }
    let LaunchPlan { delay, outcome } = state.launch_plan.clone();
    let id = id.to_owned();
    let then =
        |change: Box<dyn FnOnce(&mut State) -> String + Send>| Action::Later { delay, change };
    match outcome {
        LaunchOutcome::Ready {
            status,
            screen,
            session,
        } => {
            let ready = move |state: &mut State| {
                for change in state
                    .model
                    .launch_ready(&key, status, screen.as_deref(), session)
                {
                    record(state, Emit::Status(change));
                }
            };
            // With no delay the agent is ready before the answer leaves, so
            // whatever the client reads next sees it ready.
            if delay.is_zero() {
                ready(state);
            } else {
                schedule(shared, delay, ready);
            }
            Action::Line(success_line(&id, &result))
        }
        LaunchOutcome::BlockedAtDialog { screen } => then(Box::new(move |state: &mut State| {
            let name = state
                .model
                .agent_name(&key)
                .unwrap_or_else(|| key.pane_id.clone());
            if let Some(change) = state.model.launch_blocked(&key, &screen) {
                record(state, Emit::Status(change));
            }
            // herdr's words.
            error_line(
                &id,
                "agent_not_ready",
                &format!("agent {name} is blocked during startup and is not ready for prompts"),
            )
        })),
        LaunchOutcome::Timeout => then(Box::new(move |state: &mut State| {
            if let Some(change) = state.model.launch_timed_out(&key) {
                record(state, Emit::Status(change));
            }
            error_line(&id, "timeout", STARTUP_TIMEOUT_MESSAGE)
        })),
        LaunchOutcome::Hang => Action::Scripted(Reply::Hang),
        LaunchOutcome::ExitAtOnce => then(Box::new(move |state: &mut State| {
            state.model.launch_exited(&key);
            error_line(&id, "timeout", STARTUP_TIMEOUT_MESSAGE)
        })),
    }
}

/// How long an agent takes to leave after an exit line.
const EXIT_DELAY: Duration = Duration::from_millis(50);

/// `agent.prompt`: herdr's checks and the text, then the prompt plan.
fn prompt_agent(state: &mut State, shared: &Arc<Shared>, id: &str, params: Value) -> Action {
    let params: AgentPromptParams = match serde_json::from_value(params) {
        Ok(params) => params,
        Err(err) => return bad_params(id, &err),
    };
    let plan = state.prompt_plan.clone();
    // An exit line (`/exit`, `/quit`) makes the agent leave, as the real harnesses do: no
    // turn starts, and after a moment the agent row is gone and the shell is in front.
    let exit_line = matches!(params.text.trim(), "/exit" | "/quit")
        && !matches!(plan, PromptPlan::DropConnection);
    let working_at_once = match &plan {
        _ if exit_line => false,
        PromptPlan::StayWorking => true,
        PromptPlan::Turn { working_after, .. } => working_after.is_zero(),
        PromptPlan::NoTurn | PromptPlan::DropConnection => false,
    };
    let mut emitted = Vec::new();
    let prompted = state
        .model
        .prompt_agent(params, &mut emitted, working_at_once);
    for emit in emitted {
        record(state, emit);
    }
    let (result, key) = match prompted {
        Ok(prompted) => prompted,
        Err((code, message)) => return Action::Line(error_line(id, &code, &message)),
    };
    if exit_line {
        let shared = Arc::clone(shared);
        let lag = state.kind_lag.at_exit;
        tokio::spawn(async move {
            tokio::time::sleep(EXIT_DELAY).await;
            if !lag.is_zero() {
                shared.lock().model.set_kind_reported_of(&key, false);
                tokio::time::sleep(lag).await;
                shared.lock().model.exit_agent_of(&key);
                return;
            }
            let mut state = shared.lock();
            state.model.exit_agent(&key.pane_id);
        });
        return Action::Line(success_line(id, &result));
    }
    match plan {
        PromptPlan::StayWorking | PromptPlan::NoTurn => Action::Line(success_line(id, &result)),
        PromptPlan::DropConnection => Action::Scripted(Reply::Close),
        PromptPlan::Turn {
            working_after,
            working_for,
            then,
            screen_after,
        } => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let step = |status: AgentStatus, screen: Option<&str>| {
                    let mut state = shared.lock();
                    if let Some(change) = state.model.turn_status(&key, status, screen) {
                        record(&mut state, Emit::Status(change));
                    }
                };
                if !working_after.is_zero() {
                    tokio::time::sleep(working_after).await;
                    step(AgentStatus::Working, None);
                }
                tokio::time::sleep(working_for).await;
                step(then, screen_after.as_deref());
            });
            Action::Line(success_line(id, &result))
        }
    }
}

fn subscribe(
    state: &mut State,
    shared: &Shared,
    id: &str,
    params: Option<Value>,
    scripted_ack: Option<Value>,
    text: &str,
) -> Action {
    let raw_entries: Vec<Value> = params
        .as_ref()
        .and_then(|params| params.get("subscriptions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Everything from now on is new to this subscription; nothing is
    // replayed (`event_start_sequence`, `src/api/server.rs:921`).
    let start = state.sequence;
    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let subscription = Subscription::from_value(raw.clone());
        if matches!(subscription, Subscription::Custom(_)) {
            // An entry herdr's request decoding would not accept.
            return Action::Line(error_line(
                id,
                "invalid_request",
                &bad_subscription_message(&raw, text),
            ));
        }
        // herdr rejects the whole request when a per-pane entry names a pane
        // that does not exist (`src/api/subscriptions.rs:193`, `:211`, `:239`).
        if let Some(pane_id) = subscription.pane_id() {
            if !state.model.pane_exists(pane_id) {
                return Action::Line(error_line(
                    id,
                    "pane_not_found",
                    &format!("pane {pane_id} not found"),
                ));
            }
        }
        // A status entry probes the pane once: what it has now is the
        // baseline, and with a status filter that already holds, one event
        // is due at once (`src/api/subscriptions.rs:205-236`).
        let status = match &subscription {
            Subscription::PaneAgentStatusChanged {
                pane_id,
                agent_status,
            } => state
                .model
                .status_snapshot(pane_id)
                .map(|probe| StatusWatch {
                    initial: agent_status
                        .as_ref()
                        .is_some_and(|wanted| *wanted == probe.agent_status)
                        .then(|| probe.clone()),
                    last: probe,
                }),
            _ => None,
        };
        entries.push(Entry {
            subscription,
            last_sequence: start,
            status,
        });
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let key = state.next_subscriber;
    state.next_subscriber += 1;
    state.subscribers.push(SubscriberEntry {
        key,
        request_id: id.to_owned(),
        entries,
        tx,
    });
    shared.changed.notify_waiters();
    let ack = scripted_ack.unwrap_or_else(|| json!({ "type": "subscription_started" }));
    Action::Subscribe {
        ack: success_line(id, &ack),
        rx,
        key,
        lifetime: state.subscription_lifetime,
    }
}

async fn perform(
    action: Action,
    stream: &mut UnixStream,
    shared: &Arc<Shared>,
    slot: Option<Slot>,
) -> std::io::Result<()> {
    match action {
        Action::Line(line) => {
            record_answer(shared, slot, &line);
            write_line(stream, &line).await
        }
        Action::Later { delay, change } => {
            tokio::time::sleep(delay).await;
            let line = change(&mut shared.lock());
            record_answer(shared, slot, &line);
            write_line(stream, &line).await
        }
        Action::Scripted(reply) => {
            // The request id is needed for scripted results; read it back
            // from the log entry that `plan` just pushed.
            let id = shared
                .lock()
                .requests
                .last()
                .map(|request| request.id.clone())
                .unwrap_or_default();
            scripted(reply, &id, stream, |line| record_answer(shared, slot, line)).await
        }
        Action::Subscribe {
            ack,
            mut rx,
            key,
            lifetime,
        } => {
            record_answer(shared, slot, &ack);
            let result = stream_events(&ack, &mut rx, stream, shared, key, lifetime).await;
            let mut state = shared.lock();
            state.subscribers.retain(|subscriber| subscriber.key != key);
            shared.changed.notify_waiters();
            result
        }
    }
}

async fn scripted(
    reply: Reply,
    id: &str,
    stream: &mut UnixStream,
    on_line: impl FnOnce(&str),
) -> std::io::Result<()> {
    let mut reply = reply;
    loop {
        let line = match reply {
            Reply::Result(result) => success_line(id, &result),
            Reply::Error { code, message } => error_line(id, &code, &message),
            Reply::RawLine(line) => line,
            Reply::Close => return Ok(()),
            Reply::Hang => {
                let mut byte = [0u8; 1];
                let _ = stream.read(&mut byte).await;
                return Ok(());
            }
            Reply::Delay(duration, inner) => {
                tokio::time::sleep(duration).await;
                reply = *inner;
                continue;
            }
        };
        on_line(&line);
        return write_line(stream, &line).await;
    }
}

async fn stream_events(
    ack: &str,
    rx: &mut mpsc::UnboundedReceiver<Push>,
    stream: &mut UnixStream,
    shared: &Arc<Shared>,
    key: u64,
    lifetime: Option<Duration>,
) -> std::io::Result<()> {
    write_line(stream, ack).await?;
    let started = tokio::time::Instant::now();
    // Far enough away to mean "never" without overflowing the timer.
    let never = started + Duration::from_secs(60 * 60 * 24 * 365);
    let closes_at = lifetime.map_or(never, |lifetime| started + lifetime);
    // herdr drains once right after the acknowledgement and then sleeps.
    let mut next_drain = started;
    let mut byte = [0u8; 1];
    loop {
        tokio::select! {
            biased;
            // Everything a connection writes goes through this queue, so
            // lines leave in the order they were queued.
            push = rx.recv() => match push {
                Some(Push::Line(line)) => write_line(stream, &line).await?,
                Some(Push::Bytes(bytes)) => {
                    stream.write_all(&bytes).await?;
                    stream.flush().await?;
                }
                Some(Push::LineThenClose(line)) => {
                    write_line(stream, &line).await?;
                    return Ok(());
                }
                Some(Push::Close) | None => return Ok(()),
            },
            () = tokio::time::sleep_until(closes_at) => return Ok(()),
            () = tokio::time::sleep_until(next_drain) => {
                let interval = {
                    let mut state = shared.lock();
                    drain_one(&mut state, key);
                    state.drain_interval
                };
                next_drain = tokio::time::Instant::now() + interval;
            }
            // The client closing its end ends the subscription.
            read = stream.read(&mut byte) => match read {
                Ok(0) | Err(_) => return Ok(()),
                Ok(_) => {}
            },
        }
    }
}

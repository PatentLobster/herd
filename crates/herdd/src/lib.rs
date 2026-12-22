//! herd's daemon core: startup and
//! shutdown, the profile watcher and acknowledgements, the Unix socket server, loopback HTTP
//! and SSE with the web session, actor derivation, the sixteen core methods and
//! the board's five, the `cmd.submit` pipeline, spool replay, the board
//! projection, the embedded board app and the artifacts origin, and the plan sources: the
//! owner's plan notes read into plans and items, and each plan's generated status file
//! (data.md section 10a).
//!
//! Observation and execution are not here: herdd talks to them through [`ObserverPort`] and
//! [`ExecutorPort`], which an [`EngineFactory`] builds (herd's `RealEngines` over
//! herd-observe and herd-exec; stub engines in tests).
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ack_edit;
mod adopt;
mod backup;
mod board_api;
mod breakers;
mod cards;
mod cleanup;
mod comments;
mod digest;
mod dispatch;
mod fire;
mod forge;
mod grades;
pub mod http;
mod import;
mod intake;
mod lanes;
mod ledger;
mod library;
pub mod notes;
mod notices;
mod openings;
mod plan_source;
mod profile_edit;
mod profile_watch;
pub mod projection;
mod prs;
mod rescues;
mod resolve;
mod restored;
mod reverts;
mod review;
mod reviewers;
mod revisit;
mod rules;
mod settings;
mod socket;
mod spool;
mod state;
mod status;
mod submit;
mod supervisor;
mod sys;
pub mod term;
mod transcript;
pub mod web;
mod web_session;
mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_profile::policy::ActCheck;
use herd_profile::ActiveProfile;
use herd_protocol::act::{CheckCaller, Refusal};
use herd_protocol::types::LayoutWorkspace;
use herd_protocol::{CommandKind, EventKind, Home, Ms};
use herd_store::inject::{Clock, Entropy};
use herd_store::model::{EventDraft, Origin, Subject};
use herd_store::{Durability, OpenOptions, StatusEvents, Store};
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::state::Shared;

pub use crate::forge::ForgeSetup;
pub use crate::intake::linear::LinearSetup;

/// The one source of herdd's intervals; engines read them from [`EngineInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timings {
    /// SSE comment line interval (15 s).
    pub sse_keepalive: Duration,
    /// Profile scan interval (1 s).
    pub profile_scan: Duration,
    /// Spool scan interval (1 s).
    pub spool_scan: Duration,
    /// After each `herdr.connected` (30 s).
    pub reconnect_grace: Duration,
    /// Absent polls before `lost` (2).
    pub gone_after_misses: u32,
    /// How long shutdown waits for running commands (10 s).
    pub shutdown_wait: Duration,
    /// Overrides `watch.herdr_poll_ms` (tests).
    pub herdr_poll_override: Option<Duration>,
    /// `layout.get` reads herdr's snapshot again when the last one is older (2 s): the
    /// owner can change panes without a lifecycle event.
    pub layout_fresh: Duration,
    /// How often herdd's own rules look for a wake or a nudge to file (1 s).
    pub rules_tick: Duration,
    /// Overrides `watch.wake_grace_s` (tests).
    pub wake_grace_override: Option<Duration>,
    /// Overrides `watch.idle_stuck_min` (tests).
    pub idle_stuck_override: Option<Duration>,
    /// Overrides how long a ready item waits with no worker working, and how long a pull
    /// request waits ready, before either wakes the supervisor (tests).
    pub supervisor_wait_override: Option<Duration>,
    /// How often the plan sources are polled for changed notes (2 s).
    pub plan_scan: Duration,
    /// The pause between the two reads of a note; a note is used only when both agree
    /// (500 ms, data.md section 10).
    pub note_settle: Duration,
    /// The owner's local offset from UTC in seconds, instead of the system's time zone
    /// (tests): schedules and `[digest].at` are local times.
    pub utc_offset_override: Option<i32>,
    /// The first look for a due nightly backup after start (10 min).
    pub backup_first: Duration,
    /// How often herdd looks for a due nightly backup after that (1 h).
    pub backup_check: Duration,
    /// How often herdd reads the sessions' transcripts into the cost ledger (30 s).
    pub ledger_scan: Duration,
    /// How often herdd grades the lanes against `[grades]` (10 s).
    pub grades_scan: Duration,
    /// How often herdd looks for finished sessions to close and worktrees to remove, while
    /// the approved `policy.toml` has `[cleanup]` (30 s).
    pub cleanup_scan: Duration,
    /// How long an artifact's comments must be quiet before herd sends them to the session
    /// that made it, as one message (30 s).
    pub comment_quiet: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            sse_keepalive: Duration::from_secs(15),
            profile_scan: Duration::from_secs(1),
            spool_scan: Duration::from_secs(1),
            reconnect_grace: Duration::from_secs(30),
            gone_after_misses: 2,
            shutdown_wait: Duration::from_secs(10),
            herdr_poll_override: None,
            layout_fresh: Duration::from_secs(2),
            rules_tick: Duration::from_secs(1),
            wake_grace_override: None,
            idle_stuck_override: None,
            supervisor_wait_override: None,
            plan_scan: Duration::from_secs(2),
            note_settle: Duration::from_millis(500),
            utc_offset_override: None,
            backup_first: Duration::from_secs(600),
            backup_check: Duration::from_secs(3600),
            ledger_scan: Duration::from_secs(30),
            grades_scan: Duration::from_secs(10),
            cleanup_scan: Duration::from_secs(30),
            comment_quiet: Duration::from_secs(30),
        }
    }
}

/// Opens the one-time web URL.
pub trait WebOpener: Send + Sync {
    /// Opens `url`.
    fn open(&self, url: &str) -> io::Result<()>;
}

/// `open` on macOS, `xdg-open` elsewhere. Never constructed in tests.
pub struct SystemOpener;

impl WebOpener for SystemOpener {
    fn open(&self, url: &str) -> io::Result<()> {
        let prog = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        spawn_reaped(std::process::Command::new(prog).arg(url)).map(drop)
    }
}

/// Starts `cmd` with no input or output and waits for it on a thread of its own, so a program
/// herdd does not wait for (`open` hands the URL to the browser and exits) never stays a
/// zombie child of herdd. Returns the child's process id.
fn spawn_reaped(cmd: &mut std::process::Command) -> io::Result<u32> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Writes the URL to a 0600 file instead of starting a browser.
pub struct CodeFileOpener(pub PathBuf);

impl WebOpener for CodeFileOpener {
    fn open(&self, url: &str) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.0.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(url.as_bytes())?;
            f.write_all(b"\n")?;
        }
        std::fs::rename(&tmp, &self.0)
    }
}

/// Tests: the URL arrives on a channel.
pub struct ChannelOpener(Mutex<std::sync::mpsc::Sender<String>>);

impl ChannelOpener {
    /// The opener and the receiving end.
    pub fn new() -> (Self, std::sync::mpsc::Receiver<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (ChannelOpener(Mutex::new(tx)), rx)
    }
}

impl WebOpener for ChannelOpener {
    fn open(&self, url: &str) -> io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(url.to_string())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "nobody listens"))
    }
}

/// Where herdr is and how it is watched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HerdrTarget {
    /// The herdr socket.
    pub socket: PathBuf,
    /// `watch.herdr_poll_ms`.
    pub poll: Duration,
    /// I14: another instance acts on this herdr.
    pub readonly: bool,
}

/// What an [`EngineFactory`] gets.
pub struct EngineInput {
    /// The store.
    pub store: Store,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// Randomness.
    pub entropy: Arc<dyn Entropy>,
    /// `HERD_HOME`.
    pub home: Home,
    /// Intervals.
    pub timings: Timings,
    /// The profile herdd runs on (pushed again after every acknowledgement).
    pub profile: watch::Receiver<Arc<ActiveProfile>>,
    /// The herdr target (None: no herdr).
    pub herdr: watch::Receiver<Option<HerdrTarget>>,
    /// The forge client the forge watcher reads through; `pr.merge` writes through it.
    pub forge: Option<Arc<dyn herd_forge::GitHub>>,
}

/// The stop function of [`Engines`]: stops the executor (waiting at most the duration), then
/// the observer; returns the ids of commands dropped while running.
pub type StopFn =
    Box<dyn FnOnce(Duration) -> Pin<Box<dyn Future<Output = Vec<String>> + Send>> + Send>;

/// The observer and the executor herdd talks to.
pub struct Engines {
    /// Observation.
    pub observer: Arc<dyn ObserverPort>,
    /// Execution.
    pub executor: Arc<dyn ExecutorPort>,
    /// Stops both.
    pub stop: StopFn,
}

/// Builds the engines.
pub trait EngineFactory: Send + Sync + 'static {
    /// Starts observation and execution.
    fn start(&self, input: EngineInput) -> Engines;
}

/// herdr as herdd sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrView {
    /// No herdr configured.
    Off,
    /// herdr does not answer.
    Unreachable,
    /// Connected.
    Connected {
        /// I14.
        readonly: bool,
    },
}

/// herdr's geometry as the observer's last `session.snapshot` gave it: every
/// pane's `session` is None, herdd joins it. No working directories.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HerdrLayout {
    /// When the snapshot was read.
    pub at: Ms,
    /// Workspaces, tabs and panes in herdr's order, in cells.
    pub workspaces: Vec<LayoutWorkspace>,
}

/// The agent herdr lists in a pane, as `session.adopt` reads it (wire.md section 8).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneAgent {
    /// herdr's name of the agent; None when herdr lists it without one.
    pub name: Option<String>,
    /// The harness its kind maps to (`unknown` for an agent without a kind).
    pub harness: String,
    /// The harness's own session id herdr reports for it.
    pub session_id: Option<String>,
    /// The harness's session file herdr reports for it.
    pub session_path: Option<String>,
}

/// The future of [`ObserverPort::peek`].
pub type PeekFuture = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// The future of [`ObserverPort::rename_agent`].
pub type RenameFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// herdd's view of observation.
pub trait ObserverPort: Send + Sync {
    /// The connection state.
    fn herdr(&self) -> HerdrView;
    /// Order 2b.
    fn hint_rebind(&self, session: &str, pane: &str);
    /// Snapshot now.
    fn resync(&self);
    /// The last poll lists an agent of `harness` in `pane`.
    fn agent_in_pane(&self, pane: &str, harness: &str) -> bool;
    /// The agent the last poll lists in `pane` on `terminal`; None when it lists none there.
    fn pane_agent(&self, pane: &str, terminal: &str) -> Option<PaneAgent> {
        let _ = (pane, terminal);
        None
    }
    /// The names of the agents the last poll lists.
    fn agent_names(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }
    /// herdr's `agent.rename` of the agent in `pane`: to `name`, or with None to no name.
    /// herdd asks only to adopt an agent herdr lists without a name (wire.md section 8,
    /// `session.adopt`). An error says why herdr did not rename it.
    fn rename_agent(&self, pane: &str, name: Option<&str>) -> RenameFuture {
        let _ = (pane, name);
        Box::pin(async { Err("this herd renames no agents".to_string()) })
    }
    /// The geometry of the last snapshot, while connected (`layout.get`). It comes from the
    /// snapshot the observer reads anyway, never from `pane.layout`.
    fn layout(&self) -> Option<HerdrLayout> {
        None
    }
    /// When the current herdr connection began; None while not connected. A binding older
    /// than this belongs to an earlier herdr lifetime.
    fn connected_since(&self) -> Option<Ms> {
        None
    }
    /// herdr is connected and outside the reconnect grace: the stored bindings of earlier
    /// herdr lifetimes count again.
    fn settled(&self) -> bool {
        false
    }
    /// While connected: the terminal ids herdr has listed since herdd connected. herdr never
    /// gives a terminal id out again, so a row bound to one of them, before a herdd restart
    /// too, is bound in this herdr lifetime (data.md section 5).
    fn terminals(&self) -> Arc<BTreeSet<String>> {
        Arc::default()
    }
    /// The screen text of one pane through herdr's `pane.read` (`pane.peek`). herdd asks
    /// only for the pane of a live session herd started and bound in this herdr lifetime
    /// (`View::bound_by_herd`, bound since herdd connected or to a terminal herdr has listed
    /// since); None when herdr does not answer.
    fn peek(&self, pane: &str, lines: u32) -> PeekFuture {
        let _ = (pane, lines);
        Box::pin(async { None })
    }
    /// herdr's live, read-only stream of one pane's terminal, drawn at `size`
    /// (`terminal session observe`). herdd asks only for the pane of a live session herd
    /// started and bound in this herdr lifetime, as for [`ObserverPort::peek`]. An error says
    /// why there is none.
    fn watch(&self, pane: &str, size: term::TermSize) -> term::WatchFuture {
        let _ = (pane, size);
        Box::pin(async { Err("this herd reads no terminal streams".to_string()) })
    }
    /// herdr's keyboard of one pane (`terminal session control`, taking it over from any
    /// other controller), for the owner, while the owner holds the session. Dropping its
    /// `input` lets the pane go.
    fn control(&self, pane: &str, size: term::TermSize) -> term::ControlFuture {
        let _ = (pane, size);
        Box::pin(async { Err("this herd types into no terminal".to_string()) })
    }
}

/// The future of [`ExecutorPort::check`].
pub type CheckFuture = Pin<Box<dyn Future<Output = Result<ActCheck, Refusal>> + Send>>;

/// herdd's view of execution.
pub trait ExecutorPort: Send + Sync {
    /// Runs an approved act command.
    fn run(&self, command_id: &str);
    /// Runs every approved, unexpired act command.
    fn rescan(&self);
    /// The act check and the decision, answered by herd-exec. `session_id`: None at submit,
    /// the stored `subject.session` at approve.
    fn check(
        &self,
        kind: CommandKind,
        params: Map<String, Value>,
        caller: CheckCaller,
        session_id: Option<String>,
    ) -> CheckFuture;
    /// The act check and the decision of a stored command, as its submitter sent it
    /// (`cmd.approve`, data.md section 7).
    fn check_stored(&self, command_id: &str) -> CheckFuture;
    /// The level and trace `decide()` gives a kind for a neutral caller (`policy.show`).
    fn level(&self, kind: CommandKind) -> LevelFuture;
    /// [`ExecutorPort::level`] for a command about `item` (`policy.show` with `item`): the
    /// trace then names the item's lane, its light and the grant. An executor that knows no
    /// items answers as for none.
    fn level_for(&self, kind: CommandKind, item: Option<String>) -> LevelFuture {
        let _ = item;
        self.level(kind)
    }
    /// What the board may offer for these sessions (`sessions.list`), by session id: the
    /// act check's answer for the owner's `pane.focus` (every row) and the reasons it
    /// refuses a reply, a wake or a restart that the row itself does not show (managed rows).
    /// Empty when the executor cannot say.
    fn offers(&self, sessions: Vec<herd_store::model::Session>) -> OffersFuture {
        let _ = sessions;
        Box::pin(async { BTreeMap::new() })
    }
    /// Drops the rescues of removed worktrees made more than `days` days ago (herd-exec's
    /// `ExecHandle::prune_rescues`, profile.md section 3, "Rescues"). Nothing when the
    /// executor keeps no rescues.
    fn prune_rescues(&self, days: u32) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        let _ = days;
        Box::pin(async {})
    }
    /// The `rule.exec` command whose program runs with this `HERD_RULE_RUN` token now
    /// ; None for a token no run in flight holds.
    fn rule_run(&self, token: &str) -> Option<String> {
        let _ = token;
        None
    }
    /// What the dispatch rule finds to do now (herd-exec's `ExecHandle::dispatch_due`): the
    /// `dispatch.next` commands to file and the waiting ones to withdraw. The executor
    /// answers it because readiness and the level are the act check's and `decide()`'s to
    /// say. Nothing when the executor does not dispatch.
    fn dispatch_due(&self) -> DispatchFuture {
        Box::pin(async { herd_protocol::act::DispatchDue::default() })
    }
    /// Asks the judge of the approved `rules.toml` about a worker that rests without
    /// progress (herd-exec's `ExecHandle::judge`). `Off` when no judge runs.
    fn judge(&self, session: String) -> JudgeFuture {
        let _ = session;
        Box::pin(async { herd_protocol::act::Judged::Off })
    }
    /// Wakes the supervisor of the approved `rules.toml` once with `input`, the JSON herdd
    /// built for the wake named `wake` (herd-exec's `ExecHandle::supervise`). `Off` when no
    /// supervisor runs.
    fn supervise(&self, wake: String, input: Value) -> SuperviseFuture {
        let _ = (wake, input);
        Box::pin(async { herd_protocol::act::Supervised::Off })
    }
    /// Gives one notice, in the bridge's shape (cli.md section 6), to the program `[notices]`
    /// of the approved `profile.toml` names (herd-exec's `ExecHandle::give_notice`). `Off`
    /// when none is named.
    fn give_notice(&self, notice: Value) -> NoticeFuture {
        let _ = notice;
        Box::pin(async { herd_protocol::act::NoticeSent::Off })
    }
    /// `session.deliver` (harness.md section 5): one of the session's hooks asks for its
    /// next message. `wait` false: the stop hook, answered at once, with the payload's
    /// `stop_hook_active`; true: herd's waiter, answered when the executor has a message for
    /// it. A message arrives on the receiver, and herdd sends back whether it wrote it to the
    /// hook; a dropped sender means none. herdd has checked the caller is the live session,
    /// on its own harness.
    fn deliver(
        &self,
        session: String,
        harness: String,
        wait: bool,
        stop_hook_active: bool,
    ) -> Option<DeliverRx> {
        let _ = (session, harness, wait, stop_hook_active);
        None
    }
    /// The token `source` gives, read now (herd-exec's `ExecHandle::read_token`): the
    /// `[linear]` token at each poll. `key` names the setting in an error, which never holds
    /// what the source gave. An executor that runs no programs reads none.
    fn token(&self, source: herd_profile::files::TokenSource, key: String) -> TokenFuture {
        let _ = (source, key);
        Box::pin(async { Err("this executor reads no tokens".to_string()) })
    }
    /// `layout.tidy`: herd's own panes regrouped into one tab per plan, or with `apply`
    /// false the plan only (herd-exec's `ExecHandle::tidy`). herdd has checked the caller.
    fn tidy(&self, apply: bool) -> TidyFuture {
        let _ = apply;
        Box::pin(async {
            Err(Refusal {
                code: herd_protocol::ErrorCode::Unsupported,
                reason: "unsupported".into(),
                message: "this executor does not lay out panes".into(),
                stored: false,
            })
        })
    }
}

/// Where a message for one of a session's hooks arrives ([`ExecutorPort::deliver`]): the
/// text, and the sender on which herdd says whether it wrote it to the hook.
pub type DeliverRx = tokio::sync::oneshot::Receiver<(String, tokio::sync::oneshot::Sender<bool>)>;

/// The future of [`ExecutorPort::dispatch_due`].
pub type DispatchFuture = Pin<Box<dyn Future<Output = herd_protocol::act::DispatchDue> + Send>>;

/// The future of [`ExecutorPort::judge`].
pub type JudgeFuture = Pin<Box<dyn Future<Output = herd_protocol::act::Judged> + Send>>;

/// The future of [`ExecutorPort::supervise`].
pub type SuperviseFuture = Pin<Box<dyn Future<Output = herd_protocol::act::Supervised> + Send>>;

/// The future of [`ExecutorPort::give_notice`].
pub type NoticeFuture = Pin<Box<dyn Future<Output = herd_protocol::act::NoticeSent> + Send>>;

/// The future of [`ExecutorPort::token`].
pub type TokenFuture =
    Pin<Box<dyn Future<Output = Result<herd_profile::files::Secret, String>> + Send>>;

/// The future of [`ExecutorPort::tidy`].
pub type TidyFuture = Pin<Box<dyn Future<Output = Result<Value, Refusal>> + Send>>;

/// The future of [`ExecutorPort::offers`].
pub type OffersFuture =
    Pin<Box<dyn Future<Output = BTreeMap<String, herd_protocol::act::Offer>> + Send>>;

/// The future of [`ExecutorPort::level`].
pub type LevelFuture = Pin<Box<dyn Future<Output = herd_profile::policy::Decision> + Send>>;

/// How herdd is started.
pub struct DaemonConfig {
    /// `HERD_HOME`.
    pub home: Home,
    /// `--herdr-socket`.
    pub herdr_socket_override: Option<PathBuf>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// Randomness.
    pub entropy: Arc<dyn Entropy>,
    /// Opens the web URL.
    pub opener: Arc<dyn WebOpener>,
    /// Builds the engines.
    pub engines: Arc<dyn EngineFactory>,
    /// Intervals.
    pub timings: Timings,
    /// P1a: `std::env::temp_dir()`, `/tmp`, `/private/tmp`.
    pub temp_roots: Vec<PathBuf>,
    /// I14 per-user lock directory keyed by the herdr socket.
    pub instance_lock_dir: PathBuf,
    /// The forge client (data.md section 6); the default has none, so the forge is `off`.
    pub forge: ForgeSetup,
    /// Where Linear is (data.md section 10b): its API, a fake one in tests.
    pub linear: LinearSetup,
}

/// Why herdd did not start.
#[derive(Debug)]
pub enum StartError {
    /// P1a: the home is not a place herdd runs from.
    Placement(Vec<herd_protocol::PlacementError>),
    /// Another herdd holds `run/herdd.lock`.
    Locked {
        /// Its pid, when readable.
        pid: Option<u32>,
    },
    /// The profile cannot name the instance.
    Profile(String),
    /// The store did not open.
    Store(herd_store::Error),
    /// A listener could not bind.
    Bind(io::Error),
    /// Files under the home could not be made.
    Io(io::Error),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Placement(e) => write!(f, "HERD_HOME cannot be used: {e:?}"),
            StartError::Locked { pid } => match pid {
                Some(p) => write!(f, "another herdd (pid {p}) runs on this HERD_HOME"),
                None => write!(f, "another herdd runs on this HERD_HOME"),
            },
            StartError::Profile(m) => write!(f, "profile: {m}"),
            StartError::Store(e) => write!(f, "store: {e}"),
            StartError::Bind(e) => write!(f, "bind: {e}"),
            StartError::Io(e) => write!(f, "io: {e}"),
        }
    }
}

impl std::error::Error for StartError {}

/// What shutdown did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Commands dropped while running (each now `unknown`, one notice each).
    pub dropped_running: Vec<String>,
}

/// A running herdd.
pub struct Daemon {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
    stop: Option<StopFn>,
}

impl Daemon {
    /// Starts herdd.
    pub async fn start(cfg: DaemonConfig) -> Result<Daemon, StartError> {
        let home = cfg.home.clone();
        // 1. Placement.
        let errors = home.check_placement(&cfg.temp_roots);
        if !errors.is_empty() {
            return Err(StartError::Placement(errors));
        }
        // 2. run/ and state/ (0700); the lock.
        sys::mkdir_private(&home.run_dir()).map_err(StartError::Io)?;
        sys::mkdir_private(&home.state_dir()).map_err(StartError::Io)?;
        let lock = sys::LockFile::take(&home.lock()).map_err(|e| match e {
            sys::LockError::Held(pid) => StartError::Locked { pid },
            sys::LockError::Io(e) => StartError::Io(e),
        })?;
        // 3. Machine id; profile name (acked, else live).
        let machine = state::machine_id(&home, &*cfg.entropy).map_err(StartError::Io)?;
        let acked = ActiveProfile::load_acked(&home).ok();
        let name = match &acked {
            Some(a) => a.name.clone(),
            None => ActiveProfile::live_name(&home)
                .ok_or_else(|| StartError::Profile("profile.toml has no name".into()))?,
        };
        // 4. The store.
        sys::mkdir_private(&home.backups_dir()).map_err(StartError::Io)?;
        let (store, report) = Store::open(
            OpenOptions::new(home.db(), machine.clone(), name.clone())
                .durability(Durability::default())
                .status_events(StatusEvents::BlockedAndTurns)
                .clock(cfg.clock.clone())
                .entropy(cfg.entropy.clone())
                .migration_backup_dir(home.backups_dir()),
        )
        .map_err(StartError::Store)?;
        let became_unknown: Vec<String> =
            report.became_unknown.iter().map(|c| c.id.clone()).collect();
        // 5. The profile; herdd.started and config.loaded.
        let active = Arc::new(acked.unwrap_or_else(|| ActiveProfile::defaults(&name)));
        let (profile_tx, profile_rx) = watch::channel(active.clone());
        let (herdr_tx, herdr_rx) = watch::channel(None::<HerdrTarget>);
        let shared = Arc::new(Shared::new(
            &cfg,
            store.clone(),
            machine,
            profile_tx,
            herdr_tx,
            lock,
        ));
        {
            let epoch = store.identity().epoch.clone();
            let new_epoch = report.new_epoch;
            let ids = became_unknown.clone();
            let _ = store
                .write(Origin::herdd(), move |tx| {
                    for id in ids {
                        tx.append_event(
                            EventDraft::new(EventKind::NoticeRaised)
                                .field("kind", "unknown")
                                .field("command", id.clone())
                                .field(
                                    "text",
                                    format!("command {id} was running when herdd stopped: its outcome is unknown"),
                                ),
                        )?;
                    }
                    tx.append_event(
                        EventDraft::new(EventKind::HerddStarted)
                            .field("daemon", env!("CARGO_PKG_VERSION"))
                            .field("api", herd_protocol::API)
                            .field("rev", herd_protocol::REV)
                            .field("epoch", epoch)
                            .field("new_epoch", new_epoch),
                    )?;
                    Ok::<(), herd_store::Error>(())
                })
                .await;
        }
        // The acknowledgement check of the profile herdd starts with (profile.md section 9).
        profile_watch::check_trust(&shared).await;
        // 6. Scan and acknowledgements (config.loaded carries what is pending).
        profile_watch::scan(&shared, true).await;
        // 7. The herdr target.
        profile_watch::push_target(&shared);
        // 8. Engines.
        let engines = cfg.engines.start(EngineInput {
            store: store.clone(),
            clock: cfg.clock.clone(),
            entropy: cfg.entropy.clone(),
            home: home.clone(),
            timings: cfg.timings,
            profile: profile_rx,
            herdr: herdr_rx,
            forge: cfg.forge.client.clone(),
        });
        shared.set_engines(engines.observer.clone(), engines.executor.clone());
        // 9. Spool replay, before the socket accepts requests.
        spool::replay(&shared).await;
        // 10. Socket, HTTP, artifacts. The app's ETags are computed now, once.
        web::init();
        let socket = socket::bind(&home.socket()).map_err(StartError::Bind)?;
        let port = profile_watch::web_port(&shared);
        let (web, web6) = bind_web(port).await.map_err(StartError::Bind)?;
        let web_addr = web.local_addr().map_err(StartError::Bind)?;
        shared.set_web_addr(web_addr);
        let tmp = home.web_port_file().with_extension("tmp");
        std::fs::write(&tmp, format!("{}\n", web_addr.port())).map_err(StartError::Io)?;
        std::fs::rename(&tmp, home.web_port_file()).map_err(StartError::Io)?;
        profile_watch::start_artifacts(&shared);
        let mut tasks = vec![
            tokio::spawn(socket::serve(shared.clone(), socket)),
            tokio::spawn(http::serve(shared.clone(), web, false)),
            tokio::spawn(profile_watch::run(shared.clone())),
            tokio::spawn(spool::run(shared.clone())),
            tokio::spawn(submit::expiry_loop(shared.clone())),
            tokio::spawn(rules::run(shared.clone())),
            tokio::spawn(plan_source::run(shared.clone())),
            tokio::spawn(forge::run(shared.clone())),
            tokio::spawn(intake::run(shared.clone())),
            tokio::spawn(backup::run(shared.clone())),
            tokio::spawn(ledger::run(shared.clone())),
            tokio::spawn(grades::run(shared.clone())),
            tokio::spawn(cleanup::run(shared.clone())),
            tokio::spawn(comments::run(shared.clone())),
        ];
        if let Some(web6) = web6 {
            tasks.push(tokio::spawn(http::serve(shared.clone(), web6, true)));
        }
        // 11. Hand back the approved commands.
        engines.executor.rescan();
        Ok(Daemon {
            shared,
            tasks,
            stop: Some(engines.stop),
        })
    }

    /// `run/herdd.sock`.
    pub fn socket_path(&self) -> &Path {
        self.shared.socket_path()
    }

    /// The loopback HTTP address.
    pub fn web_addr(&self) -> SocketAddr {
        self.shared.web_addr()
    }

    /// The address the content host answers on (herdd's own web address, under the host name
    /// `localhost`), while the acknowledged profile names an artifacts config.
    pub fn artifacts_addr(&self) -> Option<SocketAddr> {
        self.shared.content().map(|_| self.shared.web_addr())
    }

    /// `http://localhost:<web port>`: where pages are served, while an artifacts config is in
    /// use.
    pub fn content_origin(&self) -> Option<String> {
        self.shared.content_origin()
    }

    /// The store (tests read rows directly).
    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    /// The herdr state.
    pub fn herdr(&self) -> HerdrView {
        self.shared.herdr_view()
    }

    /// Stops herdd.
    pub async fn shutdown(mut self) -> ShutdownReport {
        self.shared.stopping.store(true, Ordering::SeqCst);
        let dropped = match self.stop.take() {
            Some(stop) => stop(self.shared.timings.shutdown_wait).await,
            None => Vec::new(),
        };
        if !dropped.is_empty() {
            let ids = dropped.clone();
            let _ = self
                .shared
                .store
                .write(Origin::herdd(), move |tx| {
                    for id in ids {
                        let session = tx.command(&id)?.and_then(|c| c.session_id);
                        let mut subject = Subject::none();
                        subject.session = session;
                        tx.append_event(
                            EventDraft::new(EventKind::NoticeRaised)
                                .subject(subject)
                                .field("kind", "unknown")
                                .field("command", id.clone())
                                .field(
                                    "text",
                                    format!(
                                        "command {id} was running when herdd stopped: its outcome is unknown"
                                    ),
                                ),
                        )?;
                    }
                    Ok::<(), herd_store::Error>(())
                })
                .await;
        }
        for t in &self.tasks {
            t.abort();
        }
        for t in self.tasks.drain(..) {
            let _ = t.await;
        }
        let _ = std::fs::remove_file(self.shared.socket_path());
        self.shared.stop_content();
        self.shared.store.clone().close();
        self.shared.release_locks();
        ShutdownReport {
            dropped_running: dropped,
        }
    }
}

/// The web port on `127.0.0.1` (the board and the content host) and the same port on `[::1]`
/// (the content host only). `localhost` resolves to `::1` first, so without the second
/// listener another program could bind `[::1]:<port>` and answer every page link. A taken
/// `[::1]` port fails startup like a taken `127.0.0.1` one; a machine with no IPv6 loopback
/// has nothing to take, so herdd runs on `127.0.0.1` alone. Port 0 (tests) retries until one
/// port is free on both.
async fn bind_web(
    port: u16,
) -> io::Result<(tokio::net::TcpListener, Option<tokio::net::TcpListener>)> {
    let mut tries = 0;
    loop {
        let v4 = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let got = v4.local_addr()?.port();
        match tokio::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, got)).await {
            Ok(v6) => return Ok((v4, Some(v6))),
            Err(e) if no_ipv6_loopback(&e) => return Ok((v4, None)),
            Err(e) if port == 0 && e.kind() == io::ErrorKind::AddrInUse && tries < 20 => {
                tries += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("port {got} on [::1] is taken"),
                ));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The machine has no `::1` to bind (no IPv6, or the loopback has no IPv6 address).
fn no_ipv6_loopback(e: &io::Error) -> bool {
    // EAFNOSUPPORT: 47 on macOS and the BSDs, 97 on Linux.
    const EAFNOSUPPORT: i32 = if cfg!(target_os = "linux") { 97 } else { 47 };
    e.kind() == io::ErrorKind::AddrNotAvailable || e.raw_os_error() == Some(EAFNOSUPPORT)
}

/// herdd's exit code when the database was written by a newer herd (data.md R6): the
/// `unsupported` family of wire.md section 10 ("this daemon cannot do that").
pub const EXIT_NEWER_SCHEMA: u8 = 7;

/// `herd daemon`: start, wait for SIGTERM or SIGINT, shut down. Returns the process exit code: 0, 1 (internal),
/// 3 (placement or profile), 6 (locked), [`EXIT_NEWER_SCHEMA`].
pub async fn run(cfg: DaemonConfig) -> u8 {
    let home = cfg.home.clone();
    let daemon = match Daemon::start(cfg).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("herdd: {e}");
            return match e {
                // data.md R6: a database from a newer herd: run/herdd.refused and a fixed code;
                // no migration, no backup, no loop (a supervisor sees the file).
                StartError::Store(herd_store::Error::NewerSchema { .. }) => {
                    let _ = std::fs::write(home.refused_file(), format!("{e}\n"));
                    EXIT_NEWER_SCHEMA
                }
                StartError::Locked { .. } => 6,
                StartError::Placement(_) | StartError::Profile(_) => 3,
                _ => 1,
            };
        }
    };
    eprintln!(
        "herdd: serving {} and http://{}",
        daemon.socket_path().display(),
        daemon.web_addr()
    );
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("herdd: cannot watch SIGTERM: {e}");
            daemon.shutdown().await;
            return 1;
        }
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    let report = daemon.shutdown().await;
    if !report.dropped_running.is_empty() {
        eprintln!(
            "herdd: dropped while running: {}",
            report.dropped_running.join(", ")
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `pid` still names a process, a zombie included (`ps` lists zombies).
    fn exists(pid: u32) -> bool {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
            .unwrap_or(false)
    }

    #[test]
    fn a_program_started_for_the_owner_is_reaped_and_leaves_no_zombie() {
        // `herd web open` once left one `<defunct>` child for herdd's whole life (29 Nov).
        let pid = spawn_reaped(&mut std::process::Command::new("true")).expect("start true");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while exists(pid) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!exists(pid), "process {pid} is still there (a zombie)");
    }
}

//! herdr observation: connection state, the `agent.list` poll plus one lifecycle
//! subscription, matching of herdr agents to session rows (data.md section 5, orders 1, 2,
//! 2b, 2c, 3), reconcile into the store and the incidents of observation
//! (`session.turn_done`, `session.blocked` from herdr, `session.gone`).
//!
//! Two rules hold because other crates write
//! the same rows: a `starting` row whose `session.start` command is approved or running
//! (`View::start_in_flight`) belongs to the executor and is never matched by order 3,
//! bound, ended or counted here; a `live` row whose `session.close` is running
//! (`View::close_running`) is never counted absent, because the executor ends it, and
//! its working-then-resting change opens no `session.turn_done`;
//! while a `report` blocked incident is open the status is never lowered from `blocked`; and
//! a row whose status changed after herd asked herdr (the executor saw the agent start the
//! turn it typed, a hook reported a dialog) takes nothing from that answer, which may be
//! older than the change ([`statuses_before`]).
//!
//! Two more rules keep herd's rows on agents herd started. Order 3 binds a `starting` row
//! only to an agent in the pane herd created for it in this herdr lifetime, never by name
//! alone or by pane alone, and only in the terminal herdr gave that pane. And a row herd
//! started whose terminal now holds an agent of another name or kind (a pane keeps its
//! terminal when its agent exits and another starts in it) ends `lost` with a notice; the
//! new agent gets an unmanaged row.
//!
//! A finished turn is read from herdr's `completion_seq` ([`turn_finished`]), and from the
//! status only when the stored one is `working` and the agent now rests: a reconnect and a
//! status that flickers without `working` finish nothing, and neither does the first rest of
//! an agent that was started again, which only loaded its conversation. A herdr that reports
//! no `completion_seq` at all (before 0.9.2) is read by that status rule alone.
//!
//! The herdr socket comes only from [`ObserveConfig::socket`]: no environment variable is
//! read anywhere in this crate.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_protocol::{EventKind, IncidentKind, Ms, SessionState, SessionStatus};
use herd_store::inject::Clock;
use herd_store::model::{
    EventDraft, IncidentSource, NewSession, Origin, Session, SessionEnd, SessionFilter, Subject,
};
use herd_store::{Store, Tx};
use herdr_client::{
    AgentInfo, AgentSessionRefKind, AgentStatus, Capabilities, Client, ClientConfig, PaneInfo,
    PaneLayoutSnapshot, Signal, Subscriber, Subscription, TabInfo, WorkspaceInfo,
};
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;

/// What the observer needs to watch one herdr session.
#[derive(Clone, Debug, PartialEq)]
pub struct ObserveConfig {
    /// The herdr socket; from the acknowledged profile or `--herdr-socket`, never from the
    /// environment.
    pub socket: PathBuf,
    /// `watch.herdr_poll_ms`.
    pub poll: Duration,
    /// After each `herdr.connected`: statuses are not written and absence does not count
    /// (data.md section 5; 30 s, a placeholder).
    pub reconnect_grace: Duration,
    /// Consecutive answered polls without the agent before a live session is `lost`.
    pub gone_after_misses: u32,
    /// Order 3 window: `ready_timeout` plus one poll.
    pub start_window: Duration,
    /// herdr agent kind → harness id, from the manifests.
    pub harness_of_kind: BTreeMap<String, String>,
    /// `watch.idle_stuck_min`: a resting worker without a milestone or a finished turn for
    /// this long opens `session.idle_stuck` (data.md section 6).
    pub idle_stuck: Duration,
}

/// The geometry of the last `session.snapshot`: herdr's workspaces, tabs,
/// panes and per-tab layouts as it sent them, and when they were read. Kept only while
/// connected. Read from the snapshot the observer takes anyway; never from `pane.layout`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapshotLayout {
    /// When the snapshot was read (the observer's clock).
    pub at: Ms,
    /// Workspaces, in herdr's order.
    pub workspaces: Vec<WorkspaceInfo>,
    /// Tabs of every workspace.
    pub tabs: Vec<TabInfo>,
    /// Panes of every tab.
    pub panes: Vec<PaneInfo>,
    /// One layout per tab.
    pub layouts: Vec<PaneLayoutSnapshot>,
}

/// The connection state, one value at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HerdrStatus {
    /// No herdr configured (no acknowledged profile, or no socket).
    Off,
    /// herdr does not answer; retried with backoff.
    Unreachable {
        /// Since when.
        since: Ms,
        /// Attempts since then.
        attempts: u32,
    },
    /// Connected.
    Connected {
        /// Counts connections since the observer started. herdd can't tell a reconnect from a
        /// herdr restart by the connection: a binding from before it is current only once
        /// herdr lists its terminal again ([`ObserverHandle::terminals`]).
        lifetime: u64,
        /// Since when.
        since: Ms,
        /// Within the reconnect grace.
        in_grace: bool,
    },
}

struct Inner {
    store: Store,
    clock: Arc<dyn Clock>,
    status: watch::Sender<HerdrStatus>,
    client: Mutex<Option<Client>>,
    caps: Mutex<Option<Capabilities>>,
    agents: Mutex<Arc<Vec<AgentInfo>>>,
    terminals: Mutex<Arc<BTreeSet<String>>>,
    layout: Mutex<Option<Arc<SnapshotLayout>>>,
    polls: watch::Sender<u64>,
    hints: Mutex<Vec<(String, String)>>,
    harness_of_kind: Mutex<BTreeMap<String, String>>,
    resync: Notify,
    stop: watch::Sender<bool>,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// Starts observation.
pub struct Observer;

impl Observer {
    /// Spawns the observation loop on the current tokio runtime. `cfg` = `None`: no herdr.
    pub fn spawn(
        store: Store,
        clock: Arc<dyn Clock>,
        cfg: watch::Receiver<Option<ObserveConfig>>,
    ) -> ObserverHandle {
        let (status, _) = watch::channel(HerdrStatus::Off);
        let (polls, _) = watch::channel(0u64);
        let (stop, _) = watch::channel(false);
        let inner = Arc::new(Inner {
            store,
            clock,
            status,
            client: Mutex::new(None),
            caps: Mutex::new(None),
            agents: Mutex::new(Arc::new(Vec::new())),
            terminals: Mutex::new(Arc::default()),
            layout: Mutex::new(None),
            polls,
            hints: Mutex::new(Vec::new()),
            harness_of_kind: Mutex::new(BTreeMap::new()),
            resync: Notify::new(),
            stop,
            task: Mutex::new(None),
        });
        let task = tokio::spawn(main_loop(inner.clone(), cfg));
        *lock(&inner.task) = Some(task);
        ObserverHandle { inner }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A handle on the running observer. Cheap to clone.
#[derive(Clone)]
pub struct ObserverHandle {
    inner: Arc<Inner>,
}

impl ObserverHandle {
    /// The connection state now.
    pub fn status(&self) -> HerdrStatus {
        self.inner.status.borrow().clone()
    }
    /// Follows the connection state.
    pub fn watch_status(&self) -> watch::Receiver<HerdrStatus> {
        self.inner.status.subscribe()
    }
    /// The client, only while connected.
    pub fn client(&self) -> Option<Client> {
        match self.status() {
            HerdrStatus::Connected { .. } => lock(&self.inner.client).clone(),
            _ => None,
        }
    }
    /// herdr's capabilities from the last probe.
    pub fn capabilities(&self) -> Option<Capabilities> {
        lock(&self.inner.caps).clone()
    }
    /// The last `agent.list`.
    pub fn agents(&self) -> Arc<Vec<AgentInfo>> {
        lock(&self.inner.agents).clone()
    }
    /// The terminal ids herdr has listed, as an agent's or a pane's, since herdd connected to
    /// it; empty while not connected. herdr gives every terminal it opens a new id, also each
    /// pane it brings back after a restart, and never gives an id out again. So a row bound to
    /// one of these terminals is bound in the herdr lifetime that answers (data.md section 5),
    /// however long before the connection herd bound it.
    pub fn terminals(&self) -> Arc<BTreeSet<String>> {
        match self.status() {
            HerdrStatus::Connected { .. } => lock(&self.inner.terminals).clone(),
            _ => Arc::default(),
        }
    }
    /// The geometry of the last snapshot, only while connected.
    pub fn layout(&self) -> Option<Arc<SnapshotLayout>> {
        match self.status() {
            HerdrStatus::Connected { .. } => lock(&self.inner.layout).clone(),
            _ => None,
        }
    }
    /// Counter of completed, applied polls and snapshots.
    pub fn polls(&self) -> watch::Receiver<u64> {
        self.inner.polls.subscribe()
    }
    /// Read `session.snapshot` and reconcile now.
    pub fn resync(&self) {
        self.inner.resync.notify_one();
    }
    /// Order 2b: a call from `pane` named the unbound session `session_id`; applied at the
    /// next snapshot.
    pub fn hint_rebind(&self, session_id: &str, pane_id: &str) {
        let mut h = lock(&self.inner.hints);
        if !h.iter().any(|(s, p)| s == session_id && p == pane_id) {
            h.push((session_id.to_string(), pane_id.to_string()));
        }
        drop(h);
        self.resync();
    }
    /// Whether the last poll lists an agent of `harness` in `pane_id`.
    pub fn agent_in_pane(&self, pane_id: &str, harness: &str) -> bool {
        let map = lock(&self.inner.harness_of_kind).clone();
        self.agents()
            .iter()
            .any(|a| a.pane_id == pane_id && harness_of(&map, a) == harness)
    }
    /// The agent the last poll lists on `terminal`, with the harness its kind maps to
    /// (`unknown` for an agent without a kind).
    pub fn agent_on(&self, terminal: &str) -> Option<(AgentInfo, String)> {
        let map = lock(&self.inner.harness_of_kind).clone();
        self.agents()
            .iter()
            .find(|a| a.terminal_id == terminal)
            .map(|a| (a.clone(), harness_of(&map, a)))
    }
    /// Stops the loop and waits for it.
    pub async fn stop(self) {
        let _ = self.inner.stop.send(true);
        let task = lock(&self.inner.task).take();
        if let Some(t) = task {
            let _ = t.await;
        }
    }
}

fn harness_of(map: &BTreeMap<String, String>, a: &AgentInfo) -> String {
    let kind = a.agent.clone().unwrap_or_default();
    map.get(&kind).cloned().unwrap_or(if kind.is_empty() {
        "unknown".to_string()
    } else {
        kind
    })
}

/// herdr lists the agent without a kind.
fn no_kind(a: &AgentInfo) -> bool {
    a.agent.as_deref().is_none_or(str::is_empty)
}

fn status_of(s: &AgentStatus) -> SessionStatus {
    match s {
        AgentStatus::Idle => SessionStatus::Idle,
        AgentStatus::Working => SessionStatus::Working,
        AgentStatus::Blocked => SessionStatus::Blocked,
        AgentStatus::Done => SessionStatus::Done,
        _ => SessionStatus::Unknown,
    }
}

async fn main_loop(inner: Arc<Inner>, mut cfg_rx: watch::Receiver<Option<ObserveConfig>>) {
    let mut stop_rx = inner.stop.subscribe();
    let mut lifetime = 0u64;
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let cfg = cfg_rx.borrow_and_update().clone();
        match cfg {
            None => {
                inner.status.send_replace(HerdrStatus::Off);
                *lock(&inner.client) = None;
                tokio::select! {
                    r = cfg_rx.changed() => if r.is_err() { break },
                    _ = stop_rx.changed() => {}
                }
            }
            Some(cfg) => {
                *lock(&inner.harness_of_kind) = cfg.harness_of_kind.clone();
                let ended =
                    run_target(&inner, &cfg, &mut lifetime, &mut cfg_rx, &mut stop_rx).await;
                if ended {
                    break;
                }
            }
        }
    }
    inner.status.send_replace(HerdrStatus::Off);
    *lock(&inner.client) = None;
}

/// What the subscription says.
enum Sig {
    /// Something changed or a subscription was made: read a snapshot.
    Snapshot,
    /// The subscription ended: herdr went away (a stop and a restart look the same).
    Lost,
}

struct Conn {
    lifetime_started_at: Ms,
    grace_until: Ms,
    signals: mpsc::UnboundedReceiver<Sig>,
    subscriber: JoinHandle<()>,
}

/// Runs against one config. Returns true when the observer stops or the config channel
/// closed, false when the config changed.
async fn run_target(
    inner: &Arc<Inner>,
    cfg: &ObserveConfig,
    lifetime: &mut u64,
    cfg_rx: &mut watch::Receiver<Option<ObserveConfig>>,
    stop_rx: &mut watch::Receiver<bool>,
) -> bool {
    let client = Client::with_config(
        cfg.socket.clone(),
        ClientConfig {
            connect_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_secs(3),
            id_prefix: "herdd".to_string(),
            ..ClientConfig::default()
        },
    );
    let mut conn: Option<Conn> = None;
    let mut attempts = 0u32;
    let mut since = inner.clock.now_ms();
    let mut backoff = Duration::from_millis(200);
    let mut misses: HashMap<String, u32> = HashMap::new();
    let mut skipped_noticed = false;
    let mut next_poll = tokio::time::Instant::now();
    loop {
        if conn.is_none() {
            match client.probe().await {
                Ok(caps) => {
                    *lifetime += 1;
                    let now = inner.clock.now_ms();
                    *lock(&inner.terminals) = Arc::default();
                    *lock(&inner.caps) = Some(caps);
                    *lock(&inner.client) = Some(client.clone());
                    let lt = *lifetime;
                    let _ = inner
                        .store
                        .write(Origin::herdd(), move |tx| {
                            tx.append_event(
                                EventDraft::new(EventKind::HerdrConnected)
                                    .field("why", "connected")
                                    .field("lifetime", lt),
                            )?;
                            // data.md section 5: statuses are unknown during the reconnect
                            // grace (the stored ones belong to an earlier herdr lifetime).
                            unknown_statuses(tx)
                        })
                        .await;
                    let (sig_tx, sig_rx) = mpsc::unbounded_channel();
                    let sub_client = client.clone();
                    let subscriber = tokio::spawn(async move {
                        let mut sub = Subscriber::new(sub_client, Subscription::all_lifecycle());
                        loop {
                            let sig = match sub.next().await {
                                Ok(Signal::Subscribed { .. }) | Ok(Signal::Event(_)) => {
                                    Sig::Snapshot
                                }
                                Ok(Signal::Lost(_)) => Sig::Lost,
                                Err(_) => {
                                    tokio::time::sleep(Duration::from_millis(500)).await;
                                    continue;
                                }
                            };
                            if sig_tx.send(sig).is_err() {
                                break;
                            }
                        }
                    });
                    conn = Some(Conn {
                        lifetime_started_at: now,
                        grace_until: now + cfg.reconnect_grace.as_millis() as i64,
                        signals: sig_rx,
                        subscriber,
                    });
                    inner.status.send_replace(HerdrStatus::Connected {
                        lifetime: lt,
                        since: now,
                        in_grace: !cfg.reconnect_grace.is_zero(),
                    });
                    attempts = 0;
                    backoff = Duration::from_millis(200);
                    misses.clear();
                    // The snapshot after every connect: the terminals herdr lists now tell a
                    // reconnect (herd's terminals are there) from a herdr restart (none is).
                    if let Some(c) = &conn {
                        if snapshot(inner, &client, cfg, c, &mut misses, &mut skipped_noticed)
                            .await
                            .is_err()
                        {
                            lose(inner, &mut conn).await;
                            since = inner.clock.now_ms();
                            continue;
                        }
                    }
                    next_poll = tokio::time::Instant::now() + cfg.poll;
                }
                Err(_) => {
                    attempts += 1;
                    inner
                        .status
                        .send_replace(HerdrStatus::Unreachable { since, attempts });
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        r = cfg_rx.changed() => { return r.is_err(); }
                        _ = stop_rx.changed() => { return true; }
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
            }
        }
        let Some(c) = conn.as_mut() else { continue };
        // Leave the grace when it ends.
        let now = inner.clock.now_ms();
        let current = inner.status.borrow().clone();
        if let HerdrStatus::Connected {
            lifetime: lt,
            since: s,
            in_grace: true,
        } = current
        {
            if now >= c.grace_until {
                inner.status.send_replace(HerdrStatus::Connected {
                    lifetime: lt,
                    since: s,
                    in_grace: false,
                });
            }
        }
        enum Wake {
            Poll,
            Snapshot,
            Lost,
        }
        let wake = tokio::select! {
            _ = tokio::time::sleep_until(next_poll) => Wake::Poll,
            Some(sig) = c.signals.recv() => match sig {
                Sig::Snapshot => Wake::Snapshot,
                Sig::Lost => Wake::Lost,
            },
            _ = inner.resync.notified() => Wake::Snapshot,
            r = cfg_rx.changed() => {
                teardown(inner, &mut conn);
                return r.is_err();
            }
            _ = stop_rx.changed() => {
                teardown(inner, &mut conn);
                return true;
            }
        };
        let c = conn.as_ref().expect("connected");
        let result = match wake {
            Wake::Poll => {
                next_poll = tokio::time::Instant::now() + cfg.poll;
                poll(inner, &client, cfg, c, &mut misses, &mut skipped_noticed).await
            }
            Wake::Snapshot => {
                // Drain queued snapshot requests: one read covers them, unless one says lost.
                let c = conn.as_mut().expect("connected");
                let mut lost = false;
                while let Ok(sig) = c.signals.try_recv() {
                    lost |= matches!(sig, Sig::Lost);
                }
                if lost {
                    Err(true)
                } else {
                    let c = conn.as_ref().expect("connected");
                    snapshot(inner, &client, cfg, c, &mut misses, &mut skipped_noticed).await
                }
            }
            Wake::Lost => Err(true),
        };
        if let Err(lost) = result {
            if lost {
                lose(inner, &mut conn).await;
                since = inner.clock.now_ms();
                attempts = 0;
                inner
                    .status
                    .send_replace(HerdrStatus::Unreachable { since, attempts });
            }
        }
    }
}

fn teardown(inner: &Inner, conn: &mut Option<Conn>) {
    if let Some(c) = conn.take() {
        c.subscriber.abort();
    }
    *lock(&inner.client) = None;
    *lock(&inner.layout) = None;
    *lock(&inner.terminals) = Arc::default();
}

/// herdr went away: one `herdr.lost`, statuses `unknown` (a report-blocked session stays
/// `blocked`).
async fn lose(inner: &Inner, conn: &mut Option<Conn>) {
    teardown(inner, conn);
    *lock(&inner.agents) = Arc::new(Vec::new());
    let _ = inner
        .store
        .write(Origin::herdd(), move |tx| {
            tx.append_event(EventDraft::new(EventKind::HerdrLost).field("why", "no answer"))?;
            unknown_statuses(tx)
        })
        .await;
}

/// Every live session's status becomes `unknown`, except a report-blocked one.
fn unknown_statuses(tx: &mut Tx<'_>) -> herd_store::Result<()> {
    let live = tx.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    for s in live {
        let report_blocked = tx.open_blocked(&s.id)?.is_some_and(held_by_report);
        if !report_blocked && s.status != SessionStatus::Unknown {
            tx.set_session_status(&s.id, SessionStatus::Unknown, None, None)?;
        }
    }
    Ok(())
}

/// A blocked incident from a report or from `herd ask`: it holds the session
/// `blocked` until herdr says `working`.
fn held_by_report(i: herd_store::model::Incident) -> bool {
    i.source_is(IncidentSource::Report) || i.source_is(IncidentSource::Ask)
}

fn is_lost(e: &herdr_client::Error) -> bool {
    e.is_server_unavailable()
        || e.is_outcome_unknown()
        || matches!(e, herdr_client::Error::Connect { .. })
}

/// Each row's status and when it was set, by session id.
type Before = HashMap<String, (SessionStatus, Option<Ms>)>;

/// The statuses of the rows a pass may write, read right before herd asks herdr. herdr's
/// answer is no newer than the question, and the executor and the hooks write statuses too:
/// the executor sees the agent start the turn it typed (`working`) while the question is on
/// its way, and a pass that then wrote the older `idle` would rest the row during the turn.
/// So a row whose status changed since this read takes nothing from the answer; the next
/// pass reads herdr again. A failed read gives an empty map: every row takes the answer.
async fn statuses_before(inner: &Inner) -> Before {
    inner
        .store
        .read(|v| {
            v.sessions(&SessionFilter {
                states: vec![
                    SessionState::Starting,
                    SessionState::Live,
                    SessionState::Lost,
                ],
                ..SessionFilter::default()
            })
        })
        .await
        .map(|rows| {
            rows.into_iter()
                .map(|s| (s.id, (s.status, s.status_at)))
                .collect()
        })
        .unwrap_or_default()
}

/// Err(true): herdr is gone. Err(false): this read failed otherwise.
async fn poll(
    inner: &Arc<Inner>,
    client: &Client,
    cfg: &ObserveConfig,
    c: &Conn,
    misses: &mut HashMap<String, u32>,
    skipped_noticed: &mut bool,
) -> Result<(), bool> {
    let before = statuses_before(inner).await;
    let rows = client.agent_list().await.map_err(|e| is_lost(&e))?;
    apply(
        inner,
        cfg,
        c,
        rows.items,
        rows.skipped.len(),
        Vec::new(),
        before,
        misses,
        skipped_noticed,
    )
    .await;
    Ok(())
}

async fn snapshot(
    inner: &Arc<Inner>,
    client: &Client,
    cfg: &ObserveConfig,
    c: &Conn,
    misses: &mut HashMap<String, u32>,
    skipped_noticed: &mut bool,
) -> Result<(), bool> {
    let before = statuses_before(inner).await;
    let mut snap = client.session_snapshot().await.map_err(|e| is_lost(&e))?;
    note_terminals(
        inner,
        snap.panes.items.iter().map(|p| p.terminal_id.as_str()),
    );
    *lock(&inner.layout) = Some(Arc::new(SnapshotLayout {
        at: inner.clock.now_ms(),
        workspaces: std::mem::take(&mut snap.workspaces.items),
        tabs: std::mem::take(&mut snap.tabs.items),
        panes: snap.panes.items.clone(),
        layouts: std::mem::take(&mut snap.layouts.items),
    }));
    let dead: Vec<String> = snap
        .panes
        .items
        .iter()
        .filter(|p| p.restore_error.is_some())
        .map(|p| p.pane_id.clone())
        .collect();
    let skipped = snap.agents.skipped.len();
    apply(
        inner,
        cfg,
        c,
        snap.agents.items,
        skipped,
        dead,
        before,
        misses,
        skipped_noticed,
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn apply(
    inner: &Arc<Inner>,
    cfg: &ObserveConfig,
    c: &Conn,
    agents: Vec<AgentInfo>,
    skipped: usize,
    dead_panes: Vec<String>,
    before: Before,
    misses: &mut HashMap<String, u32>,
    skipped_noticed: &mut bool,
) {
    *lock(&inner.agents) = Arc::new(agents.clone());
    let listed = note_terminals(inner, agents.iter().map(|a| a.terminal_id.as_str()));
    let now = inner.clock.now_ms();
    let pass = Pass {
        agents,
        skipped,
        dead_panes,
        lifetime_started_at: c.lifetime_started_at,
        listed,
        in_grace: now < c.grace_until,
        hints: std::mem::take(&mut *lock(&inner.hints)),
        harness_of_kind: cfg.harness_of_kind.clone(),
        start_window_ms: cfg.start_window.as_millis() as i64,
        gone_after: cfg.gone_after_misses.max(1),
        idle_stuck_ms: cfg.idle_stuck.as_millis() as i64,
        misses: std::mem::take(misses),
        notice_skipped: skipped > 0 && !*skipped_noticed,
        before,
    };
    let hints_back = pass.hints.clone();
    let res = inner
        .store
        .write(Origin::herdd(), move |tx| reconcile(tx, pass))
        .await;
    match res {
        Ok(out) => {
            *misses = out.misses;
            if skipped > 0 {
                *skipped_noticed = true;
            }
            // Hints not used yet stay for the next pass.
            let mut h = lock(&inner.hints);
            for hint in out.unused_hints {
                if !h.contains(&hint) {
                    h.push(hint);
                }
            }
        }
        Err(_) => {
            let mut h = lock(&inner.hints);
            for hint in hints_back {
                if !h.contains(&hint) {
                    h.push(hint);
                }
            }
        }
    }
    inner.polls.send_modify(|n| *n += 1);
}

/// Adds the terminal ids herdr just listed to the ones it listed since herdd connected, and
/// returns them all ([`ObserverHandle::terminals`]).
fn note_terminals<'a>(inner: &Inner, ids: impl Iterator<Item = &'a str>) -> Arc<BTreeSet<String>> {
    let mut known = lock(&inner.terminals);
    let new: Vec<&str> = ids.filter(|t| !known.contains(*t)).collect();
    if !new.is_empty() {
        let mut all = BTreeSet::clone(&known);
        all.extend(new.into_iter().map(str::to_string));
        *known = Arc::new(all);
    }
    known.clone()
}

struct Pass {
    agents: Vec<AgentInfo>,
    skipped: usize,
    dead_panes: Vec<String>,
    lifetime_started_at: Ms,
    /// The terminal ids herdr listed since herdd connected, this pass's included.
    listed: Arc<BTreeSet<String>>,
    in_grace: bool,
    hints: Vec<(String, String)>,
    harness_of_kind: BTreeMap<String, String>,
    start_window_ms: i64,
    gone_after: u32,
    idle_stuck_ms: i64,
    misses: HashMap<String, u32>,
    notice_skipped: bool,
    /// The rows' statuses before herdr was asked ([`statuses_before`]).
    before: Before,
}

struct PassOut {
    misses: HashMap<String, u32>,
    unused_hints: Vec<(String, String)>,
}

impl Pass {
    /// The row is bound in the herdr lifetime that answers (data.md section 5): herd bound it
    /// since herdd connected, or herdr listed its terminal since then. herdr never gives a
    /// terminal id out again, so a listed terminal is this herdr's, and a herdd restart or a
    /// reconnect keeps the binding; after a herdr restart no stored terminal is listed.
    fn this_lifetime(&self, s: &Session) -> bool {
        s.bound_at.is_some_and(|b| b >= self.lifetime_started_at)
            || s.terminal_id
                .as_ref()
                .is_some_and(|t| self.listed.contains(t))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Order {
    One,
    Two,
    TwoB,
    TwoC,
    Three,
}

fn notice(tx: &mut Tx<'_>, subject: Subject, kind: &str, text: String) -> herd_store::Result<()> {
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .subject(subject)
            .field("kind", kind)
            .field("text", text),
    )
    .map(drop)
}

fn session_subject(s: &Session) -> String {
    format!("session:{}", s.id)
}

/// Another agent holds the terminal of a row herd started: the agent herd started is gone.
/// The row ends `lost` (its terminal is cleared, so the new agent gets a row of its own),
/// with a notice and, for a managed row, `session.gone`.
fn replaced(tx: &mut Tx<'_>, s: &Session, a: &AgentInfo) -> herd_store::Result<()> {
    tx.end_session(
        &s.id,
        SessionEnd::Lost,
        "another agent holds the session's terminal",
    )?;
    notice(
        tx,
        Subject::session(&s.id),
        "replaced",
        format!(
            "session {}: pane {} now holds another agent ({:?}, kind {:?}) than the one herd \
             started ({:?}); herd no longer reads, types into or closes it",
            s.id, a.pane_id, a.name, a.agent, s.name
        ),
    )?;
    if s.role.is_some() {
        let head = s.bound_at.unwrap_or(s.created_at).to_string();
        tx.open_incident(
            IncidentKind::SessionGone,
            &session_subject(s),
            &head,
            Subject::session(&s.id),
            IncidentSource::Herd,
        )?;
    }
    Ok(())
}

/// Order 3 (data.md section 5): the agent herd started for a `starting` row whose start got
/// no answer. It must be the row's name and harness, in the very pane herd created for that
/// start and in the terminal herdr gave that pane (`placed`, from `Tx::place_session`), the
/// placement written in this herdr lifetime (`lifetime_started_at`), and the row created
/// after `created_after` (the start window). A name alone never matches: the owner may run an
/// agent of the same name in a pane of their own. The pane alone never matches either: the
/// owner may start an agent of their own in herd's pane, and herdr gives a closed pane's id
/// to the next pane it opens (with another terminal). Only a `starting` row is ever taken:
/// a `lost` row found again is a restore (order 2c), never herd's own agent.
fn order_three(
    s: &Session,
    a: &AgentInfo,
    harness: &str,
    placed: Option<&str>,
    lifetime_started_at: Ms,
    created_after: Ms,
) -> bool {
    s.state == SessionState::Starting
        && s.terminal_id.is_none()
        && s.name.is_some()
        && s.name == a.name
        && s.harness == harness
        && s.pane_id.as_deref() == Some(a.pane_id.as_str())
        && placed == Some(a.terminal_id.as_str())
        && s.bound_at.is_some_and(|b| b >= lifetime_started_at)
        && s.created_at >= created_after
}

/// One pass of matching and reconcile, in one transaction.
fn reconcile(tx: &mut Tx<'_>, mut pass: Pass) -> herd_store::Result<PassOut> {
    let now = tx.now();
    let sessions = tx.sessions(&SessionFilter {
        states: vec![
            SessionState::Starting,
            SessionState::Live,
            SessionState::Lost,
        ],
        ..SessionFilter::default()
    })?;
    let mut in_flight: HashSet<String> = HashSet::new();
    // Live rows the executor is closing right now: never counted absent here.
    let mut closing: HashSet<String> = HashSet::new();
    for s in &sessions {
        if s.state == SessionState::Starting && tx.start_in_flight(&s.id)? {
            in_flight.insert(s.id.clone());
        }
        if s.state == SessionState::Live && tx.close_running(&s.id)? {
            closing.insert(s.id.clone());
        }
    }
    // The terminal of the pane herd created for each starting row (order 3).
    let mut placed: HashMap<String, String> = HashMap::new();
    for s in &sessions {
        if let Some(t) = tx.placed_terminal(&s.id)? {
            placed.insert(s.id.clone(), t);
        }
    }
    let mut matched: HashSet<String> = HashSet::new();
    let mut used_hints: HashSet<(String, String)> = HashSet::new();
    // data.md section 5: order 1 never un-binds a session that order 2 or 2b still matches.
    // Which agent order 2 or 2b would give each session, before any agent takes one.
    let mut held_by: HashMap<String, usize> = HashMap::new();
    for (i, a) in pass.agents.iter().enumerate() {
        let harness = harness_of(&pass.harness_of_kind, a);
        for s in &sessions {
            let two =
                s.terminal_id.as_deref() == Some(a.terminal_id.as_str()) && pass.this_lifetime(s);
            let two_b = s.terminal_id.is_none()
                && s.harness == harness
                && pass
                    .hints
                    .iter()
                    .any(|(sid, p)| sid == &s.id && p == &a.pane_id);
            if two || two_b {
                held_by.entry(s.id.clone()).or_insert(i);
            }
        }
    }
    for (i, a) in pass.agents.iter().enumerate() {
        let harness = harness_of(&pass.harness_of_kind, a);
        let free = |s: &&Session| !matched.contains(&s.id) && !in_flight.contains(&s.id);
        let mut found: Option<(Order, Session)> = None;
        // Order 1: herdr's agent session reference.
        if let Some(r) = &a.agent_session {
            found = sessions
                .iter()
                .filter(free)
                .filter(|s| held_by.get(&s.id).is_none_or(|j| *j == i))
                .find(|s| {
                    s.harness == harness
                        && match r.kind {
                            AgentSessionRefKind::Id => {
                                s.harness_session_id.as_deref() == Some(r.value.as_str())
                            }
                            AgentSessionRefKind::Path => {
                                s.harness_session_path.as_deref() == Some(r.value.as_str())
                            }
                            _ => false,
                        }
                })
                .map(|s| (Order::One, s.clone()));
        }
        // Order 2: the terminal, within this herdr lifetime only.
        if found.is_none() {
            found = sessions
                .iter()
                .filter(free)
                .find(|s| {
                    s.terminal_id.as_deref() == Some(a.terminal_id.as_str())
                        && pass.this_lifetime(s)
                })
                .map(|s| (Order::Two, s.clone()));
        }
        // Order 2b: a call from this pane named an unbound session.
        if found.is_none() {
            found = sessions
                .iter()
                .filter(free)
                .find(|s| {
                    s.terminal_id.is_none()
                        && s.harness == harness
                        && pass
                            .hints
                            .iter()
                            .any(|(sid, p)| sid == &s.id && p == &a.pane_id)
                })
                .map(|s| (Order::TwoB, s.clone()));
            if let Some((_, s)) = &found {
                used_hints.insert((s.id.clone(), a.pane_id.clone()));
            }
        }
        // Order 2c: the stored pane, for a session bound before this lifetime or lost.
        if found.is_none() {
            found = sessions
                .iter()
                .filter(free)
                .filter(|s| {
                    let stale = s.state == SessionState::Live
                        && s.bound_at.is_some()
                        && !pass.this_lifetime(s);
                    (stale || s.state == SessionState::Lost)
                        && s.pane_id.as_deref() == Some(a.pane_id.as_str())
                        && s.harness == harness
                })
                .max_by_key(|s| s.bound_at.unwrap_or(0))
                .map(|s| (Order::TwoC, s.clone()));
        }
        // Order 3: a start herd issued, once its command ended, within the window
        // ([`order_three`]).
        if found.is_none() {
            found = sessions
                .iter()
                .filter(free)
                .find(|s| {
                    order_three(
                        s,
                        a,
                        &harness,
                        placed.get(&s.id).map(String::as_str),
                        pass.lifetime_started_at,
                        now - pass.start_window_ms,
                    )
                })
                .map(|s| (Order::Three, s.clone()));
        }
        // A row herd started keeps its binding only while the agent in its terminal is the
        // one herd started: herdr keeps a pane's terminal when its agent exits, so another
        // agent started in herd's pane holds the same terminal. Its name or kind differs:
        // the row ends `lost` with a notice, and the agent is seen as a new, unmanaged one.
        // herdr lists Codex 0.154.0 with its name and no kind while it starts and while it
        // shuts down: an agent with no kind, the row's
        // exact name, in the row's pane and terminal, bound in this herdr lifetime, is the
        // row's agent; a kind that shows up must be the row's harness.
        if let Some((_, s)) = &found {
            let unchanged = s.state == SessionState::Live
                && s.terminal_id.as_deref() == Some(a.terminal_id.as_str())
                && s.pane_id.as_deref() == Some(a.pane_id.as_str());
            let kind_ok = s.harness == harness || no_kind(a) && pass.this_lifetime(s);
            let same = s.name.is_some() && s.name == a.name && kind_ok;
            if unchanged && !same && tx.bound_by_herd(&s.id)? {
                matched.insert(s.id.clone());
                replaced(tx, s, a)?;
                found = None;
            }
        }
        let session = match found {
            Some((order, s)) => {
                matched.insert(s.id.clone());
                let moved = s.state != SessionState::Live
                    || s.terminal_id.as_deref() != Some(a.terminal_id.as_str())
                    || s.pane_id.as_deref() != Some(a.pane_id.as_str());
                if moved {
                    let restored = order != Order::Three;
                    match tx.bind_session(&s.id, &a.terminal_id, &a.pane_id, restored) {
                        Ok(b) => {
                            // data.md section 4: a worker that became live runs its item,
                            // whatever became of the command that started it.
                            tx.start_item_run(&b.id, None)?;
                            if restored && b.role.is_some() {
                                notice(
                                    tx,
                                    Subject::session(&b.id),
                                    "restored",
                                    format!(
                                        "session {} was restored without herd's flags; \
                                         session.restart gives it herd's argv again",
                                        b.id
                                    ),
                                )?;
                            }
                            b
                        }
                        Err(herd_store::Error::Precondition { .. }) => continue,
                        Err(e) => return Err(e),
                    }
                } else {
                    s
                }
            }
            None => {
                // An agent the executor is starting right now is the executor's.
                let owned = sessions.iter().any(|s| {
                    in_flight.contains(&s.id)
                        && (s.name.is_some() && s.name == a.name
                            || s.pane_id.as_deref() == Some(a.pane_id.as_str()))
                });
                if owned {
                    continue;
                }
                // herd's agent for a start that got no answer, still without a kind: order 3
                // binds it once its kind shows (and only if it is the row's harness); until
                // then it is neither bound nor taken for a new agent.
                let starting = no_kind(a)
                    && sessions.iter().any(|s| {
                        order_three(
                            s,
                            a,
                            &s.harness,
                            placed.get(&s.id).map(String::as_str),
                            pass.lifetime_started_at,
                            now - pass.start_window_ms,
                        )
                    });
                if starting {
                    continue;
                }
                if tx.session_by_terminal(&a.terminal_id)?.is_some() {
                    continue;
                }
                let mut new = NewSession::new(harness.clone(), None);
                new.name = a.name.clone();
                new.cwd = a.cwd.clone();
                let created = tx.create_session(new)?;
                matched.insert(created.id.clone());
                tx.bind_session(&created.id, &a.terminal_id, &a.pane_id, false)?
            }
        };
        if !pass.in_grace {
            let closing = closing.contains(&session.id);
            apply_status(tx, &session, a, closing, pass.before.get(&session.id))?;
        }
    }
    // Absence and dead panes count only on complete answers, outside the grace (rows
    // herdr could not describe make the whole pass incomplete).
    if pass.notice_skipped {
        notice(
            tx,
            Subject::none(),
            "skipped_rows",
            format!(
                "herdr listed {} agent rows herd could not read; absence is not counted while \
                 that lasts",
                pass.skipped
            ),
        )?;
    }
    let mut misses = std::mem::take(&mut pass.misses);
    if !pass.in_grace && pass.skipped == 0 {
        for s in &sessions {
            if matched.contains(&s.id) || in_flight.contains(&s.id) || closing.contains(&s.id) {
                misses.remove(&s.id);
                continue;
            }
            match s.state {
                SessionState::Live => {
                    let dead = s
                        .pane_id
                        .as_ref()
                        .is_some_and(|p| pass.dead_panes.contains(p));
                    let n = misses.entry(s.id.clone()).or_insert(0);
                    *n += 1;
                    if *n >= pass.gone_after || dead {
                        misses.remove(&s.id);
                        tx.end_session(&s.id, SessionEnd::Lost, "absent from herdr")?;
                        if s.role.is_some() {
                            let head = s.bound_at.unwrap_or(s.created_at).to_string();
                            tx.open_incident(
                                IncidentKind::SessionGone,
                                &session_subject(s),
                                &head,
                                Subject::session(&s.id),
                                IncidentSource::Herd,
                            )?;
                        }
                    }
                }
                SessionState::Starting if now - s.created_at > pass.start_window_ms => {
                    tx.end_session(&s.id, SessionEnd::Lost, "never seen after its start")?;
                    tx.open_incident(
                        IncidentKind::SessionGone,
                        &session_subject(s),
                        &s.created_at.to_string(),
                        Subject::session(&s.id),
                        IncidentSource::Herd,
                    )?;
                }
                _ => {}
            }
        }
    }
    if !pass.in_grace {
        signals(tx, now, pass.idle_stuck_ms)?;
    }
    let unused_hints = pass
        .hints
        .into_iter()
        .filter(|h| !used_hints.contains(h))
        .collect();
    Ok(PassOut {
        misses,
        unused_hints,
    })
}

/// When the clock of `session.idle_stuck` last started for a session: its last milestone,
/// its last finished turn, or its start (herd's last binding of it, else the row's
/// creation), whichever is latest. Only progress moves it; a status change does not.
fn stuck_since(s: &Session) -> Ms {
    [s.last_milestone_at, s.last_turn_done_at, s.bound_at]
        .into_iter()
        .flatten()
        .fold(s.created_at, Ms::max)
}

/// The signals herd opens from its own rows (data.md section 6), after each pass:
///
/// - `session.idle_stuck`: a live worker herd started is resting, its item is `running` or
///   `draft`, and `idle_stuck_ms` have passed since [`stuck_since`]. `head` is that time, so
///   one stretch without progress is one incident, whatever the status does meanwhile:
///   resting, working and resting again opens nothing new. Closed by progress since it
///   opened (a milestone or a finished turn), when the item leaves `running` and `draft`,
///   or when the session ends. A status change alone closes nothing, so after a nudge and
///   one more turn without a milestone the next incident needs the whole limit again.
/// - `report.missing`: an item is `done`, its worker is live, and the item has no report;
///   subject `item:<id>`, `head` empty (once ever). Closed when a report is filed or the
///   worker ends.
pub fn signals(tx: &mut Tx<'_>, now: Ms, idle_stuck_ms: i64) -> herd_store::Result<()> {
    use herd_protocol::{ItemState, Role};
    let open = tx.open_incidents()?;
    // Close what no longer holds.
    for i in &open {
        let session = match &i.session_id {
            Some(sid) => tx.session(sid)?,
            None => None,
        };
        let item = match &i.item_id {
            Some(id) => tx.item(id)?,
            None => None,
        };
        let close = if i.kind == IncidentKind::SessionIdleStuck.as_str() {
            match (&session, &item) {
                (Some(s), Some(it)) => {
                    s.state != SessionState::Live
                        || s.last_milestone_at.is_some_and(|m| m >= i.opened_at)
                        || s.last_turn_done_at.is_some_and(|t| t >= i.opened_at)
                        || !matches!(it.state, ItemState::Running | ItemState::Draft)
                }
                _ => true,
            }
        } else if i.kind == IncidentKind::ReportMissing.as_str() {
            let reported = match &i.item_id {
                Some(id) => !tx.reports(id)?.is_empty(),
                None => true,
            };
            let worker_live = match &i.item_id {
                Some(id) => tx
                    .sessions(&SessionFilter {
                        item: Some(id.clone()),
                        states: vec![SessionState::Live],
                        ..SessionFilter::default()
                    })?
                    .iter()
                    .any(|s| s.role.as_deref() == Some(Role::Worker.as_str())),
                None => false,
            };
            reported || !worker_live
        } else {
            false
        };
        if close {
            tx.close_incident(i.id)?;
        }
    }
    let live = tx.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    for s in live {
        if s.role.as_deref() != Some(Role::Worker.as_str()) || !tx.bound_by_herd(&s.id)? {
            continue;
        }
        let Some(item_id) = s.item_id.clone() else {
            continue;
        };
        let Some(item) = tx.item(&item_id)? else {
            continue;
        };
        let subject = session_subject(&s);
        if s.status.is_resting() && matches!(item.state, ItemState::Running | ItemState::Draft) {
            let since = stuck_since(&s);
            let already = tx
                .open_incidents()?
                .iter()
                .any(|i| i.kind == IncidentKind::SessionIdleStuck.as_str() && i.subject == subject);
            if now - since >= idle_stuck_ms && !already {
                let head = since.to_string();
                tx.open_incident(
                    IncidentKind::SessionIdleStuck,
                    &subject,
                    &head,
                    Subject::session(&s.id),
                    IncidentSource::Herd,
                )?;
            }
        }
        if item.state == ItemState::Done && tx.reports(&item_id)?.is_empty() {
            tx.open_incident(
                IncidentKind::ReportMissing,
                &format!("item:{item_id}"),
                "",
                Subject::default().with_item(item_id.clone()),
                IncidentSource::Herd,
            )?;
        }
    }
    Ok(())
}

/// herdr's `completion_seq` as the store keeps it: 0 for none (herdr numbers from 1).
fn completion_of(a: &AgentInfo) -> i64 {
    a.completion_seq
        .map_or(0, |n| i64::try_from(n).unwrap_or(i64::MAX))
}

/// Whether the agent row shows a turn that finished since the last reading of `row`.
///
/// herdr gives an agent a `completion_seq` when it comes to rest after it was seen working,
/// and takes it away at the next change of state. So a number that differs from the one herd
/// stored is a finished turn, also one that began and ended between two polls, and the same
/// number again (a reconnect, a herdd restart, `idle` to `done` and back) is not. A row herd
/// has not read since it was bound (`completion_seq` NULL: an agent herd did not start, a
/// session from before herd kept the number) tells nothing with a number in its first
/// reading: that turn finished before herd watched.
///
/// A rest without a number is a finished turn when the stored status is `working`. herdr
/// numbers every rest that follows work, so the number was there and a later change took it
/// away before herd read it (working, idle with a number, unknown, idle). A herdr that
/// reports no number at all (before 0.9.2) is read by this rule alone. The stored status is
/// never older than the connection: every connect sets it to `unknown` first
/// ([`unknown_statuses`]). Any other row without a number is no finished turn: the agent
/// works, or it came to rest without having worked (a start that goes straight to rest, a
/// dialog answered at the start, a status herdr was unsure of).
///
/// herdr's word is not enough for a restored agent, which [`apply_status`] handles before
/// it asks here.
fn turn_finished(row: &Session, reported: i64, new: SessionStatus) -> bool {
    match row.completion_seq {
        Some(stored) if reported > 0 => reported != stored,
        None if reported > 0 => false,
        _ => row.status == SessionStatus::Working && new.is_resting(),
    }
}

/// Writes what one agent row says about its session: herdr's `completion_seq`, the status,
/// and their incidents. `session.turn_done` opens for a finished turn ([`turn_finished`]),
/// one open at a time. `closing`: the row's
/// `session.close` is running, so a turn that ends now is the harness handling the
/// exit line (live smoke, second run: Claude shows `/exit` as a short turn), not a turn
/// that finished: no `session.turn_done` is opened for it.
///
/// A restored agent (a binding herd did not make for its own start, to another terminal
/// than the row had) was started again with its resume command. While it loads its
/// conversation it shows `working`, then it rests, and herdr marks that rest as completed
/// work like any other rest after work; a herdr read by status shows the same. Nothing was
/// done, so the first rest herd reads after such a binding is never a finished turn: the
/// row's `completion_seq` stays NULL until that reading, which is then taken as it is. A
/// pane that only moved keeps its terminal, its agent and the stored number
/// (`Tx::bind_session`), so nothing waits there. An agent herd starts is bound by the
/// executor once it rests, with the number of that rest, so its load is no turn either.
fn apply_status(
    tx: &mut Tx<'_>,
    s: &Session,
    a: &AgentInfo,
    closing: bool,
    before: Option<&(SessionStatus, Option<Ms>)>,
) -> herd_store::Result<()> {
    let new = status_of(&a.agent_status);
    let reported = completion_of(a);
    let Some(row) = tx.session(&s.id)? else {
        return Ok(());
    };
    // The status changed after herd asked herdr: this answer may be older than the change.
    if before.is_some_and(|b| *b != (row.status, row.status_at)) {
        return Ok(());
    }
    let subject = session_subject(s);
    let open: Vec<_> = tx
        .incidents_of(None, Some(&s.id))?
        .into_iter()
        .filter(|i| i.closed_at.is_none())
        .collect();
    // herd's Pi extension reported this turn's model call as failed; herdr's
    // `done` is no finished turn.
    let failed_turn = open
        .iter()
        .any(|i| i.kind == IncidentKind::SessionTurnFailed.as_str());
    // A restored agent herd has not read at rest yet.
    let unread_restore = row.completion_seq.is_none() && tx.bound_restored(&s.id)?;
    let finished =
        !unread_restore && turn_finished(&row, reported, new) && !closing && !failed_turn;
    let wait_for_rest = unread_restore && !new.is_resting();
    if finished || (!wait_for_rest && row.completion_seq != Some(reported)) {
        tx.note_completion(&s.id, reported, finished)?;
    }
    let report_blocked = tx.open_blocked(&s.id)?.is_some_and(held_by_report);
    if report_blocked && new != SessionStatus::Working {
        // A blocked report holds until herdr reports working.
        return Ok(());
    }
    let prev = row.status;
    let prev_at = row.status_at;
    if prev != new {
        tx.set_session_status(&s.id, new, None, None)?;
    }
    if finished && new.is_resting() {
        // A turn herd never saw as `working` leaves the one before it open: close it, so the
        // session has one finished turn at a time.
        for i in &open {
            if i.kind == IncidentKind::SessionTurnDone.as_str() {
                tx.close_incident(i.id)?;
            }
        }
        let head = tx.now().to_string();
        tx.open_incident(
            IncidentKind::SessionTurnDone,
            &subject,
            &head,
            Subject::session(&s.id),
            IncidentSource::Herd,
        )?;
    }
    if prev == new {
        return Ok(());
    }
    if new == SessionStatus::Working {
        for i in &open {
            if i.kind == IncidentKind::SessionTurnDone.as_str()
                || i.kind == IncidentKind::SessionBlocked.as_str()
            {
                tx.close_incident(i.id)?;
            }
            // A failure reported before the session last came to rest belongs to an earlier
            // turn: this one is new (the extension's own `turn_start` report usually closed
            // it already). One reported while it rested may still be this turn's, seen late.
            if i.kind == IncidentKind::SessionTurnFailed.as_str()
                && prev.is_resting()
                && prev_at.is_some_and(|at| i.opened_at <= at)
            {
                tx.close_incident(i.id)?;
            }
        }
    }
    if new == SessionStatus::Blocked {
        let head = tx.now().to_string();
        tx.open_incident(
            IncidentKind::SessionBlocked,
            &subject,
            &head,
            Subject::session(&s.id),
            IncidentSource::Herdr,
        )?;
    } else if prev == SessionStatus::Blocked {
        for i in &open {
            if i.kind == IncidentKind::SessionBlocked.as_str() && i.source_is(IncidentSource::Herdr)
            {
                tx.close_incident(i.id)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

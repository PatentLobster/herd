//! `RealEngines`: herdd's [`herdd::EngineFactory`] over herd-observe and herd-exec.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use herd_exec::{ExecDeps, ExecHandle, ExecTimings, Executor, HerdrAccess};
use herd_observe::SnapshotLayout;
use herd_observe::{HerdrStatus, ObserveConfig, Observer, ObserverHandle};
use herd_profile::policy::ActCheck;
use herd_protocol::act::{CheckCaller, Refusal};
use herd_protocol::types::{LayoutPane, LayoutRect, LayoutSplit, LayoutTab, LayoutWorkspace};
use herd_protocol::CommandKind;
use herdd::term::{ControlFuture, TermControl, TermEvent, TermFrame, TermSize, WatchFuture};
use herdd::{
    CheckFuture, EngineFactory, EngineInput, Engines, ExecutorPort, HerdrLayout, HerdrTarget,
    HerdrView, LevelFuture, ObserverPort, PaneAgent, PeekFuture, RenameFuture,
};
use herdr_client::{AgentInfo, AgentRenameParams, AgentSessionRefKind, Client, PaneReadParams};
use serde_json::{Map, Value};
use tokio::sync::watch;

/// The engines `herd daemon` and the acceptance tests run.
pub struct RealEngines {
    /// Harness versions.
    pub versions: Arc<dyn herd_exec::VersionProbe>,
    /// Composer patterns.
    pub composer: Arc<dyn herd_exec::Composer>,
    /// Placement.
    pub layout: Arc<dyn herd_exec::Layout>,
    /// `wt`.
    pub worktrees: Arc<dyn herd_exec::Worktrees>,
    /// Absolute path of the herd binary.
    pub herd_exe: PathBuf,
    /// herdd's own `PATH`.
    pub daemon_path: Option<OsString>,
    /// Executor intervals.
    pub exec_timings: ExecTimings,
}

/// The observer's config from the herdr target and the profile (EngineInput only).
fn observe_config(
    target: &Option<HerdrTarget>,
    profile: &herd_profile::ActiveProfile,
    timings: &herdd::Timings,
) -> Option<ObserveConfig> {
    let t = target.as_ref()?;
    let poll = timings.herdr_poll_override.unwrap_or(t.poll);
    let ready = profile
        .manifests
        .iter()
        .map(|m| m.launch.ready_timeout_ms)
        .max()
        .unwrap_or(20_000);
    let harness_of_kind: BTreeMap<String, String> = profile
        .manifests
        .iter()
        .map(|m| (m.herdr_kind.clone(), m.id.clone()))
        .collect();
    Some(ObserveConfig {
        socket: t.socket.clone(),
        poll,
        reconnect_grace: timings.reconnect_grace,
        gone_after_misses: timings.gone_after_misses,
        start_window: Duration::from_millis(ready) + poll,
        harness_of_kind,
        idle_stuck: timings.idle_stuck_override.unwrap_or_else(|| {
            let min = profile
                .profile
                .as_ref()
                .map(|p| p.watch.idle_stuck_min)
                .unwrap_or(20);
            Duration::from_secs(u64::from(min) * 60)
        }),
    })
}

/// [`HerdrAccess`] over the observer's handle; `readonly` from the herdr target.
struct Access {
    obs: ObserverHandle,
    target: watch::Receiver<Option<HerdrTarget>>,
}

impl HerdrAccess for Access {
    fn client(&self) -> Option<Client> {
        self.obs.client()
    }
    fn agents(&self) -> Arc<Vec<AgentInfo>> {
        self.obs.agents()
    }
    fn polls(&self) -> watch::Receiver<u64> {
        self.obs.polls()
    }
    fn resync(&self) {
        self.obs.resync()
    }
    fn readonly(&self) -> bool {
        self.target.borrow().as_ref().is_some_and(|t| t.readonly)
    }
    fn settled(&self) -> bool {
        matches!(
            self.obs.status(),
            HerdrStatus::Connected {
                in_grace: false,
                ..
            }
        )
    }
    fn connected_since(&self) -> Option<herd_protocol::Ms> {
        match self.obs.status() {
            HerdrStatus::Connected { since, .. } => Some(since),
            _ => None,
        }
    }
    fn terminals(&self) -> Arc<BTreeSet<String>> {
        self.obs.terminals()
    }
}

struct ObsPort {
    obs: ObserverHandle,
    target: watch::Receiver<Option<HerdrTarget>>,
}

/// herdr's snapshot geometry as herdd shows it: workspaces in herdr's order, each with its
/// tabs, each tab with its panes at the tab layout's rectangles (a tab herdr sent no layout
/// for lists its panes with an empty rectangle). Working directories are left out.
pub fn layout_of(s: &SnapshotLayout) -> HerdrLayout {
    let rect = |r: &herdr_client::PaneLayoutRect| LayoutRect {
        x: r.x,
        y: r.y,
        w: r.width,
        h: r.height,
    };
    let agent_of = |pane: &str| {
        s.panes
            .iter()
            .find(|p| p.pane_id == pane)
            .and_then(|p| p.agent.clone())
            .filter(|a| !a.is_empty())
    };
    // The pane's name (`pane.rename`), for every pane: herd's own and the owner's alike. It
    // comes with the snapshot; no pane is read for it.
    let label_of = |pane: &str| {
        s.panes
            .iter()
            .find(|p| p.pane_id == pane)
            .and_then(|p| p.label.as_deref())
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
    };
    let workspaces = s
        .workspaces
        .iter()
        .map(|ws| LayoutWorkspace {
            id: ws.workspace_id.clone(),
            label: ws.label.clone(),
            tabs: s
                .tabs
                .iter()
                .filter(|t| t.workspace_id == ws.workspace_id)
                .map(|t| {
                    let layout = s.layouts.iter().find(|l| l.tab_id == t.tab_id);
                    let panes = match layout {
                        Some(l) => l
                            .panes
                            .iter()
                            .map(|p| {
                                let r = rect(&p.rect);
                                LayoutPane {
                                    pane: p.pane_id.clone(),
                                    x: r.x,
                                    y: r.y,
                                    w: r.w,
                                    h: r.h,
                                    focused: p.focused,
                                    session: None,
                                    agent: agent_of(&p.pane_id),
                                    label: label_of(&p.pane_id),
                                }
                            })
                            .collect(),
                        None => s
                            .panes
                            .iter()
                            .filter(|p| p.tab_id == t.tab_id)
                            .map(|p| LayoutPane {
                                pane: p.pane_id.clone(),
                                focused: p.focused,
                                agent: agent_of(&p.pane_id),
                                label: label_of(&p.pane_id),
                                ..LayoutPane::default()
                            })
                            .collect(),
                    };
                    LayoutTab {
                        id: t.tab_id.clone(),
                        label: t.label.clone(),
                        area: layout.map(|l| rect(&l.area)).unwrap_or_default(),
                        zoomed: layout.is_some_and(|l| l.zoomed),
                        splits: layout
                            .map(|l| {
                                l.splits
                                    .iter()
                                    .map(|sp| {
                                        let r = rect(&sp.rect);
                                        LayoutSplit {
                                            direction: sp.direction.as_str().to_string(),
                                            ratio: sp.ratio,
                                            x: r.x,
                                            y: r.y,
                                            w: r.w,
                                            h: r.h,
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        panes,
                    }
                })
                .collect(),
        })
        .collect();
    HerdrLayout {
        at: s.at,
        workspaces,
    }
}

impl ObserverPort for ObsPort {
    fn herdr(&self) -> HerdrView {
        match self.obs.status() {
            HerdrStatus::Off => HerdrView::Off,
            HerdrStatus::Unreachable { .. } => HerdrView::Unreachable,
            HerdrStatus::Connected { .. } => HerdrView::Connected {
                readonly: self.target.borrow().as_ref().is_some_and(|t| t.readonly),
            },
        }
    }
    fn hint_rebind(&self, session: &str, pane: &str) {
        self.obs.hint_rebind(session, pane)
    }
    fn resync(&self) {
        self.obs.resync()
    }
    fn agent_in_pane(&self, pane: &str, harness: &str) -> bool {
        self.obs.agent_in_pane(pane, harness)
    }
    fn pane_agent(&self, pane: &str, terminal: &str) -> Option<PaneAgent> {
        let (a, harness) = self.obs.agent_on(terminal)?;
        if a.pane_id != pane {
            return None;
        }
        let (mut session_id, mut session_path) = (None, None);
        if let Some(r) = &a.agent_session {
            match r.kind {
                AgentSessionRefKind::Id => session_id = Some(r.value.clone()),
                AgentSessionRefKind::Path => session_path = Some(r.value.clone()),
                _ => {}
            }
        }
        Some(PaneAgent {
            name: a.name.clone().filter(|n| !n.is_empty()),
            harness,
            session_id,
            session_path,
        })
    }
    fn agent_names(&self) -> BTreeSet<String> {
        self.obs
            .agents()
            .iter()
            .filter_map(|a| a.name.clone())
            .collect()
    }
    /// herdr's `agent.rename` of the agent in `pane`. herdd checks afterwards that the next
    /// poll lists the name, so an answer this client can't decode counts as done.
    fn rename_agent(&self, pane: &str, name: Option<&str>) -> RenameFuture {
        let obs = self.obs.clone();
        let readonly = self.target.borrow().as_ref().is_some_and(|t| t.readonly);
        let params = AgentRenameParams {
            target: pane.to_string(),
            name: name.map(str::to_string),
        };
        Box::pin(async move {
            if readonly {
                return Err("another herd instance acts on this herdr".to_string());
            }
            let client = obs.client().ok_or("herdr is not connected")?;
            match client.agent_rename(&params).await {
                Ok(_) | Err(herdr_client::Error::UnexpectedResult { .. }) => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        })
    }
    fn layout(&self) -> Option<HerdrLayout> {
        self.obs.layout().map(|l| layout_of(&l))
    }
    fn connected_since(&self) -> Option<herd_protocol::Ms> {
        match self.obs.status() {
            HerdrStatus::Connected { since, .. } => Some(since),
            _ => None,
        }
    }
    fn settled(&self) -> bool {
        matches!(
            self.obs.status(),
            HerdrStatus::Connected {
                in_grace: false,
                ..
            }
        )
    }
    fn terminals(&self) -> Arc<BTreeSet<String>> {
        self.obs.terminals()
    }
    /// The visible screen as plain text; herdd keeps the last lines. herdd calls this only
    /// for a pane herd started and bound in this herdr lifetime.
    fn peek(&self, pane: &str, _lines: u32) -> PeekFuture {
        let obs = self.obs.clone();
        let pane = pane.to_string();
        Box::pin(async move {
            let client = obs.client()?;
            client
                .pane_read(&PaneReadParams::visible(pane))
                .await
                .ok()
                .map(|r| r.text)
        })
    }
    /// herdr's `terminal session observe` of the pane, frame by frame. herdd calls this only
    /// for a pane herd started and bound in this herdr lifetime.
    fn watch(&self, pane: &str, size: TermSize) -> WatchFuture {
        let obs = self.obs.clone();
        let pane = pane.to_string();
        Box::pin(async move {
            let client = obs.client().ok_or("herdr can't be reached.")?;
            let stream = client
                .terminal_observe(&pane, terminal_size(size))
                .await
                .map_err(|e| terminal_error(&e))?;
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            tokio::spawn(forward(stream, tx));
            Ok(rx)
        })
    }
    /// herdr's `terminal session control` of the pane, taking it from any other controller.
    /// herdd calls this only while the owner holds the session.
    fn control(&self, pane: &str, size: TermSize) -> ControlFuture {
        let obs = self.obs.clone();
        let pane = pane.to_string();
        Box::pin(async move {
            let client = obs.client().ok_or("herdr can't be reached.")?;
            let (stream, mut keys) = client
                .terminal_control(&pane, terminal_size(size), true)
                .await
                .map_err(|e| terminal_error(&e))?
                .into_split();
            let (tx, events) = tokio::sync::mpsc::channel(64);
            tokio::spawn(forward(stream, tx));
            let (input, mut typed) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
            tokio::spawn(async move {
                while let Some(bytes) = typed.recv().await {
                    if keys.send(&bytes).await.is_err() {
                        return;
                    }
                }
                // herdd let go of the keyboard.
                let _ = keys.release().await;
            });
            Ok(TermControl { events, input })
        })
    }
}

fn terminal_size(s: TermSize) -> herdr_client::TerminalSize {
    herdr_client::TerminalSize {
        cols: s.cols,
        rows: s.rows,
    }
}

fn terminal_error(e: &herdr_client::Error) -> String {
    match e {
        herdr_client::Error::TerminalRefused { reason, .. } => {
            format!("herdr refused the terminal stream: {reason}")
        }
        e if e.is_server_unavailable() => "herdr can't be reached.".into(),
        e => format!("herdr's terminal stream failed: {e}"),
    }
}

/// herdr's frames to herdd until either side ends: herdd dropping the receiver closes the
/// stream at once, not at herdr's next frame.
async fn forward(
    mut stream: herdr_client::TerminalStream,
    tx: tokio::sync::mpsc::Sender<TermEvent>,
) {
    loop {
        let next = tokio::select! {
            next = stream.next() => next,
            _ = tx.closed() => return,
        };
        let ev = match next {
            Ok(herdr_client::TerminalEvent::Frame(f)) => TermEvent::Frame(TermFrame {
                seq: f.seq,
                cols: f.cols,
                rows: f.rows,
                full: f.full,
                bytes: f.bytes,
            }),
            Ok(herdr_client::TerminalEvent::Closed(why)) => TermEvent::Closed(why),
            Err(e) => TermEvent::Closed(Some(terminal_error(&e))),
        };
        let end = matches!(ev, TermEvent::Closed(_));
        if tx.send(ev).await.is_err() || end {
            return;
        }
    }
}

struct ExecPort(ExecHandle);

impl ExecutorPort for ExecPort {
    fn run(&self, command_id: &str) {
        self.0.run(command_id)
    }
    fn rescan(&self) {
        self.0.rescan()
    }
    fn check(
        &self,
        kind: CommandKind,
        params: Map<String, Value>,
        caller: CheckCaller,
        session_id: Option<String>,
    ) -> CheckFuture {
        let h = self.0.clone();
        Box::pin(async move {
            let r: Result<ActCheck, Refusal> = h.check(kind, &params, &caller, session_id).await;
            r
        })
    }
    fn check_stored(&self, command_id: &str) -> CheckFuture {
        let h = self.0.clone();
        let id = command_id.to_string();
        Box::pin(async move { h.check_stored(&id).await })
    }
    fn level(&self, kind: CommandKind) -> LevelFuture {
        let h = self.0.clone();
        Box::pin(async move { h.level(kind).await })
    }
    fn level_for(&self, kind: CommandKind, item: Option<String>) -> LevelFuture {
        let h = self.0.clone();
        Box::pin(async move { h.level_for(kind, item).await })
    }
    fn prune_rescues(
        &self,
        days: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let h = self.0.clone();
        Box::pin(async move { h.prune_rescues(days).await })
    }
    fn judge(&self, session: String) -> herdd::JudgeFuture {
        let h = self.0.clone();
        Box::pin(async move { h.judge(&session).await })
    }
    fn supervise(&self, wake: String, input: serde_json::Value) -> herdd::SuperviseFuture {
        let h = self.0.clone();
        Box::pin(async move { h.supervise(&wake, input).await })
    }
    fn give_notice(&self, notice: serde_json::Value) -> herdd::NoticeFuture {
        let h = self.0.clone();
        Box::pin(async move { h.give_notice(notice).await })
    }
    fn offers(&self, sessions: Vec<herd_store::model::Session>) -> herdd::OffersFuture {
        let h = self.0.clone();
        Box::pin(async move { h.offers(sessions).await })
    }
    fn rule_run(&self, token: &str) -> Option<String> {
        self.0.rule_run(token)
    }
    fn tidy(&self, apply: bool) -> herdd::TidyFuture {
        let h = self.0.clone();
        Box::pin(async move { h.tidy(apply).await })
    }
    fn token(&self, source: herd_profile::files::TokenSource, key: String) -> herdd::TokenFuture {
        let h = self.0.clone();
        Box::pin(async move { h.read_token(source, &key).await })
    }
    fn dispatch_due(&self) -> herdd::DispatchFuture {
        let h = self.0.clone();
        Box::pin(async move { h.dispatch_due().await })
    }
    fn deliver(
        &self,
        session: String,
        harness: String,
        wait: bool,
        stop_hook_active: bool,
    ) -> Option<herdd::DeliverRx> {
        Some(if wait {
            self.0.deliver_wait(&session, &harness)
        } else {
            self.0.deliver_stop(&session, &harness, stop_hook_active)
        })
    }
}

impl EngineFactory for RealEngines {
    fn start(&self, input: EngineInput) -> Engines {
        let (cfg_tx, cfg_rx) = watch::channel(None::<ObserveConfig>);
        let mut herdr_rx = input.herdr.clone();
        let mut profile_rx = input.profile.clone();
        let timings = input.timings;
        let first = observe_config(&herdr_rx.borrow(), &profile_rx.borrow(), &timings);
        cfg_tx.send_replace(first);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    r = herdr_rx.changed() => if r.is_err() { break },
                    r = profile_rx.changed() => if r.is_err() { break },
                }
                let next = observe_config(&herdr_rx.borrow(), &profile_rx.borrow(), &timings);
                cfg_tx.send_if_modified(|cur| {
                    if *cur != next {
                        *cur = next;
                        true
                    } else {
                        false
                    }
                });
            }
        });
        let obs = Observer::spawn(input.store.clone(), input.clock.clone(), cfg_rx);
        let exec = Executor::spawn(ExecDeps {
            store: input.store.clone(),
            clock: input.clock.clone(),
            entropy: input.entropy.clone(),
            home: input.home.clone(),
            herdr: Arc::new(Access {
                obs: obs.clone(),
                target: input.herdr.clone(),
            }),
            profile: input.profile.clone(),
            versions: self.versions.clone(),
            composer: self.composer.clone(),
            layout: self.layout.clone(),
            worktrees: self.worktrees.clone(),
            herd_exe: self.herd_exe.clone(),
            daemon_path: self.daemon_path.clone(),
            timings: self.exec_timings,
            forge: input.forge.clone(),
        });
        let observer = Arc::new(ObsPort {
            obs: obs.clone(),
            target: input.herdr.clone(),
        });
        let executor = Arc::new(ExecPort(exec.clone()));
        Engines {
            observer,
            executor,
            stop: Box::new(move |wait| {
                Box::pin(async move {
                    let ids = exec.shutdown(wait).await;
                    obs.stop().await;
                    ids
                })
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use herdr_client::{
        PaneLayoutPane, PaneLayoutRect, PaneLayoutSnapshot, PaneLayoutSplit, SplitDirection,
        TabInfo, WorkspaceInfo,
    };

    fn r(x: u32, y: u32, width: u32, height: u32) -> PaneLayoutRect {
        PaneLayoutRect {
            x,
            y,
            width,
            height,
        }
    }

    /// `layout.get` carries each tab's splits and zoom as herdr reports them, so the board can
    /// draw the tab's split tree (board v2's Map).
    #[test]
    fn a_tab_keeps_its_splits_and_its_zoom() {
        let pane = |id: &str, rect| PaneLayoutPane {
            pane_id: id.into(),
            focused: id == "w1:p1",
            rect,
        };
        let s = SnapshotLayout {
            at: 7,
            workspaces: vec![WorkspaceInfo {
                workspace_id: "w1".into(),
                label: "main".into(),
                ..WorkspaceInfo::default()
            }],
            tabs: vec![TabInfo {
                tab_id: "w1:t1".into(),
                workspace_id: "w1".into(),
                label: "agents".into(),
                ..TabInfo::default()
            }],
            panes: Vec::new(),
            layouts: vec![PaneLayoutSnapshot {
                workspace_id: "w1".into(),
                tab_id: "w1:t1".into(),
                zoomed: true,
                area: r(0, 0, 120, 40),
                focused_pane_id: "w1:p1".into(),
                panes: vec![
                    pane("w1:p1", r(0, 0, 60, 40)),
                    pane("w1:p2", r(60, 0, 60, 20)),
                    pane("w1:p3", r(60, 20, 60, 20)),
                ],
                splits: vec![
                    PaneLayoutSplit {
                        id: "s0".into(),
                        direction: SplitDirection::Right,
                        ratio: 0.5,
                        rect: r(0, 0, 120, 40),
                    },
                    PaneLayoutSplit {
                        id: "s1".into(),
                        direction: SplitDirection::Down,
                        ratio: 0.5,
                        rect: r(60, 0, 60, 40),
                    },
                ],
            }],
        };
        let l = layout_of(&s);
        let t = &l.workspaces[0].tabs[0];
        assert!(t.zoomed);
        assert_eq!(t.panes.len(), 3);
        assert_eq!(
            t.splits,
            vec![
                LayoutSplit {
                    direction: "right".into(),
                    ratio: 0.5,
                    x: 0,
                    y: 0,
                    w: 120,
                    h: 40,
                },
                LayoutSplit {
                    direction: "down".into(),
                    ratio: 0.5,
                    x: 60,
                    y: 0,
                    w: 60,
                    h: 40,
                },
            ]
        );
        // A tab herdr sent no layout for: no splits, not zoomed.
        let mut bare = s.clone();
        bare.layouts.clear();
        let t = &layout_of(&bare).workspaces[0].tabs[0];
        assert!(!t.zoomed && t.splits.is_empty());
    }
}

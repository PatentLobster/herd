//! The executor's side of the layout ([`crate::layout`]): what herd owns in herdr now
//! ([`Herds`]), the start path's new pane ([`make_pane`]), the check right before herd changes
//! one of its panes ([`still_own`]), and the even shares after a pane leaves a tab
//! ([`rebalance`]).
//!
//! The a8 rule holds for every write here: herd names only workspaces, tabs and panes it
//! created in the current herdr lifetime. A pane is herd's while it holds the terminal herd's
//! row was bound to and, by the row's agent name, the agent herd started
//! ([`gate::same_agent`]); a pane that holds no agent is herd's only while it holds a
//! terminal herd created in this herdr lifetime. A workspace is herd's when herd created it
//! in this herdr lifetime (in memory, as before), or when it holds one of herd's panes: herdr
//! gives a pane that moves to another workspace a new id, so a pane still under the id and
//! terminal herd bound is still in the workspace herd made it in, also after a herdd restart.
//! A tab is herd's only when herd made it in this herdd run and this herdr lifetime, and it
//! still holds a pane of herd's: herdr reuses tab ids, and the owner may move herd's panes
//! into a tab of their own. herd splits only its own panes holding its agents, and resizes a
//! tab only when every pane in it is herd's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use herd_protocol::{Ms, Role, SessionState};
use herd_store::model::{Session, SessionFilter};
use herdr_client::{
    AgentInfo, Client, LayoutExportParams, LayoutSetSplitRatioParams, PaneInfo, PaneLayoutSnapshot,
    PaneRightClickTarget, PaneSplitParams, SessionSnapshot, TabCreateParams, TabInfo,
    WorkspaceCreateParams,
};

use crate::check::role_cfg;
use crate::gate;
use crate::layout::{self, Group, OwnTab, OwnWorkspace, PlaceRequest, Placement, TabAt, TabPane};
use crate::ExecHandle;

/// What herd owns in herdr now: one `session.snapshot` (a listing) read against the store.
pub(crate) struct Herds {
    /// The snapshot.
    pub(crate) snap: SessionSnapshot,
    /// The herdr lifetime that answered.
    pub(crate) since: Option<Ms>,
    /// Live rows herd started and bound whose pane holds, in the snapshot, the row's terminal
    /// and the agent herd started there: by pane id.
    pub(crate) rows: HashMap<String, Session>,
    /// Panes with a terminal herd created in this herdr lifetime and no agent: a start on its
    /// way, or the shell an agent of herd's left.
    pub(crate) shells: HashSet<String>,
    /// Panes the start path made that a start is still running in ([`Starting`]), holding the
    /// terminal herdr gave them and no agent but the one that start names: by pane id.
    pub(crate) starting: HashMap<String, StartingPane>,
    /// Plan titles by plan id.
    pub(crate) titles: HashMap<String, String>,
}

/// Reads [`Herds`].
pub(crate) async fn herds(h: &ExecHandle, client: &Client) -> Result<Herds, herdr_client::Error> {
    let deps = &h.inner.deps;
    let since = deps.herdr.connected_since();
    let snap = client.session_snapshot().await?;
    let (rows, titles) = deps
        .store
        .read(|v| {
            let mut out = Vec::new();
            for s in v.sessions(&SessionFilter {
                states: vec![SessionState::Live],
                ..SessionFilter::default()
            })? {
                if s.role.is_some() && v.bound_by_herd(&s.id)? {
                    out.push(s);
                }
            }
            let titles: HashMap<String, String> =
                v.plans()?.into_iter().map(|p| (p.id, p.title)).collect();
            Ok::<_, herd_store::Error>((out, titles))
        })
        .await
        .unwrap_or_default();
    let agents: HashMap<&str, &AgentInfo> = snap
        .agents
        .items
        .iter()
        .map(|a| (a.pane_id.as_str(), a))
        .collect();
    let panes: HashMap<&str, &PaneInfo> = snap
        .panes
        .items
        .iter()
        .map(|p| (p.pane_id.as_str(), p))
        .collect();
    let mut own = HashMap::new();
    for s in rows {
        let (Some(pane), Some(term)) = (s.pane_id.clone(), s.terminal_id.as_deref()) else {
            continue;
        };
        let holds = panes
            .get(pane.as_str())
            .is_some_and(|p| p.terminal_id == term);
        let agent_ok = agents
            .get(pane.as_str())
            .is_some_and(|a| gate::same_agent(deps, &s, a).is_ok());
        if holds && agent_ok {
            own.insert(pane, s);
        }
    }
    let shells = snap
        .panes
        .items
        .iter()
        .filter(|p| {
            h.own_terminal(&p.terminal_id, since)
                && !agents.contains_key(p.pane_id.as_str())
                && !own.contains_key(&p.pane_id)
        })
        .map(|p| p.pane_id.clone())
        .collect();
    let starting = h
        .starting(since)
        .into_iter()
        .filter(|(pane, sp)| {
            let holds = panes
                .get(pane.as_str())
                .is_some_and(|p| p.terminal_id == sp.terminal);
            let agent_ok = agents.get(pane.as_str()).is_none_or(|a| {
                a.terminal_id == sp.terminal && a.name.as_deref() == Some(sp.name.as_str())
            });
            holds && agent_ok && !own.contains_key(pane)
        })
        .collect();
    Ok(Herds {
        snap,
        since,
        rows: own,
        shells,
        starting,
        titles,
    })
}

/// A pane the start path made, while that start runs: its terminal, the agent name the start
/// gives, and the plan whose planner it starts (for a planner).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartingPane {
    pub(crate) terminal: String,
    pub(crate) name: String,
    pub(crate) planner_of: Option<String>,
    pub(crate) since: Ms,
}

/// Held by the start path from the moment its pane exists until the start ends: while it is
/// held, other starts may split that pane too (they place under the placement lock and would
/// otherwise find no pane of herd's with an agent to split, and open a tab each).
pub(crate) struct Starting<'a> {
    h: &'a ExecHandle,
    pane: String,
}

impl<'a> Starting<'a> {
    pub(crate) fn new(h: &'a ExecHandle, pane: &str) -> Starting<'a> {
        Starting {
            h,
            pane: pane.to_string(),
        }
    }
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.h.done_starting(&self.pane);
    }
}

impl Herds {
    /// herd's pane: holding herd's agent, a start of herd's, or a shell herd created in this
    /// herdr lifetime.
    pub(crate) fn herds_pane(&self, pane: &str) -> bool {
        self.rows.contains_key(pane)
            || self.starting.contains_key(pane)
            || self.shells.contains(pane)
    }

    /// The pane as the snapshot lists it.
    pub(crate) fn pane(&self, pane: &str) -> Option<&PaneInfo> {
        self.snap.panes.items.iter().find(|p| p.pane_id == pane)
    }

    /// A workspace herd created in this herdr lifetime ([`Herds`] for the two ways herd
    /// knows it).
    pub(crate) fn own_workspace(&self, h: &ExecHandle, ws: &str) -> bool {
        let mut panes = self
            .snap
            .panes
            .items
            .iter()
            .filter(|p| p.workspace_id == ws);
        let noted = h.own_workspace(ws, self.since)
            && panes
                .clone()
                .any(|p| h.own_terminal(&p.terminal_id, self.since));
        noted || panes.any(|p| self.rows.contains_key(&p.pane_id))
    }

    /// The tabs of a workspace, in herdr's order.
    pub(crate) fn tabs_of(&self, ws: &str) -> Vec<&TabInfo> {
        self.snap
            .tabs
            .items
            .iter()
            .filter(|t| t.workspace_id == ws)
            .collect()
    }

    /// A tab's layout.
    pub(crate) fn layout(&self, tab: &str) -> Option<&PaneLayoutSnapshot> {
        self.snap.layouts.items.iter().find(|l| l.tab_id == tab)
    }

    /// The panes of a tab, for [`layout::split_target`]: `own` for a pane that holds herd's
    /// agent or a start of herd's, `planner` for the pane of the planner of the tab's plan
    /// (`group`).
    pub(crate) fn tab_panes(&self, tab: &str, group: Option<&str>) -> Vec<TabPane> {
        let Some(l) = self.layout(tab) else {
            return Vec::new();
        };
        let group = group.filter(|g| !g.is_empty());
        l.panes
            .iter()
            .map(|p| {
                let row = self.rows.get(&p.pane_id);
                let start = self.starting.get(&p.pane_id);
                TabPane {
                    pane: p.pane_id.clone(),
                    rect: p.rect,
                    own: row.is_some() || start.is_some(),
                    planner: row.is_some_and(|r| is_planner_of(r, group))
                        || start
                            .is_some_and(|s| group.is_some() && s.planner_of.as_deref() == group),
                }
            })
            .collect()
    }

    /// The [`layout::World`] of the start path: herd's workspaces, each with the tabs herd made
    /// in them that still hold a pane of herd's.
    pub(crate) fn world(&self, h: &ExecHandle) -> layout::World {
        let notes = h.tab_notes(self.since);
        let mut out = layout::World::default();
        for w in &self.snap.workspaces.items {
            if !self.own_workspace(h, &w.workspace_id) {
                continue;
            }
            let mut tabs = Vec::new();
            for (position, t) in self.tabs_of(&w.workspace_id).into_iter().enumerate() {
                let Some(note) = notes.get(&t.tab_id) else {
                    continue;
                };
                if note.workspace != w.workspace_id {
                    continue;
                }
                let panes = self.tab_panes(&t.tab_id, note.group.as_deref());
                if !panes.iter().any(|p| self.herds_pane(&p.pane)) {
                    continue;
                }
                tabs.push(OwnTab {
                    id: t.tab_id.clone(),
                    position,
                    group: note.group.clone(),
                    n: note.n,
                    panes,
                });
            }
            out.workspaces.push(OwnWorkspace {
                id: w.workspace_id.clone(),
                label: w.label.clone(),
                tabs,
            });
        }
        out
    }

    /// The tab group of a session of `role` and `plan`: planners, workers and reviewers group
    /// by plan; the desk and routines keep a tab each.
    pub(crate) fn group(&self, role: Role, plan: Option<&str>) -> Option<Group> {
        group_of(role, plan, &self.titles)
    }
}

/// The tab group of a session ([`Herds::group`]).
pub(crate) fn group_of(
    role: Role,
    plan: Option<&str>,
    titles: &HashMap<String, String>,
) -> Option<Group> {
    match role {
        Role::Planner | Role::Worker | Role::Reviewer => Some(Group::of(
            plan,
            plan.and_then(|p| titles.get(p)).map(String::as_str),
        )),
        Role::Desk | Role::Routine => None,
    }
}

/// The row is the planner of the plan `group`.
fn is_planner_of(row: &Session, group: Option<&str>) -> bool {
    row.role.as_deref() == Some(Role::Planner.as_str())
        && group.is_some_and(|g| !g.is_empty() && row.plan_id.as_deref() == Some(g))
}

/// The name herd gives a session's pane ([`layout::pane_label`]), from its plan and item.
pub(crate) async fn label_of(
    h: &ExecHandle,
    row: &Session,
    titles: &HashMap<String, String>,
) -> String {
    let role = row
        .role
        .as_deref()
        .and_then(|r| Role::parse(r).ok())
        .unwrap_or(Role::Worker);
    let item = match row.item_id.clone() {
        Some(id) => h
            .inner
            .deps
            .store
            .read(move |v| v.item(&id))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let plan_label = group_of(role, row.plan_id.as_deref(), titles).map(|g| g.label);
    layout::pane_label(
        role,
        plan_label.as_deref(),
        item.as_ref().map(|i| i.key.as_str()),
        item.as_ref().and_then(|i| i.ticket.as_deref()),
        item.as_ref().and_then(|i| i.pr_number),
        row.name.as_deref().unwrap_or_default(),
    )
}

/// Right before herd changes one of its panes (splits it, moves it, moves another pane next
/// to it, renames it): herdr says, within [`gate::FRESH`], that the pane holds the row's
/// terminal (and is in `tab`, when one is named) and that the row's agent name names the
/// agent herd started there ([`gate::same_agent`]). Err: why not; nothing is changed then.
pub(crate) async fn still_own(
    h: &ExecHandle,
    client: &Client,
    row: &Session,
    tab: Option<&str>,
) -> Result<PaneInfo, String> {
    let deps = &h.inner.deps;
    let (Some(pane), Some(term), Some(name)) = (
        row.pane_id.as_deref(),
        row.terminal_id.as_deref(),
        row.name.as_deref(),
    ) else {
        return Err(format!("session {} has no pane, terminal or name", row.id));
    };
    for _ in 0..gate::FRESH_TRIES {
        let t0 = Instant::now();
        let p = client
            .pane_get(pane)
            .await
            .map_err(|e| format!("pane.get {pane}: {e}"))?;
        if p.terminal_id != term {
            return Err(format!(
                "pane {pane} holds terminal {}, not the session's {term}",
                p.terminal_id
            ));
        }
        if let Some(t) = tab {
            if p.tab_id != t {
                return Err(format!("pane {pane} is in tab {}, not {t}", p.tab_id));
            }
        }
        let a = client
            .agent_get(name)
            .await
            .map_err(|e| format!("agent.get {name}: {e}"))?;
        gate::same_agent(deps, row, &a)?;
        if t0.elapsed() <= gate::FRESH {
            return Ok(p);
        }
    }
    Err(format!(
        "herdr answered about pane {pane} more slowly than {} ms {} times",
        gate::FRESH.as_millis(),
        gate::FRESH_TRIES
    ))
}

/// [`still_own`] for a pane a start of herd's still runs in: within [`gate::FRESH`], the pane
/// holds the terminal herdr gave it (and is in `tab`), and no agent or the one that start
/// names, in that terminal.
pub(crate) async fn still_starting(
    client: &Client,
    pane: &str,
    sp: &StartingPane,
    tab: &str,
) -> Result<(), String> {
    for _ in 0..gate::FRESH_TRIES {
        let t0 = Instant::now();
        let p = client
            .pane_get(pane)
            .await
            .map_err(|e| format!("pane.get {pane}: {e}"))?;
        if p.terminal_id != sp.terminal || p.tab_id != tab {
            return Err(format!(
                "pane {pane} holds terminal {} in tab {}, not {} in {tab}",
                p.terminal_id, p.tab_id, sp.terminal
            ));
        }
        match gate::agent_in_pane(client, pane, &sp.terminal).await? {
            gate::InPane::Empty => {}
            gate::InPane::Agent(a)
                if a.terminal_id == sp.terminal && a.name.as_deref() == Some(sp.name.as_str()) => {}
            gate::InPane::Agent(a) => {
                return Err(format!(
                    "pane {pane} holds an agent herd did not start ({:?})",
                    a.name
                ))
            }
        }
        if t0.elapsed() <= gate::FRESH {
            return Ok(());
        }
    }
    Err(format!(
        "herdr answered about pane {pane} more slowly than {} ms {} times",
        gate::FRESH.as_millis(),
        gate::FRESH_TRIES
    ))
}

/// Moves the tab herd just made to `at`, in a workspace of herd's: `tab.list` (a listing)
/// for the positions, then `tab.move` when it is not there already. Best effort.
pub(crate) async fn place_tab(client: &Client, ws: &str, tab: &str, at: &TabAt) {
    let Ok(tabs) = client.tab_list(Some(ws)).await else {
        return;
    };
    let pos = |id: &str| tabs.items.iter().position(|t| t.tab_id == id);
    let (to, after) = match at {
        TabAt::After(t) => (t.as_str(), true),
        TabAt::Before(t) => (t.as_str(), false),
    };
    let (Some(from), Some(to)) = (pos(tab), pos(to)) else {
        return;
    };
    if let Some(i) = layout::move_index(from, to, after) {
        let _ = client.tab_move(tab, i).await;
    }
}

/// Why the start path made no pane.
pub(crate) enum PlaceErr {
    /// herdr refused or did not answer.
    Herdr(herdr_client::Error),
    /// The placement could not be carried out (why).
    Placement(String),
}

/// The pane the start path made: its id, its terminal, and the name herd gives it.
pub(crate) struct Made {
    pub(crate) pane: String,
    pub(crate) terminal: String,
    pub(crate) label: String,
}

/// Step 4 of a start: a pane with `cwd` and `env` where the layout puts the session
/// ([`layout::place`] through the [`crate::Layout`] seam), made under the placement lock so
/// that starts in a row see each other's panes, and noted as herd's before the lock is let go.
/// A split is made only after [`still_own`] says the pane to split is still herd's and in its
/// tab; otherwise herd reads herdr again and places again (three times at most).
pub(crate) async fn make_pane(
    h: &ExecHandle,
    client: &Client,
    s: &Session,
    role: Role,
    cwd: &str,
    env: &BTreeMap<String, String>,
) -> Result<Made, PlaceErr> {
    let deps = &h.inner.deps;
    let profile = deps.profile.borrow().clone();
    let rules = profile
        .profile
        .as_ref()
        .map(|p| layout::Rules::from(&p.layout))
        .unwrap_or_default();
    let workspace = role_cfg(&profile, role).workspace;
    let name = s.name.clone().unwrap_or_default();
    let _place = h.inner.place_lock.lock().await;
    for _ in 0..3 {
        let herds = herds(h, client).await.map_err(PlaceErr::Herdr)?;
        let since = herds.since;
        let group = herds.group(role, s.plan_id.as_deref());
        let key = group.as_ref().map(|g| g.key.clone());
        let req = PlaceRequest {
            role,
            planner: role == Role::Planner && group.as_ref().is_some_and(|g| !g.key.is_empty()),
            group: group.clone(),
            name: name.clone(),
            workspace: workspace.clone(),
            rules,
        };
        let label = label_of(h, s, &herds.titles).await;
        let (pane, terminal) = match deps.layout.place(&req, &herds.world(h)) {
            Placement::NewWorkspace {
                label: ws_label,
                tab_label,
                n,
            } => {
                let c = client
                    .workspace_create(&WorkspaceCreateParams {
                        cwd: Some(cwd.to_string()),
                        env: env.clone(),
                        focus: false,
                        label: Some(ws_label),
                        source_workspace_id: None,
                    })
                    .await
                    .map_err(PlaceErr::Herdr)?;
                let ws = c.workspace.workspace_id.clone();
                h.note_own_workspace(&ws, since);
                h.note_own_tab(&c.tab.tab_id, since, &ws, key.clone(), n);
                // herdr labels a new workspace's first tab with its number.
                let _ = client.tab_rename(&c.tab.tab_id, &tab_label).await;
                (c.root_pane.pane_id, c.root_pane.terminal_id)
            }
            Placement::NewTab {
                workspace_id,
                tab_label,
                n,
                at,
                renumber,
            } => {
                let c = client
                    .tab_create(&TabCreateParams {
                        workspace_id: Some(workspace_id.clone()),
                        cwd: Some(cwd.to_string()),
                        focus: false,
                        label: Some(tab_label),
                        env: env.clone(),
                    })
                    .await
                    .map_err(PlaceErr::Herdr)?;
                h.note_own_tab(&c.tab.tab_id, since, &workspace_id, key.clone(), n);
                if let Some(g) = &group {
                    for (t, n2) in renumber {
                        if h.renumber_tab(&t, since, n2) {
                            let _ = client.tab_rename(&t, &g.tab_label(n2)).await;
                        }
                    }
                }
                if let Some(at) = at {
                    place_tab(client, &workspace_id, &c.tab.tab_id, &at).await;
                }
                (c.root_pane.pane_id, c.root_pane.terminal_id)
            }
            Placement::Split {
                tab_id,
                pane_id,
                direction,
                ..
            } => {
                let fresh = match (herds.rows.get(&pane_id), herds.starting.get(&pane_id)) {
                    (Some(row), _) => still_own(h, client, row, Some(&tab_id)).await.map(drop),
                    (None, Some(sp)) => still_starting(client, &pane_id, sp, &tab_id).await,
                    (None, None) => {
                        return Err(PlaceErr::Placement(format!(
                            "the layout named pane {pane_id}, which is not herd's"
                        )))
                    }
                };
                if fresh.is_err() {
                    continue;
                }
                let p = client
                    .pane_split(&PaneSplitParams {
                        workspace_id: None,
                        target_pane_id: Some(pane_id),
                        direction,
                        ratio: None,
                        cwd: Some(cwd.to_string()),
                        focus: false,
                        right_click: PaneRightClickTarget::default(),
                        env: env.clone(),
                    })
                    .await
                    .map_err(PlaceErr::Herdr)?;
                (p.pane_id, p.terminal_id)
            }
        };
        h.note_own_terminal(&terminal, since);
        h.note_starting(
            &pane,
            StartingPane {
                terminal: terminal.clone(),
                name: name.clone(),
                planner_of: req.planner.then(|| key.clone()).flatten(),
                since: since.unwrap_or_default(),
            },
        );
        return Ok(Made {
            pane,
            terminal,
            label,
        });
    }
    Err(PlaceErr::Placement(
        "the pane herd meant to split stopped being herd's three times in a row".into(),
    ))
}

/// The tab a pane is in now (a listing), for [`rebalance`] after the pane leaves it.
pub(crate) async fn tab_of(client: &Client, pane: Option<&str>) -> Option<String> {
    match pane {
        Some(p) => client.pane_get(p).await.ok().map(|i| i.tab_id),
        None => None,
    }
}

/// Shares one of herd's tabs evenly again ([`layout::even_ratios`]) with
/// `layout.set_split_ratio`: only a tab herd made in this herdr lifetime, only when every pane
/// in it is herd's (a pane of the owner's is never resized), and only when `layout.export`
/// names exactly the panes checked. Best effort: nothing is retried. A tab that is gone (its
/// last pane closed, so herdr closed it) is forgotten.
pub(crate) async fn rebalance(h: &ExecHandle, client: &Client, tab: &str) {
    let since = h.inner.deps.herdr.connected_since();
    let Some(note) = h.tab_note(tab, since) else {
        return;
    };
    let Ok(herds) = herds(h, client).await else {
        return;
    };
    let Some(l) = herds.layout(tab) else {
        h.forget_tab(tab);
        return;
    };
    if l.panes.is_empty() || !l.panes.iter().all(|p| herds.herds_pane(&p.pane_id)) {
        return;
    }
    let planner = herds
        .tab_panes(tab, note.group.as_deref())
        .into_iter()
        .find(|p| p.planner)
        .map(|p| p.pane);
    let Ok(desc) = client
        .layout_export(&LayoutExportParams {
            tab_id: Some(tab.to_string()),
            pane_id: None,
        })
        .await
    else {
        return;
    };
    let mut seen: Vec<&str> = desc.root.pane_ids();
    let mut want: Vec<&str> = l.panes.iter().map(|p| p.pane_id.as_str()).collect();
    seen.sort_unstable();
    want.sort_unstable();
    if seen != want {
        return;
    }
    for (path, ratio) in layout::even_ratios(&desc.root, planner.as_deref()) {
        let _ = client
            .layout_set_split_ratio(&LayoutSetSplitRatioParams {
                tab_id: Some(tab.to_string()),
                pane_id: None,
                path,
                ratio,
            })
            .await;
    }
}

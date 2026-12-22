//! In-memory session model behind the fake server.
//!
//! It keeps just enough state to answer the methods of this crate the way
//! herdr 0.9.5 does: ids, tab order, the split tree of every tab, agents and
//! pane metadata. Rules copied from herdr are marked with their source.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::events::{Event, PaneAgentStatusChangedEvent};
use crate::methods::*;
use crate::types::*;

/// Outer size of every tab in the fake, in cells, until a test sets another
/// ([`Model::set_area`]).
const AREA: PaneLayoutRect = PaneLayoutRect {
    x: 0,
    y: 0,
    width: 200,
    height: 50,
};

/// Agent kinds the fake accepts in `agent.start`.
pub const AGENT_KINDS: &[&str] = &["claude", "codex", "pi", "cursor"];

/// The program herdr 0.9.5 runs for a kind: the kind itself, except Cursor's, for which herdr
/// types `cursor-agent`.
pub fn launch_program(kind: &str) -> &str {
    match kind {
        "cursor" => "cursor-agent",
        other => other,
    }
}

/// The argv `pane.process_info` shows for an agent herdr started with `args`. Cursor's launcher
/// script re-executes itself as `node`, keeping its own path as argv\[0\] and putting
/// `--use-system-ca` and its script before the arguments.
pub fn agent_process_argv(kind: &str, args: &[String]) -> Vec<String> {
    let mut argv = match kind {
        "cursor" => vec![
            "/opt/homebrew/bin/cursor-agent".to_owned(),
            "--use-system-ca".to_owned(),
            "/opt/homebrew/Caskroom/cursor-cli/2026.09.02-c22c1a3/dist-package/index.js".to_owned(),
        ],
        other => vec![other.to_owned()],
    };
    argv.extend(args.iter().cloned());
    argv
}

/// What herdr 0.9.5 puts in `restore_error` for a pane whose saved directory
/// is gone.
pub const RESTORE_ERROR_MESSAGE: &str =
    "Saved directory is unavailable. Restore the directory and restart this session.";

/// The shell every fake pane runs: a login zsh, as `pane.process_info`
/// showed it in a live run (`-zsh`).
const SHELL_NAME: &str = "zsh";
const SHELL_ARGV0: &str = "-zsh";

/// First pid the fake hands out; every shell and agent process gets the next.
const FIRST_PID: u32 = 40_001;

pub(crate) type Failure = (String, String);
pub(crate) type Handled = Result<Value, Failure>;

fn fail<T>(code: &str, message: impl Into<String>) -> Result<T, Failure> {
    Err((code.to_owned(), message.into()))
}

fn ok<R: ResultPayload>(result: R) -> Handled {
    let mut value = serde_json::to_value(result)
        .map_err(|err| ("internal_error".to_owned(), err.to_string()))?;
    if let Value::Object(map) = &mut value {
        map.insert("type".into(), Value::String(R::TYPE.into()));
    }
    Ok(value)
}

fn params<P: serde::de::DeserializeOwned>(value: Value) -> Result<P, Failure> {
    serde_json::from_value(value).map_err(|err| {
        (
            "invalid_request".to_owned(),
            format!("invalid request: {err}"),
        )
    })
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Leaf(String),
    Split {
        direction: SplitDirection,
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
}

impl Node {
    fn leaves(&self, out: &mut Vec<String>) {
        match self {
            Node::Leaf(id) => out.push(id.clone()),
            Node::Split { first, second, .. } => {
                first.leaves(out);
                second.leaves(out);
            }
        }
    }

    fn contains(&self, pane_id: &str) -> bool {
        match self {
            Node::Leaf(id) => id == pane_id,
            Node::Split { first, second, .. } => {
                first.contains(pane_id) || second.contains(pane_id)
            }
        }
    }

    /// Replaces the leaf `target` with a split of `target` and `added`.
    fn split_leaf(
        &mut self,
        target: &str,
        added: &str,
        direction: &SplitDirection,
        ratio: f64,
    ) -> bool {
        match self {
            Node::Leaf(id) if id == target => {
                *self = Node::Split {
                    direction: direction.clone(),
                    ratio,
                    first: Box::new(Node::Leaf(target.to_owned())),
                    second: Box::new(Node::Leaf(added.to_owned())),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { first, second, .. } => {
                first.split_leaf(target, added, direction, ratio)
                    || second.split_leaf(target, added, direction, ratio)
            }
        }
    }

    /// Removes a leaf; the sibling takes the place of the parent split.
    /// Returns `None` when the tree becomes empty.
    fn without(self, pane_id: &str) -> Option<Node> {
        match self {
            Node::Leaf(id) if id == pane_id => None,
            leaf @ Node::Leaf(_) => Some(leaf),
            Node::Split {
                direction,
                ratio,
                first,
                second,
            } => match (first.without(pane_id), second.without(pane_id)) {
                (Some(first), Some(second)) => Some(Node::Split {
                    direction,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    fn rename_leaf(&mut self, from: &str, to: &str) {
        match self {
            Node::Leaf(id) if id == from => *id = to.to_owned(),
            Node::Leaf(_) => {}
            Node::Split { first, second, .. } => {
                first.rename_leaf(from, to);
                second.rename_leaf(from, to);
            }
        }
    }

    /// herdr `set_ratio_at`, `src/layout.rs:659`: `false` = first child.
    fn ratio_at(&mut self, path: &[bool]) -> Option<&mut f64> {
        match self {
            Node::Leaf(_) => None,
            Node::Split {
                ratio,
                first,
                second,
                ..
            } => match path.split_first() {
                None => Some(ratio),
                Some((false, rest)) => first.ratio_at(rest),
                Some((true, rest)) => second.ratio_at(rest),
            },
        }
    }

    fn describe(&self, panes: &BTreeMap<String, PaneRec>) -> LayoutNode {
        match self {
            Node::Leaf(id) => LayoutNode::Pane(LayoutPane {
                pane_id: Some(id.clone()),
                label: panes.get(id).and_then(|pane| pane.label.clone()),
                cwd: panes.get(id).and_then(|pane| pane.cwd.clone()),
                command: None,
                env: BTreeMap::new(),
            }),
            Node::Split {
                direction,
                ratio,
                first,
                second,
            } => LayoutNode::Split {
                direction: direction.clone(),
                ratio: *ratio,
                first: Box::new(first.describe(panes)),
                second: Box::new(second.describe(panes)),
            },
        }
    }

    fn geometry(
        &self,
        rect: PaneLayoutRect,
        path: &mut Vec<bool>,
        panes: &mut Vec<(String, PaneLayoutRect)>,
        splits: &mut Vec<(Vec<bool>, PaneLayoutSplit)>,
    ) {
        match self {
            Node::Leaf(id) => panes.push((id.clone(), rect)),
            Node::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let id = path
                    .iter()
                    .fold(String::from("split_root"), |mut id, step| {
                        id.push(if *step { '1' } else { '0' });
                        id
                    });
                splits.push((
                    path.clone(),
                    PaneLayoutSplit {
                        id,
                        direction: direction.clone(),
                        ratio: *ratio,
                        rect,
                    },
                ));
                let (a, b) = if *direction == SplitDirection::Down {
                    let top = ((rect.height as f64) * ratio).round() as u32;
                    (
                        PaneLayoutRect {
                            height: top,
                            ..rect
                        },
                        PaneLayoutRect {
                            y: rect.y + top,
                            height: rect.height.saturating_sub(top),
                            ..rect
                        },
                    )
                } else {
                    let left = ((rect.width as f64) * ratio).round() as u32;
                    (
                        PaneLayoutRect {
                            width: left,
                            ..rect
                        },
                        PaneLayoutRect {
                            x: rect.x + left,
                            width: rect.width.saturating_sub(left),
                            ..rect
                        },
                    )
                };
                path.push(false);
                first.geometry(a, path, panes, splits);
                path.pop();
                path.push(true);
                second.geometry(b, path, panes, splits);
                path.pop();
            }
        }
    }
}

#[derive(Debug, Clone)]
struct TabRec {
    id: String,
    number: u64,
    label: String,
    root: Node,
    focused_pane: String,
}

#[derive(Debug, Clone)]
struct WsRec {
    id: String,
    number: u64,
    label: String,
    tabs: Vec<TabRec>,
    active_tab: usize,
    next_tab: u64,
    next_pane: u64,
}

#[derive(Debug, Clone)]
struct AgentRec {
    /// Unique per agent the model ever had; timed plans check it so that
    /// they never touch a later agent in the same pane.
    id: u64,
    name: Option<String>,
    kind: String,
    /// herdr lists the agent with its name but no kind (`agent: null`), as it lists Codex
    /// 0.154.0 while it starts and while it shuts down.
    kind_hidden: bool,
    status: AgentStatus,
    launch_pending: bool,
    interactive_ready: bool,
    state_change_seq: u64,
    /// The `state_change_seq` of the change that finished a turn, while the agent still
    /// rests from it. See [`AgentRec::change_status`].
    completion_seq: Option<u64>,
    /// The agent has been `working` at least once.
    worked: bool,
}

impl AgentRec {
    /// The kind as herdr reports it: `None` while it is hidden.
    fn reported_kind(&self) -> Option<String> {
        (!self.kind_hidden).then(|| self.kind.clone())
    }

    /// A status change numbered `seq`, with `completion_seq` as herdr 0.9.5 keeps it
    /// (`src/app/actions.rs`): coming to rest from `working`, or from `blocked` once the
    /// agent has worked, is completed work and takes this change's number; any other change
    /// clears it, so a start that goes straight to rest and a status that flickers never
    /// show a finished turn. A restored agent first seen `working` (it loads its
    /// conversation) shows one when it rests: herdr cannot tell that from a turn. `idle` and
    /// `done` are one state to herdr (`done` is `idle` not yet seen), so a change between
    /// them keeps it.
    fn change_status(&mut self, status: AgentStatus, seq: u64) {
        let resting = |s: &AgentStatus| matches!(s, AgentStatus::Idle | AgentStatus::Done);
        let from_work = self.status == AgentStatus::Working
            || (self.status == AgentStatus::Blocked && self.worked);
        if resting(&status) {
            if from_work {
                self.completion_seq = Some(seq);
            } else if !resting(&self.status) {
                self.completion_seq = None;
            }
        } else {
            self.completion_seq = None;
        }
        self.worked |= status == AgentStatus::Working;
        self.status = status;
        self.state_change_seq = seq;
    }
}

/// A process in a pane's foreground other than its shell.
#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    argv: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct PaneRec {
    terminal_id: String,
    label: Option<String>,
    cwd: Option<String>,
    title: Option<String>,
    display_agent: Option<String>,
    state_labels: BTreeMap<String, String>,
    tokens: BTreeMap<String, String>,
    agent: Option<AgentRec>,
    session: Option<AgentSessionInfo>,
    screen: String,
    keys: Vec<String>,
    /// Bytes a terminal controller sent ([`Model::typed`]).
    typed: Vec<u8>,
    /// The environment given when the pane was created.
    env: BTreeMap<String, String>,
    shell_pid: u32,
    tty: String,
    /// `None`: the shell is in the foreground.
    foreground: Option<Proc>,
    restore_error: Option<String>,
}

/// One agent of the model: the pane it runs in and its unique id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentKey {
    pub(crate) pane_id: String,
    pub(crate) agent_id: u64,
}

/// What a request made the model emit: an entry of the event history.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub(crate) enum Emit {
    Lifecycle(Event),
    /// A status change. herdr keeps it in the history as
    /// `pane_agent_status_changed`, which has no global subscription; only
    /// the per-pane status entries of that pane pick it up.
    Status(PaneAgentStatusChangedEvent),
}

/// What a test says the pane's shell runs for a launch line: given the agent kind, the
/// arguments and the pane's environment, the argv of the process that leads the pane's
/// foreground job, or `None` for the default ([`agent_process_argv`]). See
/// [`Model::run_launches`].
type RunLaunch =
    dyn Fn(&str, &[String], &BTreeMap<String, String>) -> Option<Vec<String>> + Send + Sync;

/// A [`RunLaunch`] the model can hold and clone.
#[derive(Clone)]
struct LaunchRunner(Arc<RunLaunch>);

impl std::fmt::Debug for LaunchRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LaunchRunner(..)")
    }
}

/// The fake session.
#[derive(Debug, Clone)]
pub struct Model {
    pub version: String,
    pub protocol: u32,
    pub capabilities: Option<ServerCapabilities>,
    workspaces: Vec<WsRec>,
    focused_ws: usize,
    panes: BTreeMap<String, PaneRec>,
    next_ws: u64,
    next_terminal: u64,
    next_pid: u32,
    next_agent: u64,
    seq: u64,
    notifications: Vec<NotificationShowParams>,
    /// Agent kinds whose process renames itself, so herdr reads its `argv0` and no argv (Pi
    /// 1.6.1 under herdr 0.9.5, live check of 29 Nov). See [`Model::hide_argv`].
    argv_hidden: std::collections::BTreeSet<String>,
    /// Agent rows carry no `completion_seq`. See [`Model::omit_completion_seq`].
    completion_seq_omitted: bool,
    /// A started agent shows `working` before it is ready. See [`Model::work_before_ready`].
    work_before_ready: bool,
    /// The size of every tab: herdr lays a tab out in the window the client gives it.
    area: PaneLayoutRect,
    /// What the pane's shell runs for a launch line. See [`Model::run_launches`].
    launches: Option<LaunchRunner>,
}

impl Default for Model {
    fn default() -> Self {
        let mut model = Model {
            version: crate::HERDR_REFERENCE_VERSION.to_owned(),
            protocol: 22,
            capabilities: Some(ServerCapabilities {
                live_handoff: true,
                detached_server_daemon: true,
                endpoint_protocol_generation: Some(1),
                surface_interest: true,
                health_check: true,
                ssh_agent_registration: false,
            }),
            workspaces: Vec::new(),
            focused_ws: 0,
            panes: BTreeMap::new(),
            next_ws: 1,
            next_terminal: 1,
            next_pid: FIRST_PID,
            next_agent: 1,
            seq: 0,
            notifications: Vec::new(),
            argv_hidden: Default::default(),
            completion_seq_omitted: false,
            work_before_ready: false,
            area: AREA,
            launches: None,
        };
        model.add_workspace("main");
        model
    }
}

impl Model {
    /// From now on an agent of `kind` reports its `argv0` (its kind) and no argv in
    /// `pane.process_info`, as herdr 0.9.5 reports Pi 1.6.1, whose node process renames itself.
    pub fn hide_argv(&mut self, kind: &str) {
        self.argv_hidden.insert(kind.to_owned());
    }

    /// From now on `agent.start` asks `run` what the pane's shell runs for the launch line,
    /// as a shell finds the harness's name on the pane's `PATH`: `run` gets the agent kind,
    /// the arguments and the pane's environment, and returns the argv `pane.process_info`
    /// shows for the leader of the pane's foreground job, or `None` for the default.
    pub fn run_launches(
        &mut self,
        run: impl Fn(&str, &[String], &BTreeMap<String, String>) -> Option<Vec<String>>
            + Send
            + Sync
            + 'static,
    ) {
        self.launches = Some(LaunchRunner(Arc::new(run)));
    }

    /// From now on no agent row carries a `completion_seq`, as with a herdr from before
    /// 0.9.2, which did not report finished turns apart from other changes to `idle`.
    pub fn omit_completion_seq(&mut self) {
        self.completion_seq_omitted = true;
    }

    /// From now on an agent that a start makes ready at rest has shown `working` first, as a
    /// harness does that loads a conversation when it is resumed. herdr marks the rest it is
    /// ready in as completed work ([`AgentRec::change_status`]), though no turn was done.
    pub fn work_before_ready(&mut self) {
        self.work_before_ready = true;
    }

    /// Every tab is `width` x `height` cells from now on, as when the owner's window
    /// changes size (200 x 50 by default).
    pub fn set_area(&mut self, width: u32, height: u32) {
        self.area = PaneLayoutRect {
            x: 0,
            y: 0,
            width,
            height,
        };
    }

    // -- seeding and inspection (test API) -----------------------------------

    /// Adds a workspace with one tab and one pane; returns the workspace id.
    pub fn add_workspace(&mut self, label: &str) -> String {
        let ws_idx = self.push_workspace(label.to_owned());
        self.new_tab(ws_idx, None, None, BTreeMap::new());
        self.workspaces[ws_idx].id.clone()
    }

    /// Adds a tab with one pane to a workspace; returns `(tab_id, pane_id)`.
    pub fn add_tab(&mut self, workspace_id: &str, label: Option<&str>) -> Option<(String, String)> {
        let ws_idx = self.ws_index(workspace_id)?;
        Some(self.new_tab(ws_idx, label.map(str::to_owned), None, BTreeMap::new()))
    }

    /// Adds a tab with one pane whose id is `pane_id`, as when herdr hands out the id of a
    /// pane that was closed before (herdr reuses pane ids). The pane gets a new terminal.
    /// Returns the tab id; `None` when the workspace does not exist or a pane has that id.
    pub fn add_tab_reusing_pane_id(
        &mut self,
        workspace_id: &str,
        pane_id: &str,
        label: Option<&str>,
    ) -> Option<String> {
        if self.panes.contains_key(pane_id) {
            return None;
        }
        let ws_idx = self.ws_index(workspace_id)?;
        let (tab_id, fresh) = self.new_tab(ws_idx, label.map(str::to_owned), None, BTreeMap::new());
        let record = self.panes.remove(&fresh)?;
        self.panes.insert(pane_id.to_owned(), record);
        let tab = self.workspaces[ws_idx]
            .tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)?;
        tab.root.rename_leaf(&fresh, pane_id);
        if tab.focused_pane == fresh {
            tab.focused_pane = pane_id.to_owned();
        }
        Some(tab_id)
    }

    /// Adds a workspace with one tab and one pane under the id `workspace_id`, as when herdr
    /// hands out the id of a workspace that was closed before. Returns the pane id; `None`
    /// when a workspace has that id.
    pub fn add_workspace_reusing_id(&mut self, workspace_id: &str, label: &str) -> Option<String> {
        if self.ws_index(workspace_id).is_some() {
            return None;
        }
        let ws_idx = self.push_workspace(label.to_owned());
        self.workspaces[ws_idx].id = workspace_id.to_owned();
        let (_, pane) = self.new_tab(ws_idx, None, None, BTreeMap::new());
        Some(pane)
    }

    /// Replaces a pane by a new one under the same id, in the same place, as when the pane
    /// is closed and herdr gives its id to the next pane it opens: a new terminal (id, tty,
    /// shell pid), no agent, an empty screen and no environment. `false` when no pane has
    /// that id.
    pub fn reopen_pane(&mut self, pane_id: &str) -> bool {
        if !self.panes.contains_key(pane_id) {
            return false;
        }
        let (terminal_id, tty, shell_pid) = self.new_terminal();
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        *pane = PaneRec {
            terminal_id,
            tty,
            shell_pid,
            cwd: pane.cwd.take(),
            ..PaneRec::default()
        };
        true
    }

    /// Makes a pane host an agent, as if herdr had detected one. The agent
    /// becomes the pane's foreground process with argv `[kind]`.
    pub fn add_agent(
        &mut self,
        pane_id: &str,
        name: Option<&str>,
        kind: &str,
        status: AgentStatus,
    ) -> bool {
        if !self.panes.contains_key(pane_id) {
            return false;
        }
        self.seq += 1;
        let seq = self.seq;
        let id = self.next_agent_id();
        let pid = self.next_pid();
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        pane.agent = Some(AgentRec {
            id,
            name: name.map(str::to_owned),
            kind: kind.to_owned(),
            kind_hidden: false,
            worked: status == AgentStatus::Working,
            status,
            launch_pending: false,
            interactive_ready: true,
            state_change_seq: seq,
            completion_seq: None,
        });
        pane.foreground = Some(Proc {
            pid,
            argv: vec![kind.to_owned()],
        });
        true
    }

    /// The environment the pane was created with (`tab.create`,
    /// `pane.split`, `workspace.create`). Empty for a pane created without
    /// one, by the seeding calls, or after [`FakeHerdr::restart_like_herdr`];
    /// `None` for a pane that does not exist.
    ///
    /// [`FakeHerdr::restart_like_herdr`]: super::FakeHerdr::restart_like_herdr
    pub fn pane_env(&self, pane_id: &str) -> Option<&BTreeMap<String, String>> {
        self.panes.get(pane_id).map(|pane| &pane.env)
    }

    /// What `pane.process_info` answers for the pane; `None` for a pane
    /// that does not exist or has a `restore_error` (no terminal).
    ///
    /// A pane whose shell is in the foreground lists that shell
    /// (`foreground_process_group_id == shell_pid`). After `agent.start`
    /// (or [`Model::add_agent`]) the agent is the foreground process with
    /// argv `[kind] + args`.
    pub fn process_info(&self, pane_id: &str) -> Option<PaneProcessInfo> {
        let pane = self.panes.get(pane_id)?;
        if pane.restore_error.is_some() || self.locate(pane_id).is_none() {
            return None;
        }
        let (group, entry) = match &pane.foreground {
            None => (
                pane.shell_pid,
                ProcessInfoEntry {
                    pid: Some(pane.shell_pid),
                    name: SHELL_NAME.to_owned(),
                    argv: Some(vec![SHELL_ARGV0.to_owned()]),
                    argv0: Some(SHELL_ARGV0.to_owned()),
                    cmdline: Some(SHELL_ARGV0.to_owned()),
                    cwd: pane.cwd.clone(),
                },
            ),
            Some(process) => {
                let base = process
                    .argv
                    .first()
                    .map(|first| first.rsplit('/').next().unwrap_or(first).to_owned())
                    .unwrap_or_default();
                let hidden = self.argv_hidden.contains(&base);
                (
                    process.pid,
                    ProcessInfoEntry {
                        pid: Some(process.pid),
                        name: if hidden {
                            "node".to_owned()
                        } else {
                            base.clone()
                        },
                        argv: (!hidden).then(|| process.argv.clone()),
                        argv0: if hidden {
                            Some(base)
                        } else {
                            process.argv.first().cloned()
                        },
                        cmdline: (!hidden).then(|| process.argv.join(" ")),
                        cwd: pane.cwd.clone(),
                    },
                )
            }
        };
        Some(PaneProcessInfo {
            pane_id: pane_id.to_owned(),
            shell_pid: Some(pane.shell_pid),
            foreground_process_group_id: Some(group),
            tty: Some(pane.tty.clone()),
            foreground_processes: vec![entry],
        })
    }

    /// Replaces the argv of the pane's foreground process, as when the
    /// launch line arrived garbled. With the shell in
    /// the foreground, a new foreground process with this argv is put in
    /// front of it. The agent row, if any, is not touched. Returns `false`
    /// for a pane that does not exist.
    pub fn set_process_argv(&mut self, pane_id: &str, argv: Vec<String>) -> bool {
        if !self.panes.contains_key(pane_id) {
            return false;
        }
        let pid = self.next_pid();
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        match &mut pane.foreground {
            Some(process) => process.argv = argv,
            None => pane.foreground = Some(Proc { pid, argv }),
        }
        true
    }

    /// Puts the pane's shell back in the foreground. The agent row, if any,
    /// stays; herdr then refuses `agent.prompt` with `agent_not_ready`
    /// ("no longer the pane foreground process"). Returns
    /// `false` for a pane that does not exist.
    pub fn set_foreground_shell(&mut self, pane_id: &str) -> bool {
        match self.panes.get_mut(pane_id) {
            Some(pane) => {
                pane.foreground = None;
                true
            }
            None => false,
        }
    }

    /// The pane's agent exits: its row leaves `agent.list`, the reported
    /// agent session is cleared and the shell is back in the foreground.
    /// No event is emitted (herdr's `pane_agent_detected` with `released`
    /// is not modelled); a poller sees the row gone. Returns `false` when
    /// the pane does not exist or hosts no agent.
    pub fn exit_agent(&mut self, pane_id: &str) -> bool {
        match self.panes.get_mut(pane_id) {
            Some(pane) if pane.agent.is_some() => {
                pane.agent = None;
                pane.session = None;
                pane.foreground = None;
                true
            }
            _ => false,
        }
    }

    /// Hides (`false`) or shows (`true`) the kind of the pane's agent: herdr then lists the
    /// agent with its name and terminal but `agent: null`, as it lists Codex 0.154.0 while it
    /// starts and while it shuts down. Returns `false`
    /// when the pane does not exist or hosts no agent.
    pub fn set_agent_kind_reported(&mut self, pane_id: &str, reported: bool) -> bool {
        match self.panes.get_mut(pane_id).and_then(|p| p.agent.as_mut()) {
            Some(agent) => {
                agent.kind_hidden = !reported;
                true
            }
            None => false,
        }
    }

    /// Marks a pane as one whose saved directory is gone (`true`), as herdr
    /// lists it after a restart: the pane stays in
    /// `pane.list` and the snapshot with `restore_error` set, has no agent
    /// and no process, and `pane.read` and `pane.process_info` answer
    /// `pane_not_found`; `pane.get` and `pane.close` work. The row keeps its
    /// `terminal_id`, as the live row did. `false` clears the mark; the
    /// pane then runs a fresh shell. Returns `false` for a pane that does
    /// not exist.
    pub fn set_restore_error(&mut self, pane_id: &str, gone: bool) -> bool {
        if !self.panes.contains_key(pane_id) {
            return false;
        }
        let pid = self.next_pid();
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        if gone {
            pane.agent = None;
            pane.session = None;
            pane.foreground = None;
            pane.restore_error = Some(RESTORE_ERROR_MESSAGE.to_owned());
        } else if pane.restore_error.take().is_some() {
            pane.foreground = None;
            pane.shell_pid = pid;
        }
        true
    }

    /// Replaces the screen text `pane.read` returns.
    pub fn set_screen(&mut self, pane_id: &str, text: &str) -> bool {
        match self.panes.get_mut(pane_id) {
            Some(pane) => {
                pane.screen = text.to_owned();
                true
            }
            None => false,
        }
    }

    /// Everything typed into a pane through `pane.send_*` and `agent.prompt`.
    pub fn screen(&self, pane_id: &str) -> Option<&str> {
        self.panes.get(pane_id).map(|pane| pane.screen.as_str())
    }

    /// Keys sent through `pane.send_keys` / `pane.send_input`.
    pub fn keys(&self, pane_id: &str) -> Option<&[String]> {
        self.panes.get(pane_id).map(|pane| pane.keys.as_slice())
    }

    /// Every byte a terminal controller (`terminal session control`) sent to a pane.
    pub fn typed(&self, pane_id: &str) -> Option<&[u8]> {
        self.panes.get(pane_id).map(|pane| pane.typed.as_slice())
    }

    /// The pane a terminal stream's target names: a pane id or a terminal id.
    pub fn terminal_target(&self, target: &str) -> Option<(String, String)> {
        self.panes
            .iter()
            .find(|(id, pane)| id.as_str() == target || pane.terminal_id == target)
            .map(|(id, pane)| (id.clone(), pane.terminal_id.clone()))
    }

    /// A controller's bytes: kept in [`Model::typed`], and echoed on the screen as a shell
    /// would (printable text, Enter as a new line, Backspace takes the last character, escape
    /// sequences leave no mark).
    pub(crate) fn terminal_input(&mut self, pane_id: &str, bytes: &[u8]) -> bool {
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        pane.typed.extend_from_slice(bytes);
        // An escape sequence (an arrow key, Alt with a key) moves nothing on this screen.
        let mut escape = false;
        for c in String::from_utf8_lossy(bytes).chars() {
            if escape {
                escape = !(c.is_ascii_alphabetic() || c == '~');
                continue;
            }
            match c {
                '\u{1b}' => escape = true,
                '\r' | '\n' => pane.screen.push('\n'),
                '\u{7f}' | '\u{8}' => {
                    if !pane.screen.ends_with('\n') {
                        pane.screen.pop();
                    }
                }
                c if c.is_control() => {}
                c => pane.screen.push(c),
            }
        }
        true
    }

    pub fn notifications(&self) -> &[NotificationShowParams] {
        &self.notifications
    }

    pub fn pane_exists(&self, pane_id: &str) -> bool {
        self.panes.contains_key(pane_id)
    }

    /// Tab ids of a workspace in display order.
    pub fn tab_order(&self, workspace_id: &str) -> Vec<String> {
        self.ws_index(workspace_id)
            .map(|idx| {
                self.workspaces[idx]
                    .tabs
                    .iter()
                    .map(|tab| tab.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The full snapshot, as `session.snapshot` returns it.
    pub fn snapshot(&self) -> SessionSnapshot {
        let focused_ws = self.workspaces.get(self.focused_ws);
        let focused_tab = focused_ws.and_then(|ws| ws.tabs.get(ws.active_tab));
        SessionSnapshot {
            version: self.version.clone(),
            protocol: self.protocol,
            focused_workspace_id: focused_ws.map(|ws| ws.id.clone()),
            focused_tab_id: focused_tab.map(|tab| tab.id.clone()),
            focused_pane_id: focused_tab.map(|tab| tab.focused_pane.clone()),
            workspaces: (0..self.workspaces.len())
                .map(|idx| self.workspace_info(idx))
                .collect(),
            tabs: self.all_tabs().into(),
            panes: self.all_panes(None).into(),
            layouts: self
                .workspaces
                .iter()
                .enumerate()
                .flat_map(|(ws_idx, ws)| (0..ws.tabs.len()).map(move |tab_idx| (ws_idx, tab_idx)))
                .map(|(ws_idx, tab_idx)| self.layout_snapshot(ws_idx, tab_idx))
                .collect(),
            agents: self.agents().into(),
        }
    }

    /// Sets an agent's status and returns the change for status subscribers.
    pub(crate) fn set_agent_status(
        &mut self,
        pane_id: &str,
        status: AgentStatus,
    ) -> Option<PaneAgentStatusChangedEvent> {
        self.seq += 1;
        let seq = self.seq;
        let workspace_id = self
            .locate(pane_id)
            .map(|(ws, _)| self.workspaces[ws].id.clone())?;
        let pane = self.panes.get_mut(pane_id)?;
        let agent = pane.agent.as_mut()?;
        agent.change_status(status.clone(), seq);
        agent.launch_pending = false;
        agent.interactive_ready = true;
        Some(PaneAgentStatusChangedEvent {
            pane_id: pane_id.to_owned(),
            workspace_id,
            agent_status: status,
            agent: agent.reported_kind(),
            title: pane.title.clone(),
            display_agent: pane.display_agent.clone(),
            state_labels: pane.state_labels.clone(),
        })
    }

    /// Status and presentation of a pane as a per-pane status subscription
    /// sees them (herdr probes `pane.get`, `src/api/subscriptions.rs:211`).
    pub(crate) fn status_snapshot(&self, pane_id: &str) -> Option<PaneAgentStatusChangedEvent> {
        let pane = self.pane_info(pane_id)?;
        Some(PaneAgentStatusChangedEvent {
            pane_id: pane.pane_id,
            workspace_id: pane.workspace_id,
            agent_status: pane.agent_status,
            agent: pane.agent,
            title: pane.title,
            display_agent: pane.display_agent,
            state_labels: pane.state_labels,
        })
    }

    // -- lookups ---------------------------------------------------------------

    fn ws_index(&self, workspace_id: &str) -> Option<usize> {
        self.workspaces.iter().position(|ws| ws.id == workspace_id)
    }

    fn tab_index(&self, tab_id: &str) -> Option<(usize, usize)> {
        self.workspaces.iter().enumerate().find_map(|(ws_idx, ws)| {
            ws.tabs
                .iter()
                .position(|tab| tab.id == tab_id)
                .map(|tab_idx| (ws_idx, tab_idx))
        })
    }

    /// Workspace and tab index of a pane.
    fn locate(&self, pane_id: &str) -> Option<(usize, usize)> {
        self.workspaces.iter().enumerate().find_map(|(ws_idx, ws)| {
            ws.tabs
                .iter()
                .position(|tab| tab.root.contains(pane_id))
                .map(|tab_idx| (ws_idx, tab_idx))
        })
    }

    fn pane_or_focused(&self, pane_id: Option<&str>) -> Result<String, Failure> {
        match pane_id {
            Some(id) if self.locate(id).is_some() => Ok(id.to_owned()),
            Some(_) => fail("pane_not_found", "pane not found"),
            None => self
                .workspaces
                .get(self.focused_ws)
                .and_then(|ws| ws.tabs.get(ws.active_tab))
                .map(|tab| tab.focused_pane.clone())
                .ok_or(("pane_not_found".to_owned(), "pane not found".to_owned())),
        }
    }

    fn resolve_agent(&self, target: &str) -> Result<String, Failure> {
        let by_name: Vec<&String> = self
            .panes
            .iter()
            .filter(|(_, pane)| {
                pane.agent
                    .as_ref()
                    .is_some_and(|agent| agent.name.as_deref() == Some(target))
            })
            .map(|(id, _)| id)
            .collect();
        match by_name.as_slice() {
            [one] => return Ok((*one).clone()),
            [] => {}
            _ => {
                return fail(
                    "agent_target_ambiguous",
                    format!("agent target {target} is ambiguous"),
                )
            }
        }
        self.panes
            .iter()
            .find(|(id, pane)| id.as_str() == target || pane.terminal_id == target)
            .filter(|(_, pane)| pane.agent.is_some())
            .map(|(id, _)| id.clone())
            .ok_or((
                "agent_not_found".to_owned(),
                format!("agent {target} not found"),
            ))
    }

    // -- records → wire types --------------------------------------------------

    fn workspace_info(&self, ws_idx: usize) -> WorkspaceInfo {
        let ws = &self.workspaces[ws_idx];
        let mut leaves = Vec::new();
        ws.tabs.iter().for_each(|tab| tab.root.leaves(&mut leaves));
        WorkspaceInfo {
            workspace_id: ws.id.clone(),
            number: ws.number,
            label: ws.label.clone(),
            focused: ws_idx == self.focused_ws,
            pane_count: leaves.len() as u64,
            tab_count: ws.tabs.len() as u64,
            active_tab_id: ws
                .tabs
                .get(ws.active_tab)
                .map(|tab| tab.id.clone())
                .unwrap_or_default(),
            agent_status: self.rollup(&leaves),
            tokens: BTreeMap::new(),
            worktree: None,
        }
    }

    fn tab_info(&self, ws_idx: usize, tab_idx: usize) -> TabInfo {
        let ws = &self.workspaces[ws_idx];
        let tab = &ws.tabs[tab_idx];
        let mut leaves = Vec::new();
        tab.root.leaves(&mut leaves);
        TabInfo {
            tab_id: tab.id.clone(),
            workspace_id: ws.id.clone(),
            number: tab.number,
            label: tab.label.clone(),
            focused: ws_idx == self.focused_ws && tab_idx == ws.active_tab,
            pane_count: leaves.len() as u64,
            agent_status: self.rollup(&leaves),
        }
    }

    fn rollup(&self, pane_ids: &[String]) -> AgentStatus {
        let statuses: Vec<&AgentStatus> = pane_ids
            .iter()
            .filter_map(|id| self.panes.get(id)?.agent.as_ref())
            .map(|agent| &agent.status)
            .collect();
        for wanted in [
            AgentStatus::Blocked,
            AgentStatus::Working,
            AgentStatus::Done,
            AgentStatus::Idle,
        ] {
            if statuses.contains(&&wanted) {
                return wanted;
            }
        }
        AgentStatus::Unknown
    }

    fn tabs_of(&self, ws_idx: usize) -> Vec<TabInfo> {
        (0..self.workspaces[ws_idx].tabs.len())
            .map(|tab_idx| self.tab_info(ws_idx, tab_idx))
            .collect()
    }

    fn all_tabs(&self) -> Vec<TabInfo> {
        (0..self.workspaces.len())
            .flat_map(|ws_idx| self.tabs_of(ws_idx))
            .collect()
    }

    fn pane_info(&self, pane_id: &str) -> Option<PaneInfo> {
        let (ws_idx, tab_idx) = self.locate(pane_id)?;
        let ws = &self.workspaces[ws_idx];
        let tab = &ws.tabs[tab_idx];
        let pane = self.panes.get(pane_id)?;
        Some(PaneInfo {
            pane_id: pane_id.to_owned(),
            terminal_id: pane.terminal_id.clone(),
            workspace_id: ws.id.clone(),
            tab_id: tab.id.clone(),
            focused: ws_idx == self.focused_ws
                && tab_idx == ws.active_tab
                && tab.focused_pane == pane_id,
            cwd: pane.cwd.clone(),
            foreground_cwd: None,
            restore_error: pane.restore_error.clone(),
            label: pane.label.clone(),
            agent: pane.agent.as_ref().and_then(AgentRec::reported_kind),
            title: pane.title.clone(),
            terminal_title: None,
            terminal_title_stripped: None,
            display_agent: pane.display_agent.clone(),
            agent_status: pane
                .agent
                .as_ref()
                .map(|agent| agent.status.clone())
                .unwrap_or_default(),
            state_labels: pane.state_labels.clone(),
            tokens: pane.tokens.clone(),
            agent_session: pane.session.clone(),
            scroll: None,
            revision: 0,
        })
    }

    fn all_panes(&self, ws_idx: Option<usize>) -> Vec<PaneInfo> {
        let mut out = Vec::new();
        for (idx, ws) in self.workspaces.iter().enumerate() {
            if ws_idx.is_some_and(|wanted| wanted != idx) {
                continue;
            }
            let mut leaves = Vec::new();
            ws.tabs.iter().for_each(|tab| tab.root.leaves(&mut leaves));
            out.extend(leaves.iter().filter_map(|id| self.pane_info(id)));
        }
        out
    }

    fn agent_info(&self, pane_id: &str) -> Option<AgentInfo> {
        let pane = self.pane_info(pane_id)?;
        let record = self.panes.get(pane_id)?;
        let agent = record.agent.as_ref()?;
        Some(AgentInfo {
            terminal_id: pane.terminal_id,
            name: agent.name.clone(),
            agent: agent.reported_kind(),
            title: pane.title,
            terminal_title: None,
            terminal_title_stripped: None,
            display_agent: pane.display_agent,
            agent_status: agent.status.clone(),
            screen_detection_skipped: false,
            state_labels: pane.state_labels,
            tokens: pane.tokens,
            agent_session: pane.agent_session,
            workspace_id: pane.workspace_id,
            tab_id: pane.tab_id,
            pane_id: pane.pane_id,
            focused: pane.focused,
            launch_pending: agent.launch_pending,
            interactive_ready: agent.interactive_ready,
            state_change_seq: agent.state_change_seq,
            completion_seq: agent
                .completion_seq
                .filter(|_| !self.completion_seq_omitted),
            cwd: pane.cwd,
            foreground_cwd: None,
            revision: 0,
        })
    }

    fn agents(&self) -> Vec<AgentInfo> {
        self.all_panes(None)
            .iter()
            .filter_map(|pane| self.agent_info(&pane.pane_id))
            .collect()
    }

    fn layout_snapshot(&self, ws_idx: usize, tab_idx: usize) -> PaneLayoutSnapshot {
        let ws = &self.workspaces[ws_idx];
        let tab = &ws.tabs[tab_idx];
        let mut panes = Vec::new();
        let mut splits = Vec::new();
        tab.root
            .geometry(self.area, &mut Vec::new(), &mut panes, &mut splits);
        PaneLayoutSnapshot {
            workspace_id: ws.id.clone(),
            tab_id: tab.id.clone(),
            zoomed: false,
            area: self.area,
            focused_pane_id: tab.focused_pane.clone(),
            panes: panes
                .into_iter()
                .map(|(pane_id, rect)| PaneLayoutPane {
                    focused: pane_id == tab.focused_pane,
                    pane_id,
                    rect,
                })
                .collect(),
            splits: splits.into_iter().map(|(_, split)| split).collect(),
        }
    }

    fn layout_description(&self, ws_idx: usize, tab_idx: usize) -> LayoutDescription {
        let ws = &self.workspaces[ws_idx];
        let tab = &ws.tabs[tab_idx];
        LayoutDescription {
            workspace_id: ws.id.clone(),
            tab_id: tab.id.clone(),
            zoomed: false,
            focused_pane_id: tab.focused_pane.clone(),
            root: tab.root.describe(&self.panes),
        }
    }

    // -- mutations -------------------------------------------------------------

    fn next_pid(&mut self) -> u32 {
        let pid = self.next_pid;
        self.next_pid += 1;
        pid
    }

    fn next_agent_id(&mut self) -> u64 {
        let id = self.next_agent;
        self.next_agent += 1;
        id
    }

    /// A new terminal: id, tty and shell pid.
    fn new_terminal(&mut self) -> (String, String, u32) {
        let number = self.next_terminal;
        self.next_terminal += 1;
        (
            format!("term_{number}"),
            format!("/dev/ttys{number:03}"),
            self.next_pid(),
        )
    }

    fn new_pane(
        &mut self,
        ws_idx: usize,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
    ) -> String {
        let ws = &mut self.workspaces[ws_idx];
        let pane_id = format!("{}:p{}", ws.id, ws.next_pane);
        ws.next_pane += 1;
        let (terminal_id, tty, shell_pid) = self.new_terminal();
        self.panes.insert(
            pane_id.clone(),
            PaneRec {
                terminal_id,
                cwd,
                env,
                shell_pid,
                tty,
                ..PaneRec::default()
            },
        );
        pane_id
    }

    fn new_tab(
        &mut self,
        ws_idx: usize,
        label: Option<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
    ) -> (String, String) {
        let pane_id = self.new_pane(ws_idx, cwd, env);
        let tab_id = self.push_tab(ws_idx, label, pane_id.clone());
        (tab_id, pane_id)
    }

    /// Appends an empty workspace; returns its index.
    fn push_workspace(&mut self, label: String) -> usize {
        let number = self.next_ws;
        self.next_ws += 1;
        self.workspaces.push(WsRec {
            id: format!("w{number}"),
            number,
            label,
            tabs: Vec::new(),
            active_tab: 0,
            next_tab: 1,
            next_pane: 1,
        });
        self.workspaces.len() - 1
    }

    /// What a herdr restart does to the session:
    /// workspaces, tabs, pane ids, labels, cwd, layout and focus survive;
    /// every pane gets a new terminal (new terminal id, tty and shell pid,
    /// the shell in the foreground) and loses its agent row, agent session,
    /// environment, screen, keys, metadata (title, display agent, state
    /// labels) and tokens. A `restore_error` stays. The counter behind `state_change_seq`
    /// and `completion_seq` starts again: herdr keeps it in memory.
    pub(crate) fn restart_like_herdr(&mut self) {
        self.seq = 0;
        let pane_ids: Vec<String> = self.panes.keys().cloned().collect();
        for pane_id in pane_ids {
            let (terminal_id, tty, shell_pid) = self.new_terminal();
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                *pane = PaneRec {
                    terminal_id,
                    tty,
                    shell_pid,
                    label: pane.label.take(),
                    cwd: pane.cwd.take(),
                    restore_error: pane.restore_error.take(),
                    ..PaneRec::default()
                };
            }
        }
    }

    fn push_tab(&mut self, ws_idx: usize, label: Option<String>, root_pane: String) -> String {
        let ws = &mut self.workspaces[ws_idx];
        let number = ws.next_tab;
        ws.next_tab += 1;
        let tab_id = format!("{}:t{number}", ws.id);
        ws.tabs.push(TabRec {
            id: tab_id.clone(),
            number,
            label: label.unwrap_or_else(|| number.to_string()),
            root: Node::Leaf(root_pane.clone()),
            focused_pane: root_pane,
        });
        tab_id
    }

    /// Detaches a pane from its tab. Closes the tab, and the workspace, when
    /// they become empty. Returns `(closed_tab_id, closed_workspace_id)`.
    fn detach(&mut self, pane_id: &str) -> (Option<String>, Option<String>) {
        let Some((ws_idx, tab_idx)) = self.locate(pane_id) else {
            return (None, None);
        };
        let tab = &mut self.workspaces[ws_idx].tabs[tab_idx];
        let root = std::mem::replace(&mut tab.root, Node::Leaf(String::new()));
        match root.without(pane_id) {
            Some(rest) => {
                if tab.focused_pane == pane_id {
                    let mut leaves = Vec::new();
                    rest.leaves(&mut leaves);
                    tab.focused_pane = leaves.into_iter().next().unwrap_or_default();
                }
                tab.root = rest;
                (None, None)
            }
            None => {
                let closed_tab = self.remove_tab(ws_idx, tab_idx);
                let closed_ws = self.remove_workspace_if_empty(ws_idx);
                (Some(closed_tab), closed_ws)
            }
        }
    }

    fn remove_tab(&mut self, ws_idx: usize, tab_idx: usize) -> String {
        let ws = &mut self.workspaces[ws_idx];
        let tab = ws.tabs.remove(tab_idx);
        if ws.active_tab >= ws.tabs.len() {
            ws.active_tab = ws.tabs.len().saturating_sub(1);
        }
        tab.id
    }

    fn remove_workspace_if_empty(&mut self, ws_idx: usize) -> Option<String> {
        if !self.workspaces[ws_idx].tabs.is_empty() {
            return None;
        }
        let ws = self.workspaces.remove(ws_idx);
        if self.focused_ws >= self.workspaces.len() {
            self.focused_ws = self.workspaces.len().saturating_sub(1);
        }
        Some(ws.id)
    }

    // -- request handling ------------------------------------------------------

    /// Answers one request and lists the events it causes.
    pub(crate) fn handle(&mut self, method: Method, raw: Value, emit: &mut Vec<Emit>) -> Handled {
        match method {
            Method::Ping => ok(Pong {
                version: self.version.clone(),
                protocol: self.protocol,
                capabilities: self.capabilities.clone(),
            }),
            Method::SessionSnapshot => ok(SnapshotResult {
                snapshot: Box::new(self.snapshot()),
            }),
            Method::WorkspaceList => ok(WorkspaceListResult {
                workspaces: (0..self.workspaces.len())
                    .map(|idx| self.workspace_info(idx))
                    .collect(),
            }),
            Method::TabList => {
                let p: TabListParams = params(raw)?;
                let tabs = match p.workspace_id {
                    Some(id) => {
                        let ws_idx = self.ws_index(&id).ok_or_else(|| workspace_not_found(&id))?;
                        self.tabs_of(ws_idx)
                    }
                    None => self.all_tabs(),
                };
                ok(TabListResult { tabs: tabs.into() })
            }
            Method::TabGet => {
                let p: TabTarget = params(raw)?;
                let (ws_idx, tab_idx) = self
                    .tab_index(&p.tab_id)
                    .ok_or_else(|| tab_not_found(&p.tab_id))?;
                ok(TabInfoResult {
                    tab: self.tab_info(ws_idx, tab_idx),
                })
            }
            Method::TabCreate => self.tab_create(params(raw)?, emit),
            Method::TabRename => {
                let p: TabRenameParams = params(raw)?;
                let (ws_idx, tab_idx) = self
                    .tab_index(&p.tab_id)
                    .ok_or_else(|| tab_not_found(&p.tab_id))?;
                self.workspaces[ws_idx].tabs[tab_idx].label = p.label.clone();
                let tab = self.tab_info(ws_idx, tab_idx);
                emit.push(Emit::Lifecycle(Event::TabRenamed {
                    tab_id: tab.tab_id.clone(),
                    workspace_id: tab.workspace_id.clone(),
                    label: p.label,
                }));
                ok(TabInfoResult { tab })
            }
            Method::TabMove => self.tab_move(params(raw)?, emit),
            Method::TabClose => self.tab_close(params(raw)?, emit),
            Method::AgentList => ok(AgentListResult {
                agents: self.agents().into(),
            }),
            Method::AgentGet => {
                let p: AgentTarget = params(raw)?;
                let pane_id = self.resolve_agent(&p.target)?;
                let agent = self
                    .agent_info(&pane_id)
                    .ok_or_else(|| agent_not_found(&p.target))?;
                ok(AgentInfoResult { agent })
            }
            Method::AgentRename => {
                let p: AgentRenameParams = params(raw)?;
                let pane_id = self.resolve_agent(&p.target)?;
                // Not checked against herdr: an empty name is refused as at
                // `agent.start`, a name another agent holds as there too.
                if let Some(name) = &p.name {
                    if name.trim().is_empty() {
                        return fail("invalid_agent_name", "agent name must not be empty");
                    }
                    if self.panes.iter().any(|(id, pane)| {
                        id != &pane_id
                            && pane
                                .agent
                                .as_ref()
                                .is_some_and(|agent| agent.name.as_deref() == Some(name))
                    }) {
                        return fail(
                            "agent_name_taken",
                            format!("agent name {name} is already in use"),
                        );
                    }
                }
                if let Some(agent) = self
                    .panes
                    .get_mut(&pane_id)
                    .and_then(|pane| pane.agent.as_mut())
                {
                    agent.name = p.name;
                }
                let agent = self
                    .agent_info(&pane_id)
                    .ok_or_else(|| agent_not_found(&p.target))?;
                ok(AgentInfoResult { agent })
            }
            Method::WorkspaceCreate => self.workspace_create(params(raw)?, emit),
            Method::AgentStart => self
                .start_agent(params(raw)?, emit)
                .map(|(result, _)| result),
            Method::AgentPrompt => self
                .prompt_agent(params(raw)?, emit, true)
                .map(|(result, _)| result),
            Method::PaneProcessInfo => {
                let p: PaneProcessInfoParams = params(raw)?;
                let pane_id = self.pane_or_focused(p.pane_id.as_deref())?;
                // herdr: a pane without a terminal (restore_error) is
                // `pane_not_found`.
                let process_info = self
                    .process_info(&pane_id)
                    .ok_or_else(|| pane_not_found(&pane_id))?;
                ok(PaneProcessInfoResult { process_info })
            }
            Method::PaneList => {
                let p: PaneListParams = params(raw)?;
                let ws_idx = match p.workspace_id {
                    Some(id) => Some(self.ws_index(&id).ok_or_else(|| workspace_not_found(&id))?),
                    None => None,
                };
                ok(PaneListResult {
                    panes: self.all_panes(ws_idx).into(),
                })
            }
            Method::PaneGet => {
                let p: PaneTarget = params(raw)?;
                let pane = self
                    .pane_info(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                ok(PaneInfoResult { pane })
            }
            Method::PaneRead => {
                let p: PaneReadParams = params(raw)?;
                let pane = self
                    .pane_info(&p.pane_id)
                    .filter(|pane| pane.restore_error.is_none())
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                let screen = self.panes[&p.pane_id].screen.clone();
                let text = match p.lines {
                    Some(lines) => {
                        let all: Vec<&str> = screen.lines().collect();
                        all[all.len().saturating_sub(lines as usize)..].join("\n")
                    }
                    None => screen,
                };
                ok(PaneReadOutcome {
                    read: PaneReadResult {
                        pane_id: pane.pane_id,
                        workspace_id: pane.workspace_id,
                        tab_id: pane.tab_id,
                        source: p.source,
                        format: p.format,
                        text,
                        revision: 0,
                        truncated: false,
                    },
                })
            }
            Method::PaneLayout => {
                let p: PaneLayoutParams = params(raw)?;
                let pane_id = self.pane_or_focused(p.pane_id.as_deref())?;
                let (ws_idx, tab_idx) = self
                    .locate(&pane_id)
                    .ok_or_else(|| pane_not_found(&pane_id))?;
                ok(PaneLayoutResult {
                    layout: self.layout_snapshot(ws_idx, tab_idx),
                })
            }
            Method::PaneSplit => self.pane_split(params(raw)?, emit),
            Method::PaneSwap => self.pane_swap(params(raw)?, emit),
            Method::PaneMove => self.pane_move(params(raw)?, emit),
            Method::PaneResize => self.pane_resize(params(raw)?, emit),
            Method::PaneRename => {
                let p: PaneRenameParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                // herdr `src/app/api/panes.rs:1502`: a blank label clears it.
                pane.label = p
                    .label
                    .map(|label| label.trim().to_owned())
                    .filter(|label| !label.is_empty());
                let pane = self
                    .pane_info(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                ok(PaneInfoResult { pane })
            }
            Method::PaneSendText => {
                let p: PaneSendTextParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                pane.screen.push_str(&p.text);
                ok(OkResult {})
            }
            Method::PaneSendKeys => {
                let p: PaneSendKeysParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                press(pane, &p.keys);
                ok(OkResult {})
            }
            Method::PaneSendInput => {
                let p: PaneSendInputParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                pane.screen.push_str(&p.text);
                press(pane, &p.keys);
                ok(OkResult {})
            }
            Method::PaneReportAgentSession => {
                let p: PaneReportAgentSessionParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                if p.agent.trim().is_empty() {
                    return fail("invalid_agent", "agent must not be empty");
                }
                let reference = match (p.agent_session_id, p.agent_session_path) {
                    (Some(id), _) => Some((AgentSessionRefKind::Id, id)),
                    (None, Some(path)) => Some((AgentSessionRefKind::Path, path)),
                    (None, None) => None,
                };
                if let Some((kind, value)) = reference {
                    pane.session = Some(AgentSessionInfo {
                        source: p.source,
                        agent: p.agent,
                        kind,
                        value,
                    });
                }
                ok(OkResult {})
            }
            Method::PaneReportMetadata => {
                let p: PaneReportMetadataParams = params(raw)?;
                let pane = self
                    .panes
                    .get_mut(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                if p.clear_title {
                    pane.title = None;
                }
                if p.clear_display_agent {
                    pane.display_agent = None;
                }
                if p.clear_state_labels {
                    pane.state_labels.clear();
                }
                if let Some(title) = p.title {
                    pane.title = Some(title);
                }
                if let Some(display_agent) = p.display_agent {
                    pane.display_agent = Some(display_agent);
                }
                pane.state_labels.extend(p.state_labels);
                for (key, value) in p.tokens {
                    match value {
                        Some(value) => pane.tokens.insert(key, value),
                        None => pane.tokens.remove(&key),
                    };
                }
                if let Some(pane) = self.pane_info(&p.pane_id) {
                    emit.push(Emit::Lifecycle(Event::PaneUpdated { pane }));
                }
                ok(OkResult {})
            }
            Method::PaneFocus => {
                let p: PaneTarget = params(raw)?;
                let (ws_idx, tab_idx) = self
                    .locate(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                let workspace_id = self.workspaces[ws_idx].id.clone();
                self.focused_ws = ws_idx;
                self.workspaces[ws_idx].active_tab = tab_idx;
                self.workspaces[ws_idx].tabs[tab_idx].focused_pane = p.pane_id.clone();
                emit.push(Emit::Lifecycle(Event::PaneFocused {
                    pane_id: p.pane_id.clone(),
                    workspace_id,
                }));
                // herdr turns a `done` agent `idle` when its pane gets the focus.
                let done = self
                    .panes
                    .get(&p.pane_id)
                    .and_then(|pane| pane.agent.as_ref())
                    .is_some_and(|a| a.status == AgentStatus::Done);
                if done {
                    if let Some(change) = self.set_agent_status(&p.pane_id, AgentStatus::Idle) {
                        emit.push(Emit::Status(change));
                    }
                }
                // herdr `src/app/api/panes.rs:491-507`: the answer is the pane as it is
                // after the focus (`pane_info`), not a bare `ok`.
                let pane = self
                    .pane_info(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                ok(PaneInfoResult { pane })
            }
            Method::PaneClose => {
                let p: PaneTarget = params(raw)?;
                let (ws_idx, tab_idx) = self
                    .locate(&p.pane_id)
                    .ok_or_else(|| pane_not_found(&p.pane_id))?;
                let workspace_id = self.workspaces[ws_idx].id.clone();
                let tab_id = self.workspaces[ws_idx].tabs[tab_idx].id.clone();
                let workspace = self.workspace_info(ws_idx);
                let (_, closed_ws) = self.detach(&p.pane_id);
                self.panes.remove(&p.pane_id);
                emit.push(Emit::Lifecycle(Event::PaneClosed {
                    pane_id: p.pane_id,
                    workspace_id: workspace_id.clone(),
                }));
                if closed_ws.is_some() {
                    emit.push(Emit::Lifecycle(Event::WorkspaceClosed {
                        workspace_id,
                        workspace: Some(workspace),
                    }));
                } else if let Some((ws_idx, tab_idx)) = self.tab_index(&tab_id) {
                    // The tab keeps other panes: herdr reports its new layout
                    // (`src/app/api/panes.rs:2026-2028`).
                    emit.push(Emit::Lifecycle(Event::LayoutUpdated {
                        layout: self.layout_snapshot(ws_idx, tab_idx),
                    }));
                }
                ok(OkResult {})
            }
            Method::LayoutExport => {
                let p: LayoutExportParams = params(raw)?;
                let (ws_idx, tab_idx) =
                    self.layout_target(p.tab_id.as_deref(), p.pane_id.as_deref())?;
                ok(LayoutExportResult {
                    layout: self.layout_description(ws_idx, tab_idx),
                })
            }
            Method::LayoutSetSplitRatio => {
                let p: LayoutSetSplitRatioParams = params(raw)?;
                if !p.ratio.is_finite() {
                    return fail("invalid_ratio", "ratio must be finite");
                }
                let (ws_idx, tab_idx) =
                    self.layout_target(p.tab_id.as_deref(), p.pane_id.as_deref())?;
                let Some(ratio) = self.workspaces[ws_idx].tabs[tab_idx].root.ratio_at(&p.path)
                else {
                    return fail("split_not_found", "split path not found");
                };
                // herdr clamps to 0.1..=0.9 (`src/layout.rs:295`).
                *ratio = p.ratio.clamp(0.1, 0.9);
                emit.push(Emit::Lifecycle(Event::LayoutUpdated {
                    layout: self.layout_snapshot(ws_idx, tab_idx),
                }));
                ok(LayoutSplitRatioSet {
                    layout: self.layout_description(ws_idx, tab_idx),
                })
            }
            Method::NotificationShow => {
                let p: NotificationShowParams = params(raw)?;
                if p.title.trim().is_empty() {
                    return fail("invalid_params", "notification title must not be empty");
                }
                self.notifications.push(p);
                ok(NotificationShown {
                    shown: true,
                    reason: NotificationShowReason::Shown,
                })
            }
            Method::EventsSubscribe => ok(SubscriptionStarted {}),
        }
    }

    fn layout_target(
        &self,
        tab_id: Option<&str>,
        pane_id: Option<&str>,
    ) -> Result<(usize, usize), Failure> {
        let not_found = || {
            (
                "layout_not_found".to_owned(),
                "layout target not found".to_owned(),
            )
        };
        match (tab_id, pane_id) {
            (Some(tab_id), _) => self.tab_index(tab_id).ok_or_else(not_found),
            (None, Some(pane_id)) => self.locate(pane_id).ok_or_else(not_found),
            (None, None) => {
                let ws = self.workspaces.get(self.focused_ws).ok_or_else(not_found)?;
                Ok((self.focused_ws, ws.active_tab))
            }
        }
    }

    fn tab_create(&mut self, p: TabCreateParams, emit: &mut Vec<Emit>) -> Handled {
        let ws_idx = match &p.workspace_id {
            Some(id) => self.ws_index(id).ok_or_else(|| workspace_not_found(id))?,
            None if self.workspaces.is_empty() => {
                return fail("workspace_not_found", "no active workspace")
            }
            None => self.focused_ws,
        };
        let (tab_id, pane_id) = self.new_tab(ws_idx, p.label, p.cwd, p.env);
        let tab_idx = self.workspaces[ws_idx].tabs.len() - 1;
        if p.focus {
            self.focused_ws = ws_idx;
            self.workspaces[ws_idx].active_tab = tab_idx;
        }
        let tab = self.tab_info(ws_idx, tab_idx);
        let root_pane = self
            .pane_info(&pane_id)
            .ok_or_else(|| pane_not_found(&pane_id))?;
        debug_assert_eq!(tab.tab_id, tab_id);
        emit.push(Emit::Lifecycle(Event::TabCreated { tab: tab.clone() }));
        emit.push(Emit::Lifecycle(Event::PaneCreated {
            pane: root_pane.clone(),
        }));
        ok(TabCreated { tab, root_pane })
    }

    /// `workspace.create`: a new workspace with one tab and a root pane that
    /// gets `cwd` and `env`. Not checked against herdr's handler: the label
    /// defaults to the workspace number, a `source_workspace_id` that names
    /// no workspace is `workspace_not_found`, and without `cwd` the root
    /// pane takes the cwd of the source workspace's focused pane. Emits
    /// `workspace_created` only.
    fn workspace_create(&mut self, p: WorkspaceCreateParams, emit: &mut Vec<Emit>) -> Handled {
        let source_cwd = match &p.source_workspace_id {
            Some(id) => {
                let idx = self.ws_index(id).ok_or_else(|| workspace_not_found(id))?;
                let ws = &self.workspaces[idx];
                ws.tabs
                    .get(ws.active_tab)
                    .and_then(|tab| self.panes.get(&tab.focused_pane))
                    .and_then(|pane| pane.cwd.clone())
            }
            None => None,
        };
        let label = p.label.unwrap_or_else(|| self.next_ws.to_string());
        let ws_idx = self.push_workspace(label);
        let (_, pane_id) = self.new_tab(ws_idx, None, p.cwd.or(source_cwd), p.env);
        if p.focus {
            self.focused_ws = ws_idx;
        }
        let workspace = self.workspace_info(ws_idx);
        let tab = self.tab_info(ws_idx, 0);
        let root_pane = self
            .pane_info(&pane_id)
            .ok_or_else(|| pane_not_found(&pane_id))?;
        emit.push(Emit::Lifecycle(Event::WorkspaceCreated {
            workspace: workspace.clone(),
        }));
        ok(WorkspaceCreated {
            workspace,
            tab,
            root_pane,
        })
    }

    fn tab_move(&mut self, p: TabMoveParams, emit: &mut Vec<Emit>) -> Handled {
        let (ws_idx, source) = self
            .tab_index(&p.tab_id)
            .ok_or_else(|| tab_not_found(&p.tab_id))?;
        let ws = &mut self.workspaces[ws_idx];
        let insert = p.insert_index as usize;
        if insert > ws.tabs.len() {
            return fail(
                "tab_move_failed",
                format!("insert_index {} is out of bounds", p.insert_index),
            );
        }
        // herdr `Workspace::move_tab`, `src/workspace.rs:591`.
        let target = if source < insert {
            insert.saturating_sub(1)
        } else {
            insert
        }
        .min(ws.tabs.len().saturating_sub(1));
        let moved = source != target;
        if moved {
            let active_id = ws.tabs.get(ws.active_tab).map(|tab| tab.id.clone());
            let tab = ws.tabs.remove(source);
            ws.tabs.insert(target, tab);
            ws.active_tab = active_id
                .and_then(|id| ws.tabs.iter().position(|tab| tab.id == id))
                .unwrap_or(target);
        }
        let workspace_id = ws.id.clone();
        let tabs = self.tabs_of(ws_idx);
        if moved {
            emit.push(Emit::Lifecycle(Event::TabMoved {
                tab_id: p.tab_id,
                workspace_id,
                insert_index: p.insert_index,
                tabs: tabs.clone(),
            }));
        }
        ok(TabListResult { tabs: tabs.into() })
    }

    fn tab_close(&mut self, p: TabTarget, emit: &mut Vec<Emit>) -> Handled {
        let (ws_idx, tab_idx) = self
            .tab_index(&p.tab_id)
            .ok_or_else(|| tab_not_found(&p.tab_id))?;
        let workspace_id = self.workspaces[ws_idx].id.clone();
        let workspace = self.workspace_info(ws_idx);
        let mut leaves = Vec::new();
        self.workspaces[ws_idx].tabs[tab_idx]
            .root
            .leaves(&mut leaves);
        for pane_id in &leaves {
            self.panes.remove(pane_id);
        }
        self.remove_tab(ws_idx, tab_idx);
        emit.push(Emit::Lifecycle(Event::TabClosed {
            tab_id: p.tab_id,
            workspace_id: workspace_id.clone(),
        }));
        if self.remove_workspace_if_empty(ws_idx).is_some() {
            emit.push(Emit::Lifecycle(Event::WorkspaceClosed {
                workspace_id,
                workspace: Some(workspace),
            }));
        }
        ok(OkResult {})
    }

    fn pane_split(&mut self, p: PaneSplitParams, emit: &mut Vec<Emit>) -> Handled {
        let target = match (&p.target_pane_id, &p.workspace_id) {
            (Some(pane_id), _) => self.locate(pane_id).map(|_| pane_id.clone()),
            (None, Some(workspace_id)) => self
                .ws_index(workspace_id)
                .and_then(|idx| {
                    self.workspaces[idx]
                        .tabs
                        .get(self.workspaces[idx].active_tab)
                })
                .map(|tab| tab.focused_pane.clone()),
            (None, None) => self.pane_or_focused(None).ok(),
        };
        let Some(target) = target else {
            return fail("pane_not_found", "pane not found");
        };
        let (ws_idx, tab_idx) = self
            .locate(&target)
            .ok_or_else(|| pane_not_found(&target))?;
        let pane_id = self.new_pane(ws_idx, p.cwd, p.env);
        let ratio = p.ratio.unwrap_or(0.5).clamp(0.1, 0.9);
        let tab = &mut self.workspaces[ws_idx].tabs[tab_idx];
        tab.root.split_leaf(&target, &pane_id, &p.direction, ratio);
        if p.focus {
            tab.focused_pane = pane_id.clone();
        }
        let pane = self
            .pane_info(&pane_id)
            .ok_or_else(|| pane_not_found(&pane_id))?;
        emit.push(Emit::Lifecycle(Event::PaneCreated { pane: pane.clone() }));
        emit.push(Emit::Lifecycle(Event::LayoutUpdated {
            layout: self.layout_snapshot(ws_idx, tab_idx),
        }));
        ok(PaneInfoResult { pane })
    }

    fn pane_swap(&mut self, p: PaneSwapParams, emit: &mut Vec<Emit>) -> Handled {
        let source = match (&p.source_pane_id, &p.pane_id) {
            (Some(source), _) => source.clone(),
            (None, pane_id) => self.pane_or_focused(pane_id.as_deref())?,
        };
        let Some((ws_idx, tab_idx)) = self.locate(&source) else {
            return fail("pane_not_found", format!("pane {source} not found"));
        };
        let layout = self.layout_snapshot(ws_idx, tab_idx);
        let (target, reason) = match (&p.target_pane_id, &p.direction) {
            (Some(target), _) if *target == source => {
                (Some(target.clone()), Some(PaneSwapReason::SamePane))
            }
            (Some(target), _) => match self.locate(target) {
                Some(place) if place == (ws_idx, tab_idx) => (Some(target.clone()), None),
                Some(_) => (Some(target.clone()), Some(PaneSwapReason::CrossTab)),
                None => (Some(target.clone()), Some(PaneSwapReason::NotFound)),
            },
            (None, Some(direction)) => match neighbor(&layout, &source, direction) {
                Some(found) => (Some(found), None),
                None => (None, Some(PaneSwapReason::NoNeighbor)),
            },
            (None, None) => {
                return fail(
                    "invalid_pane_swap",
                    "pane.swap needs a direction or source_pane_id and target_pane_id",
                )
            }
        };
        let changed = reason.is_none();
        if let (true, Some(target)) = (changed, &target) {
            let root = &mut self.workspaces[ws_idx].tabs[tab_idx].root;
            root.rename_leaf(&source, "\u{0}swap");
            root.rename_leaf(target, &source);
            root.rename_leaf("\u{0}swap", target);
            emit.push(Emit::Lifecycle(Event::LayoutUpdated {
                layout: self.layout_snapshot(ws_idx, tab_idx),
            }));
        }
        let layout = self.layout_snapshot(ws_idx, tab_idx);
        ok(PaneSwapOutcome {
            swap: PaneSwapResult {
                changed,
                reason,
                source_pane_id: source,
                target_pane_id: target,
                focused_pane_id: layout.focused_pane_id.clone(),
                layout,
            },
        })
    }

    fn pane_move(&mut self, p: PaneMoveParams, emit: &mut Vec<Emit>) -> Handled {
        let (src_ws, src_tab) = self
            .locate(&p.pane_id)
            .ok_or_else(|| pane_not_found(&p.pane_id))?;
        let previous_workspace_id = self.workspaces[src_ws].id.clone();
        let previous_tab_id = self.workspaces[src_ws].tabs[src_tab].id.clone();

        // Resolve the destination before touching anything.
        enum Plan {
            IntoTab {
                tab_id: String,
                target: String,
                split: SplitDirection,
                ratio: f64,
            },
            NewTab {
                workspace_id: String,
                label: Option<String>,
            },
            NewWorkspace {
                label: Option<String>,
                tab_label: Option<String>,
            },
        }
        let plan = match p.destination {
            PaneMoveDestination::Tab {
                tab_id,
                target_pane_id,
                split,
                ratio,
            } => {
                let (ws_idx, tab_idx) = self
                    .tab_index(&tab_id)
                    .ok_or_else(|| tab_not_found(&tab_id))?;
                if tab_id == previous_tab_id {
                    // herdr: moving to the source tab is `changed: false`.
                    let pane = self
                        .pane_info(&p.pane_id)
                        .ok_or_else(|| pane_not_found(&p.pane_id))?;
                    let layout = self.layout_snapshot(src_ws, src_tab);
                    return ok(PaneMoveOutcome {
                        move_result: PaneMoveResult {
                            changed: false,
                            reason: Some(PaneMoveReason::SameTab),
                            previous_pane_id: p.pane_id,
                            previous_workspace_id,
                            previous_tab_id,
                            pane: Box::new(pane),
                            source_layout: None,
                            focused_pane_id: layout.focused_pane_id.clone(),
                            target_layout: Box::new(layout),
                            created_workspace: None,
                            created_tab: None,
                            closed_workspace_id: None,
                            closed_tab_id: None,
                        },
                    });
                }
                let tab = &self.workspaces[ws_idx].tabs[tab_idx];
                let target = match target_pane_id {
                    Some(target) if tab.root.contains(&target) => target,
                    // herdr `src/app/api/panes.rs:1074-1091`.
                    Some(target) if self.panes.contains_key(&target) => {
                        return fail(
                            "target_pane_not_found",
                            format!("target pane {target} is not in tab {tab_id}"),
                        )
                    }
                    Some(target) => {
                        return fail(
                            "target_pane_not_found",
                            format!("target pane {target} not found"),
                        )
                    }
                    None => tab.focused_pane.clone(),
                };
                Plan::IntoTab {
                    tab_id,
                    target,
                    split,
                    ratio: ratio.unwrap_or(0.5).clamp(0.1, 0.9),
                }
            }
            PaneMoveDestination::NewTab {
                workspace_id,
                label,
            } => {
                let workspace_id = workspace_id.unwrap_or_else(|| previous_workspace_id.clone());
                self.ws_index(&workspace_id)
                    .ok_or_else(|| workspace_not_found(&workspace_id))?;
                Plan::NewTab {
                    workspace_id,
                    label,
                }
            }
            PaneMoveDestination::NewWorkspace { label, tab_label } => {
                Plan::NewWorkspace { label, tab_label }
            }
        };

        let record = self
            .panes
            .remove(&p.pane_id)
            .ok_or_else(|| pane_not_found(&p.pane_id))?;
        let (closed_tab_id, closed_workspace_id) = self.detach(&p.pane_id);

        // A cross-workspace move assigns a new public pane id.
        let mut created_workspace = None;
        let mut created_tab = None;
        let dest_ws_id = match &plan {
            Plan::IntoTab { tab_id, .. } => self
                .tab_index(tab_id)
                .map(|(ws_idx, _)| self.workspaces[ws_idx].id.clone())
                .ok_or_else(|| tab_not_found(tab_id))?,
            Plan::NewTab { workspace_id, .. } => workspace_id.clone(),
            Plan::NewWorkspace { label, .. } => {
                let number = self.next_ws;
                self.next_ws += 1;
                let id = format!("w{number}");
                self.workspaces.push(WsRec {
                    id: id.clone(),
                    number,
                    label: label.clone().unwrap_or_else(|| number.to_string()),
                    tabs: Vec::new(),
                    active_tab: 0,
                    next_tab: 1,
                    next_pane: 1,
                });
                id
            }
        };
        let dest_ws = self
            .ws_index(&dest_ws_id)
            .ok_or_else(|| workspace_not_found(&dest_ws_id))?;
        let new_pane_id = if dest_ws_id == previous_workspace_id {
            p.pane_id.clone()
        } else {
            let ws = &mut self.workspaces[dest_ws];
            let id = format!("{}:p{}", ws.id, ws.next_pane);
            ws.next_pane += 1;
            id
        };
        self.panes.insert(new_pane_id.clone(), record);

        let dest_tab = match plan {
            Plan::IntoTab {
                tab_id,
                target,
                split,
                ratio,
            } => {
                let (ws_idx, tab_idx) = self
                    .tab_index(&tab_id)
                    .ok_or_else(|| tab_not_found(&tab_id))?;
                self.workspaces[ws_idx].tabs[tab_idx].root.split_leaf(
                    &target,
                    &new_pane_id,
                    &split,
                    ratio,
                );
                tab_idx
            }
            Plan::NewTab { label, .. } => {
                self.push_tab(dest_ws, label, new_pane_id.clone());
                let tab_idx = self.workspaces[dest_ws].tabs.len() - 1;
                created_tab = Some(self.tab_info(dest_ws, tab_idx));
                tab_idx
            }
            Plan::NewWorkspace { tab_label, .. } => {
                self.push_tab(dest_ws, tab_label, new_pane_id.clone());
                created_workspace = Some(self.workspace_info(dest_ws));
                created_tab = Some(self.tab_info(dest_ws, 0));
                0
            }
        };
        if p.focus {
            self.focused_ws = dest_ws;
            self.workspaces[dest_ws].active_tab = dest_tab;
            self.workspaces[dest_ws].tabs[dest_tab].focused_pane = new_pane_id.clone();
        }

        let pane = self
            .pane_info(&new_pane_id)
            .ok_or_else(|| pane_not_found(&new_pane_id))?;
        let source_layout = self
            .tab_index(&previous_tab_id)
            .map(|(ws_idx, tab_idx)| Box::new(self.layout_snapshot(ws_idx, tab_idx)));
        let target_layout = self.layout_snapshot(dest_ws, dest_tab);
        emit.push(Emit::Lifecycle(Event::PaneMoved {
            previous_pane_id: p.pane_id.clone(),
            previous_workspace_id: previous_workspace_id.clone(),
            previous_tab_id: previous_tab_id.clone(),
            pane: Box::new(pane.clone()),
            created_workspace: created_workspace.clone(),
            created_tab: created_tab.clone(),
            closed_workspace_id: closed_workspace_id.clone(),
            closed_tab_id: closed_tab_id.clone(),
        }));
        ok(PaneMoveOutcome {
            move_result: PaneMoveResult {
                changed: true,
                reason: None,
                previous_pane_id: p.pane_id,
                previous_workspace_id,
                previous_tab_id,
                pane: Box::new(pane),
                source_layout,
                focused_pane_id: target_layout.focused_pane_id.clone(),
                target_layout: Box::new(target_layout),
                created_workspace,
                created_tab,
                closed_workspace_id,
                closed_tab_id,
            },
        })
    }

    fn pane_resize(&mut self, p: PaneResizeParams, emit: &mut Vec<Emit>) -> Handled {
        let pane_id = self.pane_or_focused(p.pane_id.as_deref())?;
        let (ws_idx, tab_idx) = self
            .locate(&pane_id)
            .ok_or_else(|| pane_not_found(&pane_id))?;
        // herdr `src/app/api/panes.rs:734-739`: default 0.05, capped at 0.5.
        let amount = p
            .amount
            .filter(|amount| amount.is_finite())
            .unwrap_or(0.05)
            .abs()
            .min(0.5);
        let horizontal = matches!(p.direction, PaneDirection::Left | PaneDirection::Right);
        let grows = matches!(p.direction, PaneDirection::Right | PaneDirection::Down);
        let root = &mut self.workspaces[ws_idx].tabs[tab_idx].root;
        let changed = match nearest_split(root, &pane_id, horizontal) {
            Some(ratio) => {
                let before = *ratio;
                *ratio = (before + if grows { amount } else { -amount }).clamp(0.1, 0.9);
                (*ratio - before).abs() > f64::EPSILON
            }
            None => false,
        };
        let layout = self.layout_snapshot(ws_idx, tab_idx);
        if changed {
            emit.push(Emit::Lifecycle(Event::LayoutUpdated {
                layout: layout.clone(),
            }));
        }
        ok(PaneResizeOutcome {
            resize: PaneResizeResult {
                changed,
                reason: (!changed).then_some(PaneResizeReason::Unchanged),
                pane_id,
                focused_pane_id: layout.focused_pane_id.clone(),
                layout,
            },
        })
    }

    /// `agent.start` up to the answer: checks, the launch line on the
    /// screen, the agent as the foreground process, a `launch_pending` row.
    /// What follows (ready, blocked, timeout, ...) is the server's launch
    /// plan. Returns the result and the new agent.
    pub(crate) fn start_agent(
        &mut self,
        p: AgentStartParams,
        emit: &mut Vec<Emit>,
    ) -> Result<(Value, AgentKey), Failure> {
        if p.name.trim().is_empty() {
            return fail("invalid_agent_name", "agent name must not be empty");
        }
        if !AGENT_KINDS.contains(&p.kind.as_str()) {
            return fail(
                "unsupported_agent_kind",
                format!("unsupported agent kind {}", p.kind),
            );
        }
        // herdr `src/app/agents.rs:8-10,207`: 3 s < timeout <= 300 s.
        if p.timeout_ms.is_some_and(|ms| ms <= 3_000 || ms > 300_000) {
            return fail(
                "invalid_agent_timeout",
                "timeout_ms must be greater than 3000 and at most 300000",
            );
        }
        if self.panes.values().any(|pane| {
            pane.agent
                .as_ref()
                .is_some_and(|agent| agent.name.as_deref() == Some(&p.name))
        }) {
            return fail(
                "agent_name_taken",
                format!("agent name {} is already in use", p.name),
            );
        }
        let Some((ws_idx, _)) = self.locate(&p.pane_id) else {
            return fail(
                "agent_pane_not_found",
                format!("pane {} not found", p.pane_id),
            );
        };
        if self
            .panes
            .get(&p.pane_id)
            .is_some_and(|pane| pane.restore_error.is_some())
        {
            // Not checked against herdr: a pane without a terminal cannot
            // take a launch line.
            return fail(
                "agent_pane_unavailable",
                format!("pane {} has no terminal", p.pane_id),
            );
        }
        self.seq += 1;
        let seq = self.seq;
        let agent_id = self.next_agent_id();
        let pid = self.next_pid();
        let workspace_id = self.workspaces[ws_idx].id.clone();
        let pane = self
            .panes
            .get_mut(&p.pane_id)
            .ok_or_else(|| pane_not_found(&p.pane_id))?;
        if pane.agent.is_some() {
            return fail(
                "agent_pane_busy",
                format!("pane {} already hosts an agent", p.pane_id),
            );
        }
        let process_argv = self
            .launches
            .as_ref()
            .and_then(|run| (run.0)(&p.kind, &p.args, &pane.env))
            .unwrap_or_else(|| agent_process_argv(&p.kind, &p.args));
        let mut argv = vec![launch_program(&p.kind).to_owned()];
        argv.extend(p.args);
        pane.screen.push_str(&argv.join(" "));
        pane.screen.push('\n');
        pane.agent = Some(AgentRec {
            id: agent_id,
            name: Some(p.name),
            kind: p.kind.clone(),
            kind_hidden: false,
            status: AgentStatus::Unknown,
            launch_pending: true,
            interactive_ready: false,
            state_change_seq: seq,
            completion_seq: None,
            worked: false,
        });
        pane.foreground = Some(Proc {
            pid,
            argv: process_argv,
        });
        emit.push(Emit::Lifecycle(Event::PaneAgentDetected {
            pane_id: p.pane_id.clone(),
            workspace_id,
            agent: Some(p.kind),
            released: false,
            final_status: None,
        }));
        let agent = self
            .agent_info(&p.pane_id)
            .ok_or_else(|| agent_not_found(&p.pane_id))?;
        let key = AgentKey {
            pane_id: p.pane_id,
            agent_id,
        };
        Ok((ok(AgentStarted { agent, argv })?, key))
    }

    /// `agent.prompt` up to the answer: checks, then the text on the
    /// screen. With `start_turn` the agent goes to `working` at once (the
    /// default prompt plan); otherwise its status is left to the plan.
    pub(crate) fn prompt_agent(
        &mut self,
        p: AgentPromptParams,
        emit: &mut Vec<Emit>,
        start_turn: bool,
    ) -> Result<(Value, AgentKey), Failure> {
        // Order of checks: herdr `validate_agent_prompt`, `src/app/api/agents.rs:140`.
        if p.text.is_empty() {
            return fail("empty_agent_prompt", "agent prompt must not be empty");
        }
        let pane_id = self.resolve_agent(&p.target)?;
        let agent = self.panes[&pane_id]
            .agent
            .clone()
            .ok_or_else(|| agent_not_found(&p.target))?;
        if agent.status == AgentStatus::Blocked {
            return fail(
                "agent_blocked",
                format!(
                    "agent {} is blocked and requires interactive input",
                    p.target
                ),
            );
        }
        if agent.launch_pending {
            return fail(
                "agent_not_ready",
                format!("agent {} is not ready", p.target),
            );
        }
        if self.panes[&pane_id].foreground.is_none() {
            // herdr's words for an agent row whose process is no longer in
            // front.
            return fail(
                "agent_not_ready",
                format!(
                    "agent {} is no longer the pane foreground process",
                    p.target
                ),
            );
        }
        let info = self
            .agent_info(&pane_id)
            .ok_or_else(|| agent_not_found(&p.target))?;
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            pane.screen.push_str(&p.text);
            pane.screen.push('\n');
        }
        if start_turn {
            if let Some(change) = self.set_agent_status(&pane_id, AgentStatus::Working) {
                emit.push(Emit::Status(change));
            }
        }
        let key = AgentKey {
            pane_id,
            agent_id: agent.id,
        };
        Ok((ok(AgentPrompted { agent: info })?, key))
    }

    // -- what launch and prompt plans do later --------------------------------

    /// The pane record when `key` still names its current agent.
    fn agent_pane(&mut self, key: &AgentKey) -> Option<&mut PaneRec> {
        self.panes
            .get_mut(&key.pane_id)
            .filter(|pane| pane.agent.as_ref().is_some_and(|a| a.id == key.agent_id))
    }

    /// Sets the agent's status without touching `launch_pending`, and
    /// returns the change for status subscribers.
    fn status_of_agent(
        &mut self,
        key: &AgentKey,
        status: AgentStatus,
    ) -> Option<PaneAgentStatusChangedEvent> {
        self.agent_pane(key)?;
        self.seq += 1;
        let seq = self.seq;
        let workspace_id = self
            .locate(&key.pane_id)
            .map(|(ws, _)| self.workspaces[ws].id.clone())?;
        let pane = self.agent_pane(key)?;
        let agent = pane.agent.as_mut()?;
        agent.change_status(status.clone(), seq);
        Some(PaneAgentStatusChangedEvent {
            pane_id: key.pane_id.clone(),
            workspace_id,
            agent_status: status,
            agent: agent.reported_kind(),
            title: pane.title.clone(),
            display_agent: pane.display_agent.clone(),
            state_labels: pane.state_labels.clone(),
        })
    }

    /// Launch plan `Ready`: no longer pending, ready, the status, and the
    /// screen and agent session when given. With [`Model::work_before_ready`] a status at
    /// rest follows a change to `working`. Returns the status changes, in order.
    pub(crate) fn launch_ready(
        &mut self,
        key: &AgentKey,
        status: AgentStatus,
        screen: Option<&str>,
        session: Option<AgentSessionInfo>,
    ) -> Vec<PaneAgentStatusChangedEvent> {
        let Some(pane) = self.agent_pane(key) else {
            return Vec::new();
        };
        if let Some(screen) = screen {
            pane.screen = screen.to_owned();
        }
        if session.is_some() {
            pane.session = session;
        }
        let mut changes = Vec::new();
        if self.work_before_ready && matches!(status, AgentStatus::Idle | AgentStatus::Done) {
            changes.extend(self.status_of_agent(key, AgentStatus::Working));
        }
        if let Some(agent) = self.agent_pane(key).and_then(|p| p.agent.as_mut()) {
            agent.launch_pending = false;
            agent.interactive_ready = true;
        }
        changes.extend(self.status_of_agent(key, status));
        changes
    }

    /// Launch plan `BlockedAtDialog`: the named row stays, `blocked` and
    /// still `launch_pending`, with the dialog on the screen.
    pub(crate) fn launch_blocked(
        &mut self,
        key: &AgentKey,
        screen: &str,
    ) -> Option<PaneAgentStatusChangedEvent> {
        self.agent_pane(key)?.screen = screen.to_owned();
        self.status_of_agent(key, AgentStatus::Blocked)
    }

    /// Launch plan `Timeout`: the agent runs on without its name, `working`,
    /// with `interactive_ready` unset.
    pub(crate) fn launch_timed_out(
        &mut self,
        key: &AgentKey,
    ) -> Option<PaneAgentStatusChangedEvent> {
        let agent = self.agent_pane(key)?.agent.as_mut()?;
        agent.name = None;
        agent.launch_pending = false;
        agent.interactive_ready = false;
        self.status_of_agent(key, AgentStatus::Working)
    }

    /// Launch plan `ExitAtOnce`: the agent is gone, the shell is back.
    pub(crate) fn launch_exited(&mut self, key: &AgentKey) -> bool {
        self.agent_pane(key).is_some() && self.exit_agent(&key.pane_id)
    }

    /// Prompt plan `Turn`: a status of the turn, and a new screen when given.
    pub(crate) fn turn_status(
        &mut self,
        key: &AgentKey,
        status: AgentStatus,
        screen: Option<&str>,
    ) -> Option<PaneAgentStatusChangedEvent> {
        let pane = self.agent_pane(key)?;
        if let Some(screen) = screen {
            pane.screen = screen.to_owned();
        }
        self.status_of_agent(key, status)
    }

    /// The name the agent was started under, for herdr's error texts.
    /// [`Model::set_agent_kind_reported`] for the agent `key` names, and only while it is the
    /// pane's agent. Returns `false` otherwise.
    pub(crate) fn set_kind_reported_of(&mut self, key: &AgentKey, reported: bool) -> bool {
        match self.agent_pane(key).and_then(|p| p.agent.as_mut()) {
            Some(agent) => {
                agent.kind_hidden = !reported;
                true
            }
            None => false,
        }
    }

    /// The agent `key` names leaves, and only while it is the pane's agent
    /// ([`Model::exit_agent`]).
    pub(crate) fn exit_agent_of(&mut self, key: &AgentKey) -> bool {
        self.agent_pane(key).is_some() && self.exit_agent(&key.pane_id)
    }

    pub(crate) fn agent_name(&self, key: &AgentKey) -> Option<String> {
        self.panes
            .get(&key.pane_id)?
            .agent
            .as_ref()
            .filter(|agent| agent.id == key.agent_id)?
            .name
            .clone()
    }
}

fn press(pane: &mut PaneRec, keys: &[String]) {
    for key in keys {
        if key == "enter" {
            pane.screen.push('\n');
        }
        pane.keys.push(key.clone());
    }
}

/// The ratio of the closest ancestor split with the wanted orientation.
fn nearest_split<'a>(node: &'a mut Node, pane_id: &str, horizontal: bool) -> Option<&'a mut f64> {
    let Node::Split {
        direction,
        ratio,
        first,
        second,
    } = node
    else {
        return None;
    };
    let matches = (*direction == SplitDirection::Right) == horizontal;
    let child = if first.contains(pane_id) {
        first
    } else if second.contains(pane_id) {
        second
    } else {
        return None;
    };
    if let Some(found) = nearest_split(child, pane_id, horizontal) {
        return Some(found);
    }
    matches.then_some(ratio)
}

fn neighbor(
    layout: &PaneLayoutSnapshot,
    pane_id: &str,
    direction: &PaneDirection,
) -> Option<String> {
    let me = layout
        .panes
        .iter()
        .find(|pane| pane.pane_id == pane_id)?
        .rect;
    let overlaps = |a_start: u32, a_len: u32, b_start: u32, b_len: u32| {
        a_start < b_start + b_len && b_start < a_start + a_len
    };
    layout
        .panes
        .iter()
        .filter(|other| other.pane_id != pane_id)
        .find(|other| {
            let rect = other.rect;
            match direction {
                PaneDirection::Right => {
                    rect.x == me.x + me.width && overlaps(me.y, me.height, rect.y, rect.height)
                }
                PaneDirection::Left => {
                    rect.x + rect.width == me.x && overlaps(me.y, me.height, rect.y, rect.height)
                }
                PaneDirection::Down => {
                    rect.y == me.y + me.height && overlaps(me.x, me.width, rect.x, rect.width)
                }
                PaneDirection::Up => {
                    rect.y + rect.height == me.y && overlaps(me.x, me.width, rect.x, rect.width)
                }
                PaneDirection::Other(_) => false,
            }
        })
        .map(|other| other.pane_id.clone())
}

fn pane_not_found(pane_id: &str) -> Failure {
    (
        "pane_not_found".to_owned(),
        format!("pane {pane_id} not found"),
    )
}

fn tab_not_found(tab_id: &str) -> Failure {
    (
        "tab_not_found".to_owned(),
        format!("tab {tab_id} not found"),
    )
}

fn workspace_not_found(workspace_id: &str) -> Failure {
    (
        "workspace_not_found".to_owned(),
        format!("workspace {workspace_id} not found"),
    )
}

fn agent_not_found(target: &str) -> Failure {
    (
        "agent_not_found".to_owned(),
        format!("agent {target} not found"),
    )
}

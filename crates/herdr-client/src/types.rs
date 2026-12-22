//! Wire types shared by requests, responses and events.
//!
//! Field names and optionality follow herdr 0.9.5 `src/api/schema/*.rs`.
//! Decoding is tolerant on purpose:
//!
//! * unknown fields are ignored (no `deny_unknown_fields` anywhere),
//! * string enums are [`open_enum`]s with an `Other(String)` variant,
//! * every field that is not an identity (`*_id`) defaults when missing or
//!   `null`; the only other required fields are the `value` of an
//!   [`AgentSessionInfo`] and the `text` of a [`PaneReadResult`],
//! * optional nested objects (`agent_session`, `scroll`, `worktree`) become
//!   `None` when their shape does not fit, and the nested objects of the
//!   swap, move and resize results fall back to their default,
//! * lists of rows are [`Rows`]: a row that cannot be decoded is left out and
//!   counted instead of failing the whole response.
//!
//! Encoding mirrors herdr's own `skip_serializing_if` rules, so a value decoded
//! from a herdr response encodes back to the same JSON. The contract test
//! relies on that.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::open_enum::{
    lenient_default, lenient_option, lenient_string_map, null_default as nd, open_enum,
};

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_true() -> bool {
    true
}

open_enum! {
    /// Effective agent status. herdr: `src/api/schema/common.rs:160` (`AgentStatus`).
    #[derive(Default)]
    pub enum AgentStatus {
        Idle = "idle",
        Working = "working",
        Blocked = "blocked",
        /// Idle and not yet seen by the user.
        Done = "done",
        #[default]
        Unknown = "unknown",
    }
}

open_enum! {
    /// herdr: `src/api/schema/common.rs:72` (`SplitDirection`).
    pub enum SplitDirection {
        Right = "right",
        Down = "down",
    }
}

/// `Other("")`: herdr sent no direction.
impl Default for SplitDirection {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

open_enum! {
    /// herdr: `src/api/schema/panes.rs:56` (`PaneDirection`).
    pub enum PaneDirection {
        Left = "left",
        Right = "right",
        Up = "up",
        Down = "down",
    }
}

open_enum! {
    /// Which buffer `pane.read` returns. herdr: `src/api/schema/common.rs:79`.
    pub enum ReadSource {
        Visible = "visible",
        Recent = "recent",
        RecentUnwrapped = "recent_unwrapped",
        Detection = "detection",
    }
}

/// `Other("")`: herdr sent no source.
impl Default for ReadSource {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

open_enum! {
    /// herdr: `src/api/schema/common.rs:97` (`ReadFormat`).
    #[derive(Default)]
    pub enum ReadFormat {
        #[default]
        Text = "text",
        Ansi = "ansi",
    }
}

open_enum! {
    /// How to interpret [`AgentSessionInfo::value`]. herdr: `AgentSessionRefKind`.
    pub enum AgentSessionRefKind {
        Id = "id",
        Path = "path",
    }
}

/// `Other("")`: herdr sent no kind.
impl Default for AgentSessionRefKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

open_enum! {
    /// herdr: `src/api/schema/panes.rs:12` (`PaneRightClickTarget`).
    #[derive(Default)]
    pub enum PaneRightClickTarget {
        #[default]
        Herdr = "herdr",
        Pane = "pane",
    }
}

open_enum! {
    /// herdr: `src/api/schema/panes.rs:534` (`PaneSwapReason`).
    pub enum PaneSwapReason {
        NoNeighbor = "no_neighbor",
        SamePane = "same_pane",
        NotFound = "not_found",
        CrossTab = "cross_tab",
    }
}

open_enum! {
    /// herdr: `src/api/schema/panes.rs:566` (`PaneMoveReason`).
    pub enum PaneMoveReason {
        SameTab = "same_tab",
        ZoomedTab = "zoomed_tab",
    }
}

open_enum! {
    /// herdr: `src/api/schema/panes.rs:674` (`PaneResizeReason`).
    pub enum PaneResizeReason {
        Unchanged = "unchanged",
    }
}

open_enum! {
    /// herdr: `src/api/schema/common.rs:133` (`NotificationShowReason`).
    pub enum NotificationShowReason {
        Shown = "shown",
        Disabled = "disabled",
        RateLimited = "rate_limited",
        NoForegroundClient = "no_foreground_client",
        Busy = "busy",
    }
}

impl Default for NotificationShowReason {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

open_enum! {
    /// herdr: `src/api/schema/common.rs:118` (`NotificationShowSound`).
    #[derive(Default)]
    pub enum NotificationSound {
        #[default]
        None = "none",
        Done = "done",
        Request = "request",
    }
}

impl NotificationSound {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

open_enum! {
    /// herdr: `src/config/model.rs:75` (`ToastHerdrPosition`), kebab-case on the wire.
    pub enum ToastPosition {
        TopLeft = "top-left",
        TopRight = "top-right",
        BottomLeft = "bottom-left",
        BottomRight = "bottom-right",
    }
}

/// `ping` capabilities. herdr: `src/api/schema/server.rs:23`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServerCapabilities {
    #[serde(default, deserialize_with = "nd")]
    pub live_handoff: bool,
    #[serde(default, deserialize_with = "nd")]
    pub detached_server_daemon: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_protocol_generation: Option<u32>,
    #[serde(default, deserialize_with = "nd")]
    pub surface_interest: bool,
    #[serde(default, deserialize_with = "nd")]
    pub health_check: bool,
    #[serde(default, deserialize_with = "nd")]
    pub ssh_agent_registration: bool,
}

/// herdr: `src/api/schema/workspaces.rs:79`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceWorktreeInfo {
    #[serde(default, deserialize_with = "nd")]
    pub repo_key: String,
    #[serde(default, deserialize_with = "nd")]
    pub repo_name: String,
    #[serde(default, deserialize_with = "nd")]
    pub repo_root: String,
    #[serde(default, deserialize_with = "nd")]
    pub checkout_path: String,
    #[serde(default, deserialize_with = "nd")]
    pub is_linked_worktree: bool,
}

/// herdr: `src/api/schema/workspaces.rs:62`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub number: u64,
    #[serde(default, deserialize_with = "nd")]
    pub label: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused: bool,
    #[serde(default, deserialize_with = "nd")]
    pub pane_count: u64,
    #[serde(default, deserialize_with = "nd")]
    pub tab_count: u64,
    #[serde(default, deserialize_with = "nd")]
    pub active_tab_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent_status: AgentStatus,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub tokens: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree: Option<WorkspaceWorktreeInfo>,
}

/// herdr: `src/api/schema/tabs.rs:40`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TabInfo {
    pub tab_id: String,
    pub workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub number: u64,
    #[serde(default, deserialize_with = "nd")]
    pub label: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused: bool,
    #[serde(default, deserialize_with = "nd")]
    pub pane_count: u64,
    #[serde(default, deserialize_with = "nd")]
    pub agent_status: AgentStatus,
}

/// Native agent session reference. herdr: `src/api/schema/agents.rs:232`.
///
/// `value` is the reference itself and is required. Where a pane or agent
/// row carries a session object without a usable `value`, the row's
/// `agent_session` is `None`; the row itself still decodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionInfo {
    #[serde(default, deserialize_with = "nd")]
    pub source: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent: String,
    /// `Other("")` when herdr sent no kind.
    #[serde(default, deserialize_with = "nd")]
    pub kind: AgentSessionRefKind,
    pub value: String,
}

/// herdr: `src/api/schema/panes.rs:487`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneScrollInfo {
    #[serde(default, deserialize_with = "nd")]
    pub offset_from_bottom: u64,
    #[serde(default, deserialize_with = "nd")]
    pub max_offset_from_bottom: u64,
    #[serde(default, deserialize_with = "nd")]
    pub viewport_rows: u64,
}

/// herdr: `src/api/schema/panes.rs:449`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneInfo {
    pub pane_id: String,
    pub terminal_id: String,
    pub workspace_id: String,
    pub tab_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Agent kind label (for example `claude`, `codex`, `pi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title_stripped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub agent_status: AgentStatus,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub state_labels: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub tokens: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_session: Option<AgentSessionInfo>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub scroll: Option<PaneScrollInfo>,
    #[serde(default, deserialize_with = "nd")]
    pub revision: u64,
}

/// One row of `agent.list`. herdr: `src/api/schema/agents.rs:187`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentInfo {
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Agent kind label (for example `claude`, `codex`, `pi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title_stripped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub agent_status: AgentStatus,
    #[serde(default, deserialize_with = "nd", skip_serializing_if = "is_false")]
    pub screen_detection_skipped: bool,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub state_labels: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub tokens: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_session: Option<AgentSessionInfo>,
    pub workspace_id: String,
    pub tab_id: String,
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused: bool,
    #[serde(default, deserialize_with = "nd", skip_serializing_if = "is_false")]
    pub launch_pending: bool,
    #[serde(default, deserialize_with = "nd", skip_serializing_if = "is_false")]
    pub interactive_ready: bool,
    #[serde(default, deserialize_with = "nd")]
    pub state_change_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cwd: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub revision: u64,
}

/// herdr: `src/api/schema/panes.rs:604`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneLayoutRect {
    #[serde(default, deserialize_with = "nd")]
    pub x: u32,
    #[serde(default, deserialize_with = "nd")]
    pub y: u32,
    #[serde(default, deserialize_with = "nd")]
    pub width: u32,
    #[serde(default, deserialize_with = "nd")]
    pub height: u32,
}

/// herdr: `src/api/schema/panes.rs:612`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneLayoutPane {
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused: bool,
    #[serde(default, deserialize_with = "nd")]
    pub rect: PaneLayoutRect,
}

/// herdr: `src/api/schema/panes.rs:619`.
///
/// herdr 0.9.5 always sends `direction` and `ratio`. If a server leaves one
/// out, `direction` is `Other("")` and `ratio` is `0.0`; herdr itself never
/// sends a ratio outside `0.1..=0.9`, so `0.0` can only mean "not sent".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneLayoutSplit {
    #[serde(default, deserialize_with = "nd")]
    pub id: String,
    #[serde(default, deserialize_with = "nd")]
    pub direction: SplitDirection,
    #[serde(default, deserialize_with = "nd")]
    pub ratio: f64,
    #[serde(default, deserialize_with = "nd")]
    pub rect: PaneLayoutRect,
}

/// Geometry of one tab. herdr: `src/api/schema/panes.rs:593`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneLayoutSnapshot {
    #[serde(default, deserialize_with = "nd")]
    pub workspace_id: String,
    pub tab_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub zoomed: bool,
    #[serde(default, deserialize_with = "nd")]
    pub area: PaneLayoutRect,
    #[serde(default, deserialize_with = "nd")]
    pub focused_pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub panes: Vec<PaneLayoutPane>,
    #[serde(default, deserialize_with = "nd")]
    pub splits: Vec<PaneLayoutSplit>,
}

/// `session.snapshot`. herdr: `src/api/schema/session.rs:9`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionSnapshot {
    #[serde(default, deserialize_with = "nd")]
    pub version: String,
    #[serde(default, deserialize_with = "nd")]
    pub protocol: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane_id: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub workspaces: Rows<WorkspaceInfo>,
    #[serde(default, deserialize_with = "nd")]
    pub tabs: Rows<TabInfo>,
    #[serde(default, deserialize_with = "nd")]
    pub panes: Rows<PaneInfo>,
    #[serde(default, deserialize_with = "nd")]
    pub layouts: Rows<PaneLayoutSnapshot>,
    #[serde(default, deserialize_with = "nd")]
    pub agents: Rows<AgentInfo>,
}

impl SessionSnapshot {
    /// Rows of all five lists that could not be decoded and were left out.
    /// `0` for every answer of herdr 0.9.5; above `0` the snapshot is
    /// incomplete (see [`Rows::skipped`] of each list for the rows).
    pub fn skipped_rows(&self) -> usize {
        self.workspaces.skipped.len()
            + self.tabs.skipped.len()
            + self.panes.skipped.len()
            + self.layouts.skipped.len()
            + self.agents.skipped.len()
    }
}

/// A row of a list that this client could not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRow {
    /// Position of the row in the list as herdr sent it.
    pub index: usize,
    /// Why it did not decode (serde's message).
    pub error: String,
    /// The row as herdr sent it.
    pub raw: Value,
}

/// A list from herdr, decoded row by row.
///
/// A row that cannot be decoded (a missing identity, a field of the wrong
/// type) is left out of `items` and recorded in `skipped`; the other rows
/// are kept. This is what keeps a status poll alive when one pane of a
/// newer herdr carries something this client does not understand. A caller
/// that needs the complete list checks [`Rows::is_complete`].
///
/// Dereferences to the `Vec` of decoded rows and encodes as a plain array of
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows<T> {
    /// The rows that decoded, in herdr's order.
    pub items: Vec<T>,
    /// The rows that did not.
    pub skipped: Vec<SkippedRow>,
}

impl<T> Rows<T> {
    /// True when every row herdr sent was decoded.
    pub fn is_complete(&self) -> bool {
        self.skipped.is_empty()
    }

    /// The decoded rows.
    pub fn into_vec(self) -> Vec<T> {
        self.items
    }
}

impl<T> Default for Rows<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            skipped: Vec::new(),
        }
    }
}

impl<T> From<Vec<T>> for Rows<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            skipped: Vec::new(),
        }
    }
}

impl<T> FromIterator<T> for Rows<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<Vec<T>>())
    }
}

impl<T> std::ops::Deref for Rows<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.items
    }
}

impl<T> std::ops::DerefMut for Rows<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.items
    }
}

impl<T> IntoIterator for Rows<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Rows<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl<T: Serialize> Serialize for Rows<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Rows<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut rows = Rows::default();
        for (index, raw) in Vec::<Value>::deserialize(deserializer)?
            .into_iter()
            .enumerate()
        {
            match T::deserialize(&raw) {
                Ok(row) => rows.items.push(row),
                Err(error) => rows.skipped.push(SkippedRow {
                    index,
                    error: error.to_string(),
                    raw,
                }),
            }
        }
        Ok(rows)
    }
}

/// A leaf of a portable layout tree. herdr: `src/api/schema/panes.rs:195`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutPane {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "nd",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub env: BTreeMap<String, String>,
}

/// Portable BSP layout tree. herdr: `src/api/schema/panes.rs:181` (`LayoutNode`).
///
/// A node `type` this client does not know, or a known type whose fields do
/// not fit (a split without `ratio`), decodes to [`LayoutNode::Other`].
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutNode {
    Pane(LayoutPane),
    Split {
        direction: SplitDirection,
        /// Share of the first child, clamped by herdr to `0.1..=0.9`
        /// (`src/layout.rs:295`).
        ratio: f64,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
    Other(Value),
}

/// `Other(null)`: herdr sent no node.
impl Default for LayoutNode {
    fn default() -> Self {
        Self::Other(Value::Null)
    }
}

#[derive(Serialize, Deserialize)]
struct LayoutSplitWire {
    direction: SplitDirection,
    ratio: f64,
    first: LayoutNode,
    second: LayoutNode,
}

impl LayoutNode {
    /// Pane ids of all leaves, first child before second.
    pub fn pane_ids(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_pane_ids(&mut out);
        out
    }

    fn collect_pane_ids<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Pane(pane) => out.extend(pane.pane_id.as_deref()),
            Self::Split { first, second, .. } => {
                first.collect_pane_ids(out);
                second.collect_pane_ids(out);
            }
            Self::Other(_) => {}
        }
    }

    /// Every split with the `path` that `layout.set_split_ratio` expects.
    ///
    /// `false` descends into the first child and `true` into the second;
    /// the empty path is the root split (herdr `src/layout.rs:659`).
    pub fn splits(&self) -> Vec<SplitRef<'_>> {
        let mut out = Vec::new();
        self.collect_splits(&mut Vec::new(), &mut out);
        out
    }

    fn collect_splits<'a>(&'a self, path: &mut Vec<bool>, out: &mut Vec<SplitRef<'a>>) {
        if let Self::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        {
            out.push(SplitRef {
                path: path.clone(),
                direction,
                ratio: *ratio,
            });
            path.push(false);
            first.collect_splits(path, out);
            path.pop();
            path.push(true);
            second.collect_splits(path, out);
            path.pop();
        }
    }
}

/// One split of a [`LayoutNode`] tree, addressed by its path.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitRef<'a> {
    pub path: Vec<bool>,
    pub direction: &'a SplitDirection,
    pub ratio: f64,
}

impl Serialize for LayoutNode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        let tagged = |kind: &str, value: Value| -> Result<Value, S::Error> {
            let Value::Object(mut map) = value else {
                return Err(S::Error::custom("layout node did not encode to an object"));
            };
            map.insert("type".into(), Value::String(kind.into()));
            Ok(Value::Object(map))
        };
        let value = match self {
            Self::Pane(pane) => tagged("pane", serde_json::to_value(pane).map_err(Error::custom)?)?,
            Self::Split {
                direction,
                ratio,
                first,
                second,
            } => tagged(
                "split",
                serde_json::json!({
                    "direction": direction,
                    "ratio": ratio,
                    "first": first,
                    "second": second,
                }),
            )?,
            Self::Other(value) => value.clone(),
        };
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LayoutNode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        // A node of a known type whose fields no longer fit is kept as it
        // came, like a node of an unknown type; decoding never fails.
        let typed = match value.get("type").and_then(Value::as_str) {
            Some("pane") => LayoutPane::deserialize(&value).ok().map(Self::Pane),
            Some("split") => LayoutSplitWire::deserialize(&value)
                .ok()
                .map(|split| Self::Split {
                    direction: split.direction,
                    ratio: split.ratio,
                    first: Box::new(split.first),
                    second: Box::new(split.second),
                }),
            _ => None,
        };
        Ok(typed.unwrap_or(Self::Other(value)))
    }
}

/// `layout.export` / `layout.set_split_ratio` result.
/// herdr: `src/api/schema/panes.rs:171`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutDescription {
    #[serde(default, deserialize_with = "nd")]
    pub workspace_id: String,
    pub tab_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub zoomed: bool,
    #[serde(default, deserialize_with = "nd")]
    pub focused_pane_id: String,
    /// `LayoutNode::Other(null)` when herdr sent no tree.
    #[serde(default, deserialize_with = "nd")]
    pub root: LayoutNode,
}

/// `pane.read` result. herdr: `src/api/schema/panes.rs:679`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneReadResult {
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub tab_id: String,
    /// `Other("")` when herdr did not repeat the source.
    #[serde(default, deserialize_with = "nd")]
    pub source: ReadSource,
    #[serde(default, deserialize_with = "nd")]
    pub format: ReadFormat,
    /// The screen text. Required: a read without text is a decode error, not
    /// an empty screen.
    pub text: String,
    /// Always `0` from `pane.read` in herdr 0.9.5 (`src/app/api/panes.rs:1547`).
    #[serde(default, deserialize_with = "nd")]
    pub revision: u64,
    #[serde(default, deserialize_with = "nd")]
    pub truncated: bool,
}

/// `pane.swap` result. herdr: `src/api/schema/panes.rs:521`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneSwapResult {
    #[serde(default, deserialize_with = "nd")]
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<PaneSwapReason>,
    #[serde(default, deserialize_with = "nd")]
    pub source_pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pane_id: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub focused_pane_id: String,
    /// The tab's layout after the swap. Default (empty `tab_id`) when herdr
    /// sent none this client can decode; the swap itself is reported by
    /// `changed`.
    #[serde(default, deserialize_with = "lenient_default")]
    pub layout: PaneLayoutSnapshot,
}

/// `pane.move` result. herdr: `src/api/schema/panes.rs:542`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneMoveResult {
    #[serde(default, deserialize_with = "nd")]
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<PaneMoveReason>,
    #[serde(default, deserialize_with = "nd")]
    pub previous_pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub previous_workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub previous_tab_id: String,
    /// The pane after the move. A cross-workspace move assigns a new public
    /// pane id; `terminal_id` stays the same. Default (empty ids) when herdr
    /// sent no pane this client can decode: the move has still happened, so
    /// read the pane again by `previous_pane_id` or from `session.snapshot`.
    #[serde(default, deserialize_with = "lenient_default")]
    pub pane: Box<PaneInfo>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_layout: Option<Box<PaneLayoutSnapshot>>,
    /// Default (empty `tab_id`) when herdr sent none this client can decode.
    #[serde(default, deserialize_with = "lenient_default")]
    pub target_layout: Box<PaneLayoutSnapshot>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub created_workspace: Option<WorkspaceInfo>,
    #[serde(
        default,
        deserialize_with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub created_tab: Option<TabInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_tab_id: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub focused_pane_id: String,
}

/// `pane.resize` result. herdr: `src/api/schema/panes.rs:663`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneResizeResult {
    #[serde(default, deserialize_with = "nd")]
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<PaneResizeReason>,
    #[serde(default, deserialize_with = "nd")]
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub focused_pane_id: String,
    /// Default (empty `tab_id`) when herdr sent none this client can decode.
    #[serde(default, deserialize_with = "lenient_default")]
    pub layout: PaneLayoutSnapshot,
}

/// One process of a pane's foreground process group. herdr schema:
/// `success_response/$defs/PaneProcessInfoProcess`.
///
/// The schema requires `pid` and `name`; this crate decodes a missing `pid`
/// as `None` and a missing `name` as `""` so that one odd entry is visible
/// instead of failing the call. Everything else defaults when missing or
/// `null`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProcessInfoEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The process name as the kernel reports it (`zsh`, `node`, ...).
    #[serde(default, deserialize_with = "nd")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// The first element of the argv as the program set it (`-zsh` for a
    /// login shell, `pi` for Pi running under `node`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv0: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmdline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// `pane.process_info` result. herdr schema:
/// `success_response/$defs/PaneProcessInfo`.
///
/// The foreground process list starts with whatever processes the group has,
/// child processes included (a Claude pane lists its `node` tool servers
/// first), so "is the foreground a shell" must
/// compare the group id with the shell pid ([`PaneProcessInfo::foreground_is_shell`]),
/// not look at the first entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneProcessInfo {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_process_group_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub foreground_processes: Vec<ProcessInfoEntry>,
}

impl PaneProcessInfo {
    /// True when the pane's foreground process group is its shell: herdr
    /// sent both ids and they are equal.
    pub fn foreground_is_shell(&self) -> bool {
        matches!(
            (self.shell_pid, self.foreground_process_group_id),
            (Some(shell), Some(group)) if shell == group
        )
    }

    /// The leader of the foreground process group: the entry whose `pid` is
    /// the group id. `None` when herdr sent no group id or no such entry.
    pub fn foreground_group_leader(&self) -> Option<&ProcessInfoEntry> {
        let group = self.foreground_process_group_id?;
        self.foreground_processes
            .iter()
            .find(|process| process.pid == Some(group))
    }
}

/// herdr: `src/api/schema/worktrees.rs:71` (`WorktreeInfo`); carried by worktree events.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorktreeInfo {
    #[serde(default, deserialize_with = "nd")]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    pub is_bare: bool,
    #[serde(default, deserialize_with = "nd")]
    pub is_detached: bool,
    #[serde(default, deserialize_with = "nd")]
    pub is_prunable: bool,
    #[serde(default, deserialize_with = "nd")]
    pub is_linked_worktree: bool,
    #[serde(default, deserialize_with = "nd")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_workspace_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Request parameters
// ---------------------------------------------------------------------------

/// Parameters of methods that take none (`{}` on the wire).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Empty {}

/// herdr: `src/api/schema/common.rs:50`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabTarget {
    pub tab_id: String,
}

/// herdr: `src/api/schema/common.rs:34`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneTarget {
    pub pane_id: String,
}

/// herdr: `src/api/schema/common.rs:55`. `target` is an agent name, a pane id
/// or a terminal id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTarget {
    pub target: String,
}

/// herdr: `src/api/schema/tabs.rs:8`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TabCreateParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub focus: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// `workspace.create` params. herdr schema: `request/$defs/WorkspaceCreateParams`.
///
/// The new workspace has one tab with one pane (the root pane), which gets
/// `cwd` and `env`. herdr does not pass `env` on to panes split later.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceCreateParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub focus: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Workspace whose focused pane supplies the `follow` cwd policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_workspace_id: Option<String>,
}

/// `pane.process_info` params. herdr schema: `request/$defs/PaneProcessInfoParams`.
/// Without `pane_id` herdr answers for its focused pane.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneProcessInfoParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// herdr: `src/api/schema/tabs.rs:22`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TabListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// herdr: `src/api/schema/tabs.rs:28`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabRenameParams {
    pub tab_id: String,
    pub label: String,
}

/// herdr: `src/api/schema/tabs.rs:34`.
///
/// `insert_index` is the position *before the move* in front of which the tab
/// is inserted, `0..=tab_count` (`src/workspace.rs:591`). Moving a tab to the
/// end therefore uses `insert_index == tab_count`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabMoveParams {
    pub tab_id: String,
    pub insert_index: u64,
}

/// herdr: `src/api/schema/panes.rs:307`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// herdr: `src/api/schema/panes.rs:128`. A missing `pane_id` means the
/// server's focused pane.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneLayoutParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// herdr: `src/api/schema/panes.rs:19`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneSplitParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Pane to split. Without it herdr splits the focused pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pane_id: Option<String>,
    pub direction: SplitDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub focus: bool,
    #[serde(default)]
    pub right_click: PaneRightClickTarget,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl PaneSplitParams {
    /// Splits `target_pane_id` without taking focus.
    pub fn new(target_pane_id: impl Into<String>, direction: SplitDirection) -> Self {
        Self {
            workspace_id: None,
            target_pane_id: Some(target_pane_id.into()),
            direction,
            ratio: None,
            cwd: None,
            focus: false,
            right_click: PaneRightClickTarget::default(),
            env: BTreeMap::new(),
        }
    }
}

/// herdr: `src/api/schema/panes.rs:64`. Either the directional form
/// (`pane_id` + `direction`) or the explicit form (`source_pane_id` +
/// `target_pane_id`). Swap is same-tab only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneSwapParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<PaneDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pane_id: Option<String>,
}

impl PaneSwapParams {
    /// Swap `pane_id` with its neighbour in `direction`.
    pub fn directional(pane_id: impl Into<String>, direction: PaneDirection) -> Self {
        Self {
            pane_id: Some(pane_id.into()),
            direction: Some(direction),
            ..Self::default()
        }
    }

    /// Swap two named panes of the same tab.
    pub fn explicit(source_pane_id: impl Into<String>, target_pane_id: impl Into<String>) -> Self {
        Self {
            source_pane_id: Some(source_pane_id.into()),
            target_pane_id: Some(target_pane_id.into()),
            ..Self::default()
        }
    }
}

/// herdr: `src/api/schema/panes.rs:85`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaneMoveDestination {
    /// Into an existing, different tab.
    Tab {
        tab_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_pane_id: Option<String>,
        split: SplitDirection,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f64>,
    },
    NewTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    NewWorkspace {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_label: Option<String>,
    },
}

/// herdr: `src/api/schema/panes.rs:76`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneMoveParams {
    pub pane_id: String,
    pub destination: PaneMoveDestination,
    #[serde(default)]
    pub focus: bool,
}

/// herdr: `src/api/schema/panes.rs:229`. `amount` is a ratio delta; herdr uses
/// `0.05` when it is missing and caps it at `0.5` (`src/app/api/panes.rs:734-739`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneResizeParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    pub direction: PaneDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<f64>,
}

/// herdr: `src/api/schema/panes.rs:319`. `label: None` (or blank) clears the
/// manual label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRenameParams {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// herdr: `src/api/schema/panes.rs:347`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneReadParams {
    pub pane_id: String,
    pub source: ReadSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    #[serde(default)]
    pub format: ReadFormat,
    #[serde(default = "default_true")]
    pub strip_ansi: bool,
}

impl PaneReadParams {
    /// Plain text of the visible screen.
    pub fn visible(pane_id: impl Into<String>) -> Self {
        Self::new(pane_id, ReadSource::Visible)
    }

    pub fn new(pane_id: impl Into<String>, source: ReadSource) -> Self {
        Self {
            pane_id: pane_id.into(),
            source,
            lines: None,
            format: ReadFormat::Text,
            strip_ansi: true,
        }
    }

    pub fn lines(mut self, lines: u32) -> Self {
        self.lines = Some(lines);
        self
    }
}

/// herdr: `src/api/schema/panes.rs:326`. The text is written to the pane as
/// typed; no Enter is added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSendTextParams {
    pub pane_id: String,
    pub text: String,
}

/// herdr: `src/api/schema/panes.rs:332`. Keys are herdr key-combo strings such
/// as `enter`, `esc`, `ctrl+c`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSendKeysParams {
    pub pane_id: String,
    pub keys: Vec<String>,
}

/// herdr: `src/api/schema/panes.rs:338`. Text followed by keys in one
/// submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSendInputParams {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// herdr: `src/api/schema/agents.rs:35`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentPromptWait {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub until: Vec<AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// herdr: `src/api/schema/agents.rs:179`. Types `text` into the agent and
/// submits it. Fails with `agent_blocked` when the agent waits for
/// interactive input (`src/app/api/agents.rs:168-176`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPromptParams {
    pub target: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<AgentPromptWait>,
}

/// herdr: `agent.rename` (`AgentRenameParams` in the schema). `target` is an
/// agent name, a pane id or a terminal id; `name: None` takes the agent's
/// name away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRenameParams {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// herdr: `src/api/schema/agents.rs:167`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStartParams {
    /// Unique agent name used as a `target` afterwards.
    pub name: String,
    /// Agent kind label herdr knows (for example `claude`, `codex`, `pi`).
    pub kind: String,
    /// Pane with an idle shell to start the agent in.
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Startup timeout; herdr requires `3000 < timeout_ms <= 300000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// herdr: `src/api/schema/panes.rs:382`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneReportAgentSessionParams {
    pub pane_id: String,
    pub source: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_start_source: Option<String>,
    /// Command that resumes the session after a herdr restart; the first
    /// element must be a plain command name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_argv: Option<Vec<String>>,
}

/// herdr: `src/api/schema/panes.rs:401`. Display-only metadata; `tokens` is a
/// patch where `None` clears a key.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneReportMetadataParams {
    pub pane_id: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tokens: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub clear_title: bool,
    #[serde(default)]
    pub clear_display_agent: bool,
    #[serde(default)]
    pub clear_state_labels: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// `1..=86_400_000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
}

/// herdr: `src/api/schema/common.rs:104`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NotificationShowParams {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<ToastPosition>,
    #[serde(default, skip_serializing_if = "NotificationSound::is_none")]
    pub sound: NotificationSound,
}

/// herdr: `src/api/schema/panes.rs:140`. Without ids herdr uses the active tab.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutExportParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// herdr: `src/api/schema/panes.rs:161`. See [`LayoutNode::splits`] for `path`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutSetSplitRatioParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    pub path: Vec<bool>,
    pub ratio: f64,
}

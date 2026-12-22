//! Event and subscription shapes for `events.subscribe`.
//!
//! herdr has two event forms on a subscription connection
//! (`src/api/schema/events.rs`):
//!
//! * lifecycle events from the shared event history, written as
//!   `{"event":"pane_created","data":{"type":"pane_created",...}}`
//!   (`EventEnvelope`, line 362; snake_case names),
//! * per-pane subscription events, written as
//!   `{"event":"pane.agent_status_changed","data":{...}}`
//!   (`SubscriptionEventEnvelope`, line 378; dotted names, untagged data).
//!
//! There is no global agent-status subscription: `pane.agent_status_changed`
//! needs a `pane_id` (`Subscription::PaneAgentStatusChanged`, line 76).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::open_enum::{lenient_string_map, null_default as nd};
use crate::types::{
    AgentStatus, PaneInfo, PaneLayoutSnapshot, PaneReadResult, PaneScrollInfo, ReadSource, TabInfo,
    WorkspaceInfo, WorktreeInfo,
};

fn is_false(value: &bool) -> bool {
    !*value
}

/// Lifecycle event kinds of the shared event history.
/// herdr: `src/api/schema/events.rs:194` (`EventKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LifecycleKind {
    WorkspaceCreated,
    WorkspaceUpdated,
    WorkspaceMetadataUpdated,
    WorkspaceClosed,
    WorkspaceRenamed,
    WorkspaceMoved,
    WorkspaceReordered,
    WorkspaceFocused,
    WorktreeCreated,
    WorktreeOpened,
    WorktreeRemoved,
    TabCreated,
    TabClosed,
    TabRenamed,
    TabMoved,
    TabFocused,
    PaneCreated,
    PaneClosed,
    PaneUpdated,
    PaneFocused,
    PaneMoved,
    PaneOutputChanged,
    PaneExited,
    PaneAgentDetected,
    PaneAgentStatusChanged,
    LayoutUpdated,
}

impl LifecycleKind {
    /// Every kind herdr 0.9.5 can put in the event history.
    pub const ALL: &'static [LifecycleKind] = &[
        Self::WorkspaceCreated,
        Self::WorkspaceUpdated,
        Self::WorkspaceMetadataUpdated,
        Self::WorkspaceClosed,
        Self::WorkspaceRenamed,
        Self::WorkspaceMoved,
        Self::WorkspaceReordered,
        Self::WorkspaceFocused,
        Self::WorktreeCreated,
        Self::WorktreeOpened,
        Self::WorktreeRemoved,
        Self::TabCreated,
        Self::TabClosed,
        Self::TabRenamed,
        Self::TabMoved,
        Self::TabFocused,
        Self::PaneCreated,
        Self::PaneClosed,
        Self::PaneUpdated,
        Self::PaneFocused,
        Self::PaneMoved,
        Self::PaneOutputChanged,
        Self::PaneExited,
        Self::PaneAgentDetected,
        Self::PaneAgentStatusChanged,
        Self::LayoutUpdated,
    ];

    /// Name in an event line (`"event": "pane_created"`).
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::WorkspaceCreated => "workspace_created",
            Self::WorkspaceUpdated => "workspace_updated",
            Self::WorkspaceMetadataUpdated => "workspace_metadata_updated",
            Self::WorkspaceClosed => "workspace_closed",
            Self::WorkspaceRenamed => "workspace_renamed",
            Self::WorkspaceMoved => "workspace_moved",
            Self::WorkspaceReordered => "workspace_reordered",
            Self::WorkspaceFocused => "workspace_focused",
            Self::WorktreeCreated => "worktree_created",
            Self::WorktreeOpened => "worktree_opened",
            Self::WorktreeRemoved => "worktree_removed",
            Self::TabCreated => "tab_created",
            Self::TabClosed => "tab_closed",
            Self::TabRenamed => "tab_renamed",
            Self::TabMoved => "tab_moved",
            Self::TabFocused => "tab_focused",
            Self::PaneCreated => "pane_created",
            Self::PaneClosed => "pane_closed",
            Self::PaneUpdated => "pane_updated",
            Self::PaneFocused => "pane_focused",
            Self::PaneMoved => "pane_moved",
            Self::PaneOutputChanged => "pane_output_changed",
            Self::PaneExited => "pane_exited",
            Self::PaneAgentDetected => "pane_agent_detected",
            Self::PaneAgentStatusChanged => "pane_agent_status_changed",
            Self::LayoutUpdated => "layout_updated",
        }
    }

    /// Dotted name used as a subscription `type` (`"pane.created"`).
    /// herdr: `EventKind::dot_name`, `src/api/schema/events.rs:224`.
    pub fn dot_name(self) -> &'static str {
        match self {
            Self::WorkspaceCreated => "workspace.created",
            Self::WorkspaceUpdated => "workspace.updated",
            Self::WorkspaceMetadataUpdated => "workspace.metadata_updated",
            Self::WorkspaceClosed => "workspace.closed",
            Self::WorkspaceRenamed => "workspace.renamed",
            Self::WorkspaceMoved => "workspace.moved",
            Self::WorkspaceReordered => "workspace.reordered",
            Self::WorkspaceFocused => "workspace.focused",
            Self::WorktreeCreated => "worktree.created",
            Self::WorktreeOpened => "worktree.opened",
            Self::WorktreeRemoved => "worktree.removed",
            Self::TabCreated => "tab.created",
            Self::TabClosed => "tab.closed",
            Self::TabRenamed => "tab.renamed",
            Self::TabMoved => "tab.moved",
            Self::TabFocused => "tab.focused",
            Self::PaneCreated => "pane.created",
            Self::PaneClosed => "pane.closed",
            Self::PaneUpdated => "pane.updated",
            Self::PaneFocused => "pane.focused",
            Self::PaneMoved => "pane.moved",
            Self::PaneOutputChanged => "pane.output_changed",
            Self::PaneExited => "pane.exited",
            Self::PaneAgentDetected => "pane.agent_detected",
            Self::PaneAgentStatusChanged => "pane.agent_status_changed",
            Self::LayoutUpdated => "layout.updated",
        }
    }

    /// Whether `events.subscribe` accepts this kind as a global entry.
    ///
    /// `pane.output_changed` has no subscription form and
    /// `pane.agent_status_changed` exists only per pane
    /// (`src/api/schema/events.rs:18`).
    pub fn is_subscribable(self) -> bool {
        !matches!(self, Self::PaneOutputChanged | Self::PaneAgentStatusChanged)
    }

    pub fn from_wire_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.wire_name() == name)
    }

    pub fn from_dot_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.dot_name() == name)
    }
}

/// Text matcher of a `pane.output_matched` subscription.
/// herdr: `src/api/schema/events.rs:109`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputMatch {
    Substring { value: String },
    Regex { value: String },
}

/// One entry of `events.subscribe`. herdr: `src/api/schema/events.rs:18`.
#[derive(Debug, Clone, PartialEq)]
pub enum Subscription {
    /// A global lifecycle subscription such as `pane.created`.
    Lifecycle(LifecycleKind),
    /// Status changes of ONE pane.
    ///
    /// * With `agent_status` set, only events that carry that status are
    ///   delivered, and herdr sends one event at once when the pane already
    ///   has it (`src/api/subscriptions.rs:214-225`, `:472-477`). A "wait
    ///   until idle" on an idle pane is answered immediately.
    /// * An event does not always mean a new status: herdr also fires when
    ///   the pane's title, display agent or state labels change while the
    ///   status stays the same (`:505-515`). Compare `agent_status` with the
    ///   last one seen instead of counting events.
    /// * Without `agent_status`, nothing is sent until something changes.
    PaneAgentStatusChanged {
        pane_id: String,
        agent_status: Option<AgentStatus>,
    },
    PaneOutputMatched {
        pane_id: String,
        source: ReadSource,
        lines: Option<u32>,
        matcher: OutputMatch,
        strip_ansi: bool,
    },
    PaneScrollChanged {
        pane_id: String,
    },
    /// An entry this client has no type for, sent as given.
    Custom(Value),
}

impl Subscription {
    /// All global lifecycle subscriptions herdr 0.9.5 accepts.
    pub fn all_lifecycle() -> Vec<Subscription> {
        LifecycleKind::ALL
            .iter()
            .copied()
            .filter(|kind| kind.is_subscribable())
            .map(Subscription::Lifecycle)
            .collect()
    }

    /// The pane this entry is bound to, if any. herdr rejects the whole
    /// request when such a pane does not exist.
    pub fn pane_id(&self) -> Option<&str> {
        match self {
            Self::PaneAgentStatusChanged { pane_id, .. }
            | Self::PaneOutputMatched { pane_id, .. }
            | Self::PaneScrollChanged { pane_id } => Some(pane_id),
            Self::Custom(value) => value.get("pane_id").and_then(Value::as_str),
            Self::Lifecycle(_) => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Lifecycle(kind) => json!({ "type": kind.dot_name() }),
            Self::PaneAgentStatusChanged {
                pane_id,
                agent_status,
            } => {
                let mut value = json!({
                    "type": "pane.agent_status_changed",
                    "pane_id": pane_id,
                });
                if let Some(status) = agent_status {
                    value["agent_status"] = json!(status);
                }
                value
            }
            Self::PaneOutputMatched {
                pane_id,
                source,
                lines,
                matcher,
                strip_ansi,
            } => {
                let mut value = json!({
                    "type": "pane.output_matched",
                    "pane_id": pane_id,
                    "source": source,
                    "match": matcher,
                    "strip_ansi": strip_ansi,
                });
                if let Some(lines) = lines {
                    value["lines"] = json!(lines);
                }
                value
            }
            Self::PaneScrollChanged { pane_id } => {
                json!({ "type": "pane.scroll_changed", "pane_id": pane_id })
            }
            Self::Custom(value) => value.clone(),
        }
    }

    /// Decodes an entry; anything unknown becomes [`Subscription::Custom`].
    pub fn from_value(value: Value) -> Self {
        #[derive(Deserialize)]
        struct StatusWire {
            pane_id: String,
            #[serde(default)]
            agent_status: Option<AgentStatus>,
        }
        #[derive(Deserialize)]
        struct OutputWire {
            pane_id: String,
            source: ReadSource,
            #[serde(default)]
            lines: Option<u32>,
            r#match: OutputMatch,
            #[serde(default = "default_true")]
            strip_ansi: bool,
        }
        #[derive(Deserialize)]
        struct ScrollWire {
            pane_id: String,
        }
        fn default_true() -> bool {
            true
        }

        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "pane.agent_status_changed" => {
                match serde_json::from_value::<StatusWire>(value.clone()) {
                    Ok(wire) => Self::PaneAgentStatusChanged {
                        pane_id: wire.pane_id,
                        agent_status: wire.agent_status,
                    },
                    Err(_) => Self::Custom(value),
                }
            }
            "pane.output_matched" => match serde_json::from_value::<OutputWire>(value.clone()) {
                Ok(wire) => Self::PaneOutputMatched {
                    pane_id: wire.pane_id,
                    source: wire.source,
                    lines: wire.lines,
                    matcher: wire.r#match,
                    strip_ansi: wire.strip_ansi,
                },
                Err(_) => Self::Custom(value),
            },
            "pane.scroll_changed" => match serde_json::from_value::<ScrollWire>(value.clone()) {
                Ok(wire) => Self::PaneScrollChanged {
                    pane_id: wire.pane_id,
                },
                Err(_) => Self::Custom(value),
            },
            other => match LifecycleKind::from_dot_name(other) {
                Some(kind) if kind.is_subscribable() => Self::Lifecycle(kind),
                _ => Self::Custom(value),
            },
        }
    }
}

impl Serialize for Subscription {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Subscription {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_value(Value::deserialize(deserializer)?))
    }
}

/// Parameters of `events.subscribe`. herdr: `src/api/schema/events.rs:12`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventsSubscribeParams {
    pub subscriptions: Vec<Subscription>,
}

/// Status change payload, used by the history form and the per-pane form.
/// herdr: `src/api/schema/events.rs:399` and `:540`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneAgentStatusChangedEvent {
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent_status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient_string_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub state_labels: BTreeMap<String, String>,
}

/// herdr: `src/api/schema/events.rs:392`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneOutputMatchedEvent {
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub matched_line: String,
    pub read: PaneReadResult,
}

/// herdr: `src/api/schema/events.rs:414`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneScrollChangedEvent {
    pub pane_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub workspace_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub scroll: PaneScrollInfo,
}

/// One pushed event. herdr: `EventData`, `src/api/schema/events.rs:422`.
///
/// Decoding never fails on a well-formed event line: a kind or payload this
/// client cannot type becomes [`Event::Other`]. Events are wake-ups; current
/// state comes from `session.snapshot`.
///
/// Events of different kinds do not arrive in the order they happened: herdr
/// writes all matches of one subscription entry before those of the next
/// (`src/api/server.rs:963-990`). Order holds within one entry only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    WorkspaceCreated {
        workspace: WorkspaceInfo,
    },
    WorkspaceUpdated {
        workspace: WorkspaceInfo,
    },
    WorkspaceMetadataUpdated {
        workspace: WorkspaceInfo,
    },
    WorkspaceClosed {
        workspace_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<WorkspaceInfo>,
    },
    WorkspaceRenamed {
        workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        label: String,
    },
    WorkspaceMoved {
        workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        insert_index: u64,
        #[serde(default, deserialize_with = "nd")]
        workspaces: Vec<WorkspaceInfo>,
    },
    WorkspaceReordered {
        #[serde(default, deserialize_with = "nd")]
        workspace_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_workspace_id: Option<String>,
        #[serde(default, deserialize_with = "nd")]
        workspaces: Vec<WorkspaceInfo>,
    },
    WorkspaceFocused {
        workspace_id: String,
    },
    WorktreeCreated {
        workspace: WorkspaceInfo,
        worktree: WorktreeInfo,
    },
    WorktreeOpened {
        workspace: WorkspaceInfo,
        worktree: WorktreeInfo,
        #[serde(default, deserialize_with = "nd")]
        already_open: bool,
    },
    WorktreeRemoved {
        workspace_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<WorkspaceInfo>,
        worktree: WorktreeInfo,
        #[serde(default, deserialize_with = "nd")]
        forced: bool,
    },
    TabCreated {
        tab: TabInfo,
    },
    TabClosed {
        tab_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
    },
    TabRenamed {
        tab_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        label: String,
    },
    TabMoved {
        tab_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        insert_index: u64,
        #[serde(default, deserialize_with = "nd")]
        tabs: Vec<TabInfo>,
    },
    TabFocused {
        tab_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
    },
    PaneCreated {
        pane: PaneInfo,
    },
    PaneClosed {
        pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
    },
    PaneUpdated {
        pane: PaneInfo,
    },
    PaneFocused {
        pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
    },
    PaneMoved {
        #[serde(default, deserialize_with = "nd")]
        previous_pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        previous_workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        previous_tab_id: String,
        pane: Box<PaneInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_workspace: Option<WorkspaceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_tab: Option<TabInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closed_workspace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closed_tab_id: Option<String>,
    },
    /// In the event history only; herdr 0.9.5 has no subscription for it.
    PaneOutputChanged {
        pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
        #[serde(default, deserialize_with = "nd")]
        revision: u64,
    },
    PaneExited {
        pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
    },
    PaneAgentDetected {
        pane_id: String,
        #[serde(default, deserialize_with = "nd")]
        workspace_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, deserialize_with = "nd", skip_serializing_if = "is_false")]
        released: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        final_status: Option<AgentStatus>,
    },
    /// Delivered only through a per-pane subscription.
    PaneAgentStatusChanged(PaneAgentStatusChangedEvent),
    LayoutUpdated {
        layout: PaneLayoutSnapshot,
    },
    /// Per-pane subscription event `pane.output_matched`.
    #[serde(skip)]
    PaneOutputMatched(PaneOutputMatchedEvent),
    /// Per-pane subscription event `pane.scroll_changed`.
    #[serde(skip)]
    PaneScrollChanged(PaneScrollChangedEvent),
    /// An event this client cannot type (newer herdr, or a changed payload).
    #[serde(skip)]
    Other {
        event: String,
        data: Value,
    },
}

impl Event {
    /// Decodes one event line value (`{"event": ..., "data": ...}`).
    ///
    /// Returns `None` when the value is not an event envelope at all.
    pub fn from_envelope(envelope: &Value) -> Option<Event> {
        let name = envelope.get("event")?.as_str()?;
        let data = envelope.get("data").cloned().unwrap_or(Value::Null);
        let other = |data: Value| Event::Other {
            event: name.to_owned(),
            data,
        };
        let decoded = match name {
            "pane.agent_status_changed" => serde_json::from_value(data.clone())
                .map(Event::PaneAgentStatusChanged)
                .ok(),
            "pane.output_matched" => serde_json::from_value(data.clone())
                .map(Event::PaneOutputMatched)
                .ok(),
            "pane.scroll_changed" => serde_json::from_value(data.clone())
                .map(Event::PaneScrollChanged)
                .ok(),
            _ => {
                // Lifecycle data is tagged with the same snake_case name as the
                // envelope; add the tag when a server omits it.
                let mut tagged = data.clone();
                if let Value::Object(map) = &mut tagged {
                    map.entry("type")
                        .or_insert_with(|| Value::String(name.to_owned()));
                }
                serde_json::from_value::<Event>(tagged).ok()
            }
        };
        Some(decoded.unwrap_or_else(|| other(data)))
    }

    /// Encodes the event as herdr writes it on a subscription connection.
    /// `PaneAgentStatusChanged` is written in its per-pane form.
    pub fn to_envelope(&self) -> Value {
        match self {
            Event::PaneAgentStatusChanged(event) => {
                json!({ "event": "pane.agent_status_changed", "data": event })
            }
            Event::PaneOutputMatched(event) => {
                json!({ "event": "pane.output_matched", "data": event })
            }
            Event::PaneScrollChanged(event) => {
                json!({ "event": "pane.scroll_changed", "data": event })
            }
            Event::Other { event, data } => json!({ "event": event, "data": data }),
            lifecycle => {
                let data = serde_json::to_value(lifecycle).unwrap_or(Value::Null);
                let name = data
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                json!({ "event": name, "data": data })
            }
        }
    }

    /// The event name as it appears on the wire.
    pub fn name(&self) -> String {
        self.to_envelope()
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    /// The lifecycle kind, when this is a typed lifecycle event.
    pub fn lifecycle_kind(&self) -> Option<LifecycleKind> {
        match self {
            Event::PaneAgentStatusChanged(_) => Some(LifecycleKind::PaneAgentStatusChanged),
            Event::PaneOutputMatched(_) | Event::PaneScrollChanged(_) | Event::Other { .. } => None,
            lifecycle => LifecycleKind::from_wire_name(&lifecycle.name()),
        }
    }

    /// False for [`Event::Other`].
    pub fn is_typed(&self) -> bool {
        !matches!(self, Event::Other { .. })
    }
}

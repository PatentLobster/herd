//! The methods this client speaks, and the result shape of each.
//!
//! Method names: herdr `src/api/schema.rs:47` (`Method`). Result shapes:
//! `src/api/schema/response.rs:44` (`ResponseResult`). Which result a method
//! returns: the handlers in `src/app/api/*.rs` and `src/api/server.rs`. The
//! schema does not say, so `tests/contract.rs` pins each pairing to its handler.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::events::EventsSubscribeParams;
use crate::open_enum::{lenient_option, null_default as nd};
use crate::types::*;

/// A typed `result` object. `TYPE` is its `"type"` tag.
pub trait ResultPayload: DeserializeOwned + Serialize {
    const TYPE: &'static str;
}

macro_rules! result_payload {
    ($(#[$meta:meta])* $name:ident = $tag:literal { $($(#[$fmeta:meta])* $field:ident : $ty:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $name {
            $( $(#[$fmeta])* pub $field: $ty, )*
        }
        impl ResultPayload for $name {
            const TYPE: &'static str = $tag;
        }
    };
}

result_payload! {
    /// `ping` result. `protocol` is herdr's binary protocol number; it does
    /// not gate the JSON API and must not be compared for equality.
    Pong = "pong" {
        #[serde(default, deserialize_with = "nd")]
        version: String,
        #[serde(default, deserialize_with = "nd")]
        protocol: u32,
        #[serde(default, deserialize_with = "lenient_option")]
        capabilities: Option<ServerCapabilities>,
    }
}
result_payload! { SnapshotResult = "session_snapshot" { snapshot: Box<SessionSnapshot> } }
result_payload! { WorkspaceListResult = "workspace_list" { workspaces: Rows<WorkspaceInfo> } }
result_payload! { TabListResult = "tab_list" { tabs: Rows<TabInfo> } }
result_payload! { TabInfoResult = "tab_info" { tab: TabInfo } }
result_payload! {
    /// `tab.create` result.
    TabCreated = "tab_created" { tab: TabInfo, root_pane: PaneInfo }
}
result_payload! {
    /// `workspace.create` result: the new workspace, its one tab and that
    /// tab's root pane.
    WorkspaceCreated = "workspace_created" {
        workspace: WorkspaceInfo,
        tab: TabInfo,
        root_pane: PaneInfo,
    }
}
result_payload! {
    /// `pane.process_info` result.
    PaneProcessInfoResult = "pane_process_info" { process_info: PaneProcessInfo }
}
result_payload! { AgentListResult = "agent_list" { agents: Rows<AgentInfo> } }
result_payload! { AgentInfoResult = "agent_info" { agent: AgentInfo } }
result_payload! {
    /// `agent.start` result; `argv` is the command herdr typed into the pane.
    AgentStarted = "agent_started" {
        agent: AgentInfo,
        #[serde(default, deserialize_with = "nd")]
        argv: Vec<String>,
    }
}
result_payload! { AgentPrompted = "agent_prompted" { agent: AgentInfo } }
result_payload! { PaneInfoResult = "pane_info" { pane: PaneInfo } }
result_payload! { PaneListResult = "pane_list" { panes: Rows<PaneInfo> } }
result_payload! { PaneSwapOutcome = "pane_swap" { swap: PaneSwapResult } }
result_payload! { PaneMoveOutcome = "pane_move" { move_result: PaneMoveResult } }
result_payload! { PaneResizeOutcome = "pane_resize" { resize: PaneResizeResult } }
result_payload! { PaneReadOutcome = "pane_read" { read: PaneReadResult } }
result_payload! { PaneLayoutResult = "pane_layout" { layout: PaneLayoutSnapshot } }
result_payload! { LayoutExportResult = "layout_export" { layout: LayoutDescription } }
result_payload! { LayoutSplitRatioSet = "layout_split_ratio_set" { layout: LayoutDescription } }
result_payload! {
    /// `notification.show` result.
    NotificationShown = "notification_show" {
        #[serde(default, deserialize_with = "nd")]
        shown: bool,
        #[serde(default, deserialize_with = "nd")]
        reason: NotificationShowReason,
    }
}
result_payload! { SubscriptionStarted = "subscription_started" {} }
result_payload! { OkResult = "ok" {} }

macro_rules! method_table {
    ($( $variant:ident => $wire:literal, $params:ty, $result:ty, $mutating:literal; )+) => {
        /// A herdr socket method this client has a typed call for.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Method {
            $( #[doc = concat!("`", $wire, "`")] $variant, )+
        }

        impl Method {
            /// Every method of this client, in declaration order.
            pub const ALL: &'static [Method] = &[$(Method::$variant),+];

            /// The method name on the wire.
            pub fn as_str(self) -> &'static str {
                match self { $( Method::$variant => $wire, )+ }
            }

            /// The `result.type` herdr 0.9.5 answers with.
            pub fn result_type(self) -> &'static str {
                match self { $( Method::$variant => <$result as ResultPayload>::TYPE, )+ }
            }

            /// Whether the method changes server state or types into a pane.
            pub fn is_mutating(self) -> bool {
                match self { $( Method::$variant => $mutating, )+ }
            }

            pub fn from_wire(name: &str) -> Option<Method> {
                match name { $( $wire => Some(Method::$variant), )+ _ => None }
            }
        }

        /// Hooks for the schema contract test and the fake server: decode a
        /// JSON value into this crate's typed shape and encode it again.
        #[doc(hidden)]
        pub mod contract {
            use super::*;

            /// `params` → typed params → JSON.
            pub fn roundtrip_params(method: Method, params: Value) -> Result<Value, serde_json::Error> {
                match method {
                    $( Method::$variant => {
                        serde_json::to_value(serde_json::from_value::<$params>(params)?)
                    } )+
                }
            }

            /// `result` → typed result → JSON (with the `type` tag restored).
            pub fn roundtrip_result(method: Method, result: Value) -> Result<Value, serde_json::Error> {
                match method {
                    $( Method::$variant => {
                        let typed = serde_json::from_value::<$result>(result)?;
                        let mut value = serde_json::to_value(typed)?;
                        if let Value::Object(map) = &mut value {
                            map.insert(
                                "type".into(),
                                Value::String(<$result as ResultPayload>::TYPE.into()),
                            );
                        }
                        Ok(value)
                    } )+
                }
            }
        }
    };
}

method_table! {
    Ping => "ping", Empty, Pong, false;
    SessionSnapshot => "session.snapshot", Empty, SnapshotResult, false;
    WorkspaceList => "workspace.list", Empty, WorkspaceListResult, false;
    WorkspaceCreate => "workspace.create", WorkspaceCreateParams, WorkspaceCreated, true;
    TabList => "tab.list", TabListParams, TabListResult, false;
    TabGet => "tab.get", TabTarget, TabInfoResult, false;
    TabCreate => "tab.create", TabCreateParams, TabCreated, true;
    TabRename => "tab.rename", TabRenameParams, TabInfoResult, true;
    TabMove => "tab.move", TabMoveParams, TabListResult, true;
    TabClose => "tab.close", TabTarget, OkResult, true;
    AgentList => "agent.list", Empty, AgentListResult, false;
    AgentGet => "agent.get", AgentTarget, AgentInfoResult, false;
    AgentStart => "agent.start", AgentStartParams, AgentStarted, true;
    AgentPrompt => "agent.prompt", AgentPromptParams, AgentPrompted, true;
    AgentRename => "agent.rename", AgentRenameParams, AgentInfoResult, true;
    PaneList => "pane.list", PaneListParams, PaneListResult, false;
    PaneGet => "pane.get", PaneTarget, PaneInfoResult, false;
    PaneRead => "pane.read", PaneReadParams, PaneReadOutcome, false;
    PaneLayout => "pane.layout", PaneLayoutParams, PaneLayoutResult, false;
    PaneProcessInfo => "pane.process_info", PaneProcessInfoParams, PaneProcessInfoResult, false;
    PaneSplit => "pane.split", PaneSplitParams, PaneInfoResult, true;
    PaneSwap => "pane.swap", PaneSwapParams, PaneSwapOutcome, true;
    PaneMove => "pane.move", PaneMoveParams, PaneMoveOutcome, true;
    PaneResize => "pane.resize", PaneResizeParams, PaneResizeOutcome, true;
    PaneRename => "pane.rename", PaneRenameParams, PaneInfoResult, true;
    PaneSendText => "pane.send_text", PaneSendTextParams, OkResult, true;
    PaneSendKeys => "pane.send_keys", PaneSendKeysParams, OkResult, true;
    PaneSendInput => "pane.send_input", PaneSendInputParams, OkResult, true;
    PaneReportAgentSession => "pane.report_agent_session", PaneReportAgentSessionParams, OkResult, true;
    PaneReportMetadata => "pane.report_metadata", PaneReportMetadataParams, OkResult, true;
    PaneClose => "pane.close", PaneTarget, OkResult, true;
    PaneFocus => "pane.focus", PaneTarget, PaneInfoResult, true;
    LayoutExport => "layout.export", LayoutExportParams, LayoutExportResult, false;
    LayoutSetSplitRatio => "layout.set_split_ratio", LayoutSetSplitRatioParams, LayoutSplitRatioSet, true;
    NotificationShow => "notification.show", NotificationShowParams, NotificationShown, true;
    EventsSubscribe => "events.subscribe", EventsSubscribeParams, SubscriptionStarted, false;
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

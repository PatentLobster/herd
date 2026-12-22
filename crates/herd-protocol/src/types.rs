//! Method params and results (wire.md sections 3, 6 and 7; cli.md section 4).
//!
//! Params structs refuse unknown fields (an unknown param is `bad_request`). Result structs
//! ignore unknown fields and default missing ones (wire.md section 4, rule 2), so a client
//! reads an older or newer daemon. Values of open sets (actor kind, channel, kinds, statuses)
//! are strings in results, so an unknown value never fails a read.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn is_false(b: &bool) -> bool {
    !*b
}

// ---------------------------------------------------------------------- hello

/// `hello` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloParams {
    /// The client's name and version, for example `herd-cli/0.1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The client's api.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<u32>,
    /// The client's revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
}

/// `hello` result (wire.md section 3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelloResult {
    /// Always `"herd"`.
    pub protocol: String,
    /// The daemon's api.
    pub api: u32,
    /// The daemon's revision.
    pub rev: u32,
    /// The daemon's version.
    pub daemon: String,
    /// The profile name of this instance.
    pub profile: String,
    /// The machine id.
    pub machine: String,
    /// The current db epoch.
    pub epoch: String,
    /// The newest cursor.
    pub head: String,
    /// Whether herd is paused.
    pub paused: bool,
    /// What this daemon can do now (`herdr` absent while herdr is unreachable).
    pub capabilities: Vec<String>,
}

// --------------------------------------------------------------------- events

/// Who wrote an event or a command (wire.md section 5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireActor {
    /// `owner`, `session`, `local`, `rule`, `herdd`.
    pub kind: String,
    /// Session id or rule id; empty otherwise.
    pub id: String,
}

/// One hold of a forced Lit (profile.md section 3, "Lanes"): an item is forced Lit while it
/// has at least one. On an item's `lane`, in the lane layer of a trace, in the events of a
/// forced Lit and in a `lit.clear` that waits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    /// Names the hold among its item's: the source, then for a `lit.force` the caller
    /// (`move`, `force:owner`, `force:local`, `force:session:<id>`).
    pub id: String,
    /// What made it: `move` (herd, when a change moved the item into a lane) or `force` (a
    /// `lit.force`).
    pub source: String,
    /// Why, one line.
    pub reason: String,
    /// Who made it: the caller of the `lit.force`, or the caller whose change moved the item.
    pub by: WireActor,
    /// When, RFC 3339.
    pub at: String,
}

/// What an event is about. Absent parts are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireSubject {
    /// Plan id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Item id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Session id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// An event as sent on either transport (wire.md section 6).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireEvent {
    /// `<machine>.<epoch>.<seq>`.
    pub id: String,
    /// `<epoch>:<seq>` in the current epoch.
    pub cursor: String,
    /// RFC 3339 time.
    pub ts: String,
    /// The profile name.
    pub profile: String,
    /// The event kind (an open set: unknown kinds are ignored).
    pub kind: String,
    /// Who.
    pub actor: WireActor,
    /// How.
    pub channel: String,
    /// The command id or event id that led to it.
    pub cause: Option<String>,
    /// What about.
    pub subject: WireSubject,
    /// The kind's fields.
    pub payload: Value,
}

/// `events.read` params (wire.md section 6). Open until api 1.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsReadParams {
    /// A cursor, `"0"` or `"head"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// A named consumer, read from its saved cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer: Option<String>,
    /// Default 200, at most 1000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Exact kinds or prefixes with a trailing `.*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Plan filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Item filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Session filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Keep only the events addressed to the caller (data.md section 6).
    #[serde(default, skip_serializing_if = "is_false")]
    pub inbox: bool,
    /// Move the consumer to `next` when the read succeeds.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ack: bool,
    /// Long-poll: wait up to this long for the first matching event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

/// `events.read` result. Open until api 1.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsReadResult {
    /// The events, in `seq` order.
    pub events: Vec<WireEvent>,
    /// The cursor to pass as the next `since`.
    pub next: String,
    /// The newest cursor.
    pub head: String,
    /// True when events after `next` exist.
    pub more: bool,
}

/// `events.follow` params: as `events.read`, without `limit`, `ack` and `wait_ms`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsFollowParams {
    /// A cursor, `"0"` or `"head"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// A named consumer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer: Option<String>,
    /// Exact kinds or prefixes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Plan filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Item filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Session filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Keep only the caller's news.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inbox: bool,
}

/// The first result line of `events.follow`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FollowStarted {
    /// Always true.
    pub following: bool,
    /// The cursor the stream starts after.
    pub from: String,
}

/// Every later line of `events.follow`: `{"event":{…}}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FollowLine {
    /// The event.
    pub event: WireEvent,
}

/// `events.ack` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsAckParams {
    /// The consumer to move.
    pub consumer: String,
    /// Its new cursor.
    pub cursor: String,
}

/// `events.ack` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsAckResult {
    /// The consumer.
    pub consumer: String,
    /// Its cursor now.
    pub cursor: String,
}

// ------------------------------------------------------------------- commands

/// `cmd.submit` params (wire.md section 8).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdSubmitParams {
    /// The client-made command id.
    pub id: String,
    /// The command kind.
    pub kind: String,
    /// The kind's params ([`crate::kinds`]).
    #[serde(default)]
    pub params: Map<String, Value>,
    /// For act and loosen kinds except `ack`; default now + 10 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Wait this long for a terminal status before answering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    /// Decide and render, store nothing.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dry_run: bool,
}

/// `cmd.approve` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdApproveParams {
    /// The command id.
    pub id: String,
    /// The second confirmation for a loosening filed by a non-owner.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,
}

/// `cmd.get` and `cmd.dismiss` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdIdParams {
    /// The command id.
    pub id: String,
}

/// A command as shown on the wire (wire.md section 7, "Shapes").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireCommand {
    /// The client-made id.
    pub id: String,
    /// The kind.
    pub kind: String,
    /// `record`, `act`, `tighten`, `loosen`.
    pub class: String,
    /// The params as stored.
    pub params: Value,
    /// Who submitted it.
    pub actor: WireActor,
    /// How it arrived.
    pub channel: String,
    /// What led to it.
    pub cause: Option<String>,
    /// The command status.
    pub status: String,
    /// The level `decide()` gave; null for kinds without one.
    pub level: Option<String>,
    /// Why it has this status.
    pub reason: Option<String>,
    /// Who let an act command run: `owner` or `herd`. Left out while it waits, and when it
    /// never was approved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    /// The exact text the executor will type.
    pub rendered: Option<String>,
    /// RFC 3339 time.
    pub created_at: String,
    /// RFC 3339 time.
    pub expires_at: Option<String>,
    /// What it did.
    pub result: Option<Value>,
    /// `cmd.get` only: the `decide()` trace stored with the command's level, as `policy.show`
    /// gives one. Left out for a command that has no level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<Value>,
}

/// The result of `cmd.submit`, `cmd.approve`, `cmd.dismiss` and `cmd.get`, and what a CLI
/// write prints (cli.md section 4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CmdResult {
    /// The command.
    pub command: WireCommand,
    /// True for a dry run; left out when false.
    #[serde(skip_serializing_if = "is_false")]
    pub dry_run: bool,
    /// True when the CLI spooled the command; left out when false.
    #[serde(skip_serializing_if = "is_false")]
    pub spooled: bool,
}

// ------------------------------------------------------------------- sessions

/// `session.report` params (wire.md section 7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionReportParams {
    /// The manifest id.
    pub harness: String,
    /// `session_start`, `blocked`, `turn_failed` or `turn_start` (the last two from herd's
    /// Pi extension).
    pub event: String,
    /// The harness's own session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    /// `startup`, `resume`, `clear`, `compact`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `permission` or `question`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<String>,
    /// The question or prompt text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The tool asking for permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The harness's native permission mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<String>,
    /// The transcript path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// With `turn_failed`: the harness's own name for the error, such as Claude Code's
    /// `rate_limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `session.gate` params (wire.md section 7): herd's Pi extension asks before
/// every tool call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGateParams {
    /// The manifest id.
    pub harness: String,
    /// The tool the model called.
    pub tool: String,
    /// The extension's own mode, from `--herd-gate`: `ask`, `reviewed` or `off`.
    pub gate: String,
    /// The harness's own session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    /// True when the tool is the harness's own built-in tool of that name (an extension can
    /// replace a built-in tool under the same name).
    #[serde(default)]
    pub builtin: bool,
    /// True when another tool made the call (a `codemode` script).
    #[serde(default)]
    pub parent: bool,
}

/// `session.gate` result: `allow`, `ask` (the extension asks the owner in the pane) or
/// `deny`, with the reason.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionGateResult {
    /// `allow`, `ask` or `deny`.
    pub decision: String,
    /// Why, in words the model and the owner read.
    pub reason: String,
}

/// `session.deliver` params (wire.md section 7): one of herd's Claude hooks, or the waiter
/// herd's Pi extension runs, asks for the session's next message. Socket only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDeliverParams {
    /// The manifest id.
    pub harness: String,
    /// `stop`: the stop hook, at the end of a turn; answered at once. `wait`: herd's
    /// waiter, while the session rests; answered when a message is due, or with nothing
    /// when another waiter of the session takes over.
    pub hook: String,
    /// The harness's own session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    /// Claude Code's `stop_hook_active`: Claude continues because a `Stop` hook blocked the
    /// last stop or woke the session (herd's waiter is one). With `stop`, herdd answers
    /// nothing when it is true and herd's stop hook blocked the session's last stop.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stop_hook_active: bool,
}

/// `session.deliver` result: the message, or nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionDeliverResult {
    /// The text to give the agent; left out when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A session as shown on the wire (wire.md section 7, "Shapes").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireSession {
    /// herd's session id.
    pub id: String,
    /// The manifest id.
    pub harness: String,
    /// The harness's own session id.
    pub harness_session: Option<String>,
    /// Null for an unmanaged agent.
    pub role: Option<String>,
    /// The herdr agent name.
    pub name: Option<String>,
    /// Plan id.
    pub plan: Option<String>,
    /// Item id.
    pub item: Option<String>,
    /// `starting`, `live`, `exited`, `lost`.
    pub state: Option<String>,
    /// `idle`, `working`, `blocked`, `done`, `unknown`.
    pub status: Option<String>,
    /// Why blocked.
    pub blocked_kind: Option<String>,
    /// herdr pane id.
    pub pane: Option<String>,
    /// Where the pane sits, for people.
    #[serde(rename = "where")]
    pub where_: Option<String>,
    /// The permission mode last known.
    pub perm: Option<String>,
    /// How the contract reached the agent.
    pub contract_via: Option<String>,
    /// A resume command for the board.
    pub resume: Option<Vec<String>>,
    /// The question or prompt text of a blocked session; agent text, shown as plain text
    /// (api 0 addition, `sessions.list`; left out when absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_text: Option<String>,
    /// RFC 3339 time of the last status change (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_at: Option<String>,
    /// RFC 3339 time the row was made (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// RFC 3339 time of the last milestone the session reported (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_milestone_at: Option<String>,
    /// RFC 3339 time the session last started a turn (its newest `session.status` to
    /// `working`): when someone last wrote to it. `sessions.list` only (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_at: Option<String>,
    /// The model herd started it with (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The composer held text herd did not type (api 0 addition; left out when false).
    #[serde(skip_serializing_if = "is_false")]
    pub composer_dirty: bool,
    /// The current binding names an agent herd did not start (data.md section 5, orders 1,
    /// 2b, 2c); herd does not read, type into or close it (api 0 addition; left out when
    /// false).
    #[serde(skip_serializing_if = "is_false")]
    pub restored: bool,
    /// An event addressed to the session lies past its cursor (data.md section 6, "Who has
    /// news"): the board offers Wake (api 0 addition; left out when false).
    #[serde(skip_serializing_if = "is_false")]
    pub has_news: bool,
    /// The owner's `pane.focus` of this session passes the act check now: a live row with a
    /// current binding (herdr settled, or bound in this herdr lifetime), herd's own or
    /// one herd did not start. Set by `sessions.list` for every row; left out elsewhere
    /// (api 0 addition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focusable: Option<bool>,
    /// Why the act check would refuse an act on this session now, by act kind, for what the
    /// row does not show itself: `pane.focus` (the focus check's reason, such as `lifetime`
    /// or `state`), `pane.reply` and `session.wake` (`no_composer`), `session.restart`
    /// (`no_harness_session`, `no_resume`). `sessions.list` only; left out when empty (api 0
    /// addition).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unavailable: BTreeMap<String, String>,
    /// The session's guard mode while it is not `free` (wire.md section 8, "Take over and
    /// hand back"). `sessions.list` only; left out while the session is free.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<WireGuard>,
    /// How herd's messages reach the session now: `hook` (Claude Code's hooks carry them)
    /// or `keys` (typed after the composer check). `sessions.list` only, for the sessions herd
    /// started; left out elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// The judge's latest answer about the session (profile.md section 6, "The judge"), from
    /// its newest `session.judged` event. `sessions.list` only; left out when the judge never
    /// answered about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judged: Option<WireJudged>,
    /// For a live agent herd did not start: the roles `session.adopt` may give it, those of
    /// `planner`, `worker` and `desk` its harness manifest lists (wire.md section 8).
    /// `sessions.list` only; left out for every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adopt_roles: Option<Vec<String>>,
}

/// The judge's latest answer about a session (wire.md section 7, "Shapes"), as its
/// `session.judged` event has it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireJudged {
    /// `done`, `continue`, `needs_user` or `blocked`; null when the judge gave no answer.
    pub verdict: Option<String>,
    /// The judge's one line, or without an answer what went wrong. Program text: shown as
    /// plain text.
    pub reason: String,
    /// Without an answer, why: `timeout`, `exit`, `malformed`, … (wire.md section 6).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When, RFC 3339.
    pub at: String,
}

/// A session's guard (wire.md section 7, "Shapes"): its mode, who set it and when, and while
/// it is held, what herd parked since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireGuard {
    /// `guarded` or `held`.
    pub mode: String,
    /// Who set it: for `held`, who holds the session.
    pub by: WireActor,
    /// When, RFC 3339.
    pub since: String,
    /// The take-over's reason, when it gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// While held: the acts on the session herd parked since it was taken over.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked: Option<u32>,
}

/// `sessions.list` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsListParams {
    /// Only these states; empty means `starting` and `live`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Only this plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// `sessions.list` result (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionsListResult {
    /// The sessions, oldest first.
    pub sessions: Vec<WireSession>,
}

// --------------------------------------------------------------- command list

/// `cmd.list` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdListParams {
    /// Only these statuses; empty means every status.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<String>,
    /// Only commands about this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Only commands about this item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Exact kinds or prefixes with a trailing `.*`; empty means every kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Default 50, at most 200.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// `cmd.list` result (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CmdListResult {
    /// The commands, newest first.
    pub commands: Vec<WireCommand>,
    /// True when more commands match than `limit`.
    pub more: bool,
}

// --------------------------------------------------------------------- layout

/// `layout.get` params: none (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutGetParams {}

/// `layout.tidy` params (api 0 addition): `apply` false (the default) answers the plan only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutTidyParams {
    /// Move and rename the panes; false: answer what tidy would do and change nothing.
    #[serde(default)]
    pub apply: bool,
}

/// A rectangle in terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutRect {
    /// Column of the left edge.
    pub x: u32,
    /// Row of the top edge.
    pub y: u32,
    /// Width in cells.
    pub w: u32,
    /// Height in cells.
    pub h: u32,
}

/// One pane of a tab, at herdr's geometry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutPane {
    /// herdr's pane id.
    pub pane: String,
    /// Column of the left edge.
    pub x: u32,
    /// Row of the top edge.
    pub y: u32,
    /// Width in cells.
    pub w: u32,
    /// Height in cells.
    pub h: u32,
    /// herdr's focus.
    pub focused: bool,
    /// The live session row bound to the pane, managed or not; null when there is none.
    pub session: Option<String>,
    /// herdr's agent kind in the pane; null for a shell.
    pub agent: Option<String>,
    /// The name the owner gave the pane in herdr (`pane.rename`, herdr's pane `label`), from
    /// the snapshot (a listing); null when the pane has none.
    pub label: Option<String>,
}

/// One split of a tab as herdr reports it: the rectangle it cuts in two, the way it cuts
/// (`right`: the two sides side by side, `down`: stacked) and the first side's share.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSplit {
    /// `right` or `down`, as herdr sends it.
    pub direction: String,
    /// The first side's share, herdr's 0.1 to 0.9.
    pub ratio: f64,
    /// Column of the left edge.
    pub x: u32,
    /// Row of the top edge.
    pub y: u32,
    /// Width in cells.
    pub w: u32,
    /// Height in cells.
    pub h: u32,
}

/// One tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutTab {
    /// herdr's tab id.
    pub id: String,
    /// The tab's label.
    pub label: String,
    /// The tab's area in cells.
    pub area: LayoutRect,
    /// One pane fills the tab (herdr's zoom): the tab's focused pane.
    pub zoomed: bool,
    /// The tab's splits, as herdr lists them (its split tree, flattened); empty for one pane.
    pub splits: Vec<LayoutSplit>,
    /// Its panes.
    pub panes: Vec<LayoutPane>,
}

/// One workspace.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutWorkspace {
    /// herdr's workspace id.
    pub id: String,
    /// The workspace's label.
    pub label: String,
    /// Its tabs, in herdr's order.
    pub tabs: Vec<LayoutTab>,
}

/// `layout.get` result (api 0 addition). No working directories.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutResult {
    /// `connected`, `unreachable`, `off`, `readonly`.
    pub herdr: String,
    /// RFC 3339 time of the snapshot; null when there is none.
    pub at: Option<String>,
    /// The workspaces, in herdr's order; empty while herdr is not connected.
    pub workspaces: Vec<LayoutWorkspace>,
}

// ----------------------------------------------------------------------- acks

/// `ack.diff` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckDiffParams {
    /// The `ack` command id.
    pub id: String,
}

/// The argv of one command rule of `rules.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleArgv {
    /// The rule id.
    pub rule: String,
    /// Its argv.
    pub argv: Vec<String>,
}

/// One file of an `ack.diff` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AckDiffFile {
    /// Path relative to `profile/`, as the ack lists it.
    pub file: String,
    /// The hash the ack lists.
    pub listed_hash: String,
    /// The hash of the live file now, or `absent`.
    pub live_hash: String,
    /// The hash of the acknowledged copy; null when there is none.
    pub acked_hash: Option<String>,
    /// The live file is the listed one: approving installs exactly what is shown.
    pub matches: bool,
    /// `direction` for `policy.toml`, `guarded` for every other file.
    pub class: String,
    /// One sentence per change, for a person.
    pub summary: Vec<String>,
    /// For `rules.toml`: the argv of every command rule in the live file.
    pub argv: Vec<RuleArgv>,
    /// A unified diff from the acknowledged copy to the live file; null when the file could
    /// not be read or is too large.
    pub diff: Option<String>,
    /// The diff was cut at 256 KiB.
    pub diff_truncated: bool,
    /// Why the file could not be shown.
    pub error: Option<String>,
}

/// `ack.diff` result (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AckDiffResult {
    /// The command id.
    pub id: String,
    /// The command status.
    pub status: String,
    /// Every file still matches what the ack lists.
    pub matches: bool,
    /// The files, in the order the ack lists them.
    pub files: Vec<AckDiffFile>,
}

/// `ack.file` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckFileParams {
    /// The `ack` command id.
    pub id: String,
    /// A file the ack lists, relative to `profile/`.
    pub file: String,
}

/// `ack.file` result: the live content of one listed file, for the owner to edit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AckFileResult {
    /// The command id.
    pub id: String,
    /// The file, as the ack lists it.
    pub file: String,
    /// The hash the ack lists.
    pub listed_hash: String,
    /// The hash of the live file now, or `absent`: the `base_hash` an edit of it names.
    pub live_hash: String,
    /// The live file is the listed one.
    pub matches: bool,
    /// The live content as text; null with `error`.
    pub content: Option<String>,
    /// Why the content is not given (not listed, not a profile file, outside, absent, too
    /// large, not UTF-8).
    pub error: Option<String>,
}

/// One edited file of `ack.approve_edited`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckEdit {
    /// A file the ack lists, relative to `profile/`.
    pub file: String,
    /// The live hash the edit started from (`ack.file`'s `live_hash`).
    pub base_hash: String,
    /// The owner's whole new content of the file.
    pub content: String,
}

/// `ack.approve_edited` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckApproveEditedParams {
    /// The `ack` command id.
    pub id: String,
    /// One entry per edited file, at least one, each file once.
    pub edits: Vec<AckEdit>,
    /// The owner confirmed the list of edited files; required.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,
}

// --------------------------------------------------------------------- library

/// `library.list` params (api 0 addition): all optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryListParams {
    /// A case-insensitive part of the title, the path or the description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    /// Only this category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Only what this herd session made (by its id and its harness session id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `library.get` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryGetParams {
    /// `<category>/<slug>`.
    pub path: String,
}

/// `library.comment` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryCommentParams {
    /// `<category>/<slug>`.
    pub path: String,
    /// The comment: the owner's own words, at most 4 KiB.
    pub text: String,
}

// ------------------------------------------------------------------- settings

/// `settings.get` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsGetParams {}

/// `presence.here` params (api 0 addition): none. The board says the owner is at it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresenceHereParams {}

/// `settings.set` params (api 0 addition): the whole list of hidden repositories, the
/// Floor's preferences (board v2), or both; what is left out stays as it was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSetParams {
    /// The repositories this machine's board hides, as items name them (`repo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<Vec<String>>,
    /// The Floor's preferences on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<FloorPrefs>,
    /// What the owner has read or hidden on this machine's board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<SeenPrefs>,
}

/// What the owner has read or hidden on this machine's board (board v2): the version of What's
/// new they marked read, and Home's Get started card hidden.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeenPrefs {
    /// The version of What's new marked read; null: none.
    #[serde(default)]
    pub whats_new: Option<String>,
    /// Home's Get started card is hidden.
    #[serde(default)]
    pub setup_hidden: bool,
}

/// One saved view of the Floor (board v2): its name, the filter text, the chip it filters by,
/// the grouping, the sort and the layout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorView {
    /// What the chip says.
    pub name: String,
    /// The filter box's text.
    #[serde(default)]
    pub q: String,
    /// The built-in chip it narrows (`need`, `mine`, `close`, `plan:<id>`); null for all.
    #[serde(default)]
    pub chip: Option<String>,
    /// `tab`, `plan`, `state` or `none`.
    pub group: String,
    /// `need`, `quiet`, `name`, `pane` or `mine`.
    pub sort: String,
    /// `tiles`, `rows` or `map`.
    pub layout: String,
}

/// The Floor's preferences on this machine (board v2): the last grouping, sort and layout, my
/// order and the pins (tile keys: `s:<session id>` or `p:<herdr pane id>`), and the saved views.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorPrefs {
    /// `tab`, `plan`, `state` or `none`; null: the default.
    #[serde(default)]
    pub group: Option<String>,
    /// `need`, `quiet`, `name`, `pane` or `mine`; null: the default.
    #[serde(default)]
    pub sort: Option<String>,
    /// `tiles`, `rows` or `map`; null: the default.
    #[serde(default)]
    pub layout: Option<String>,
    /// My order: tile keys, first to last.
    #[serde(default)]
    pub order: Vec<String>,
    /// Pinned tile keys.
    #[serde(default)]
    pub pins: Vec<String>,
    /// Saved views, in the order of their chips.
    #[serde(default)]
    pub views: Vec<FloorView>,
}

/// One repository the board knows, from the items' `repo` (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsRepo {
    /// The repository, as items name it.
    pub repo: String,
    /// How many items name it.
    pub items: u32,
    /// Of them, how many are not `done` or `closed`.
    pub open: u32,
    /// Whether this machine's board shows it.
    pub shown: bool,
}

/// `settings.get` and `settings.set` result (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsResult {
    /// Every repository items name, and every hidden one, sorted.
    pub repos: Vec<SettingsRepo>,
    /// The hidden repositories, sorted.
    pub hidden: Vec<String>,
    /// The Floor's preferences (board v2).
    pub floor: FloorPrefs,
    /// What the owner has read or hidden (board v2).
    pub seen: SeenPrefs,
    /// Where the settings live, relative to `HERD_HOME`.
    pub file: String,
}

// ----------------------------------------------------------------------- term

/// `term.control` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermControlParams {
    /// The view, from its stream's `hello`.
    pub view: String,
}

/// `term.input` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermInputParams {
    /// The view, from its stream's `hello`.
    pub view: String,
    /// What to type, as the terminal's bytes in UTF-8: Enter is `\r`, an arrow key its escape
    /// sequence.
    pub text: String,
}

/// `term.release` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermReleaseParams {
    /// The view, from its stream's `hello`.
    pub view: String,
}

// ----------------------------------------------------------------------- peek

/// `pane.peek` params (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanePeekParams {
    /// Pane ids, 1 to 24.
    pub panes: Vec<String>,
    /// Lines per pane, 1 to 12 (default 12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
}

/// One pane of a `pane.peek` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanePeek {
    /// The pane id asked for.
    pub pane: String,
    /// herd's session in the pane, when herd started it and bound it in this herdr lifetime.
    pub session: Option<String>,
    /// The last lines, ANSI stripped; agent text, shown as plain text. Null for a pane herd
    /// did not start (herdr is not asked) or when the read failed.
    pub text: Option<String>,
}

/// `pane.peek` result (api 0 addition).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanePeekResult {
    /// One entry per pane asked for, in the same order.
    pub panes: Vec<PanePeek>,
}

/// `whoami` result (wire.md section 7; cli.md section 4).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhoamiResult {
    /// The actor herdd derived.
    pub actor: WireActor,
    /// The caller's session, if it is one.
    pub session: Option<WireSession>,
    /// The session's role.
    pub role: Option<String>,
    /// The session's item.
    pub item: Option<String>,
    /// The session's plan.
    pub plan: Option<String>,
    /// `HERD_HOME`.
    pub home: String,
    /// The profile name.
    pub profile: String,
}

// ---------------------------------------------------------------------- items

/// `board.get` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardGetParams {
    /// Only this plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// `items.list` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemsListParams {
    /// Only this plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Only these states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<String>,
    /// Only startable items.
    #[serde(default, skip_serializing_if = "is_false")]
    pub startable: bool,
}

/// `items.get` params: `item`, or `note` + `key` (v1 addressing).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemsGetParams {
    /// `plan/key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// A note path (v1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// An entry key (v1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Add the counted thread ids.
    #[serde(default, skip_serializing_if = "is_false")]
    pub threads: bool,
}

/// An item as shown on the wire (wire.md section 7, "Shapes").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireItem {
    /// `plan/key`.
    pub id: String,
    /// Plan id.
    pub plan: String,
    /// Key.
    pub key: String,
    /// Title.
    pub title: String,
    /// The done rule.
    pub done_rule: String,
    /// The state.
    pub state: String,
    /// `owner/name`.
    pub repo: Option<String>,
    /// Ticket.
    pub ticket: Option<String>,
    /// Branch.
    pub branch: Option<String>,
    /// PR number.
    pub pr: Option<i64>,
    /// Head commit, from the facts.
    pub head_sha: Option<String>,
    /// Landed commit.
    pub land_sha: Option<String>,
    /// The counted verdict.
    pub verdict: Option<String>,
    /// Item ids this one depends on.
    pub depends_on: Vec<String>,
    /// Whether a worker may start now.
    pub startable: bool,
    /// The note path.
    pub note_path: Option<String>,
    /// The live session working on it.
    pub session: Option<String>,
    /// RFC 3339 time.
    pub updated_at: String,
    /// The item's lane and light, and why (profile.md section 3, "Lanes"):
    /// `{"name","light","why"}` with `grant` and `until` while the lane is switched, and
    /// `holds` (a list of [`Hold`]) while the item is forced Lit. Left out while the
    /// acknowledged `policy.toml` has no lane and the item is not forced Lit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane: Option<Value>,
}

/// `items.list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemsListResult {
    /// The items.
    pub items: Vec<WireItem>,
}

/// `items.get` result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemsGetResult {
    /// The item.
    pub item: WireItem,
    /// Its reports.
    pub reports: Vec<Value>,
    /// Its sessions.
    pub sessions: Vec<Value>,
    /// Its incidents.
    pub incidents: Vec<Value>,
    /// Its commands.
    pub commands: Vec<Value>,
    /// With `threads: true`: the ids of the open review threads that count, from the PR
    /// fact (data.md section 6, `threads.counted`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<String>>,
    /// With `threads: true`: each counted thread's `id`, `path`, `line` and `url` (the URL of
    /// its first comment), from the same fact (`threads.list`); api 0 addition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_list: Option<Vec<Value>>,
}

// ---------------------------------------------------------------------- board

/// `board.get` result, the skeleton's part of wire.md section 7.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardResult {
    /// The bridge's version ([`BRIDGE_SCHEMA`], cli.md section 6).
    pub schema: u32,
    /// The cursor the board was built at.
    pub cursor: String,
    /// The profile name.
    pub profile: String,
    /// Whether herd is paused.
    pub paused: bool,
    /// The end of the live away window (RFC 3339): the latest end of a live grant of origin
    /// `away`; null when none is live (wire.md section 7).
    pub away_until: Option<String>,
    /// `connected`, `unreachable`, `off`, `readonly`.
    pub herdr: String,
    /// The forge watcher: `ok` (the last read answered), `failed` (it did not; the facts are
    /// the last good ones), `off` (no forge configured, no `gh`, or no acknowledged profile).
    pub forge: String,
    /// Why the forge is `off` or `failed`, for the board; absent while it is `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge_why: Option<String>,
    /// Whether a web session exists.
    pub web_session: bool,
    /// The sections.
    pub sections: BoardSections,
    /// Items with an open PR (from the forge facts) and no live worker or reviewer:
    /// `{"item", "pr", "why"}` (wire.md section 7).
    pub orphans: Vec<Value>,
    /// Every plan with its item counts and startable items (wire.md section 7; api 0
    /// addition to the skeleton's board).
    pub plans: Vec<BoardPlan>,
    /// Notices after the owner's `inbox` cursor (the count behind `sections.notices`, which
    /// holds only the newest). Unknown outcomes are rows of `needs_you` and are not counted.
    pub unseen: u64,
    /// herd's supervisor: `{"mode", "configured", "budget_usd", "max_wakes", "today",
    /// "stopped"}` (wire.md section 7). Absent while it is off and none is set up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<Value>,
    /// Review backpressure: `{"waiting", "on", "queue"}` (wire.md section 7). Absent while
    /// `policy.toml` sets no `[backpressure]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backpressure: Option<Value>,
    /// The cost ledger rolled up, with the lanes' budgets (wire.md section 7). Absent while
    /// the ledger is empty and no budget or supervisor is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub costs: Option<Value>,
}

/// One plan on the board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardPlan {
    /// Plan id.
    pub id: String,
    /// Title.
    pub title: String,
    /// The plan state.
    pub state: String,
    /// The planner session, if any.
    pub planner: Option<String>,
    /// Items per state; every state is present.
    pub counts: BTreeMap<String, u64>,
    /// Items a worker may start now.
    pub startable: Vec<String>,
}

/// The board sections.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardSections {
    /// Rows the owner must act on. Never a notice.
    pub needs_you: Vec<BoardRow>,
    /// Notices after the owner's `inbox` cursor, newest first, at most 50: there to read,
    /// never counted as needing the owner (api 0 addition).
    pub notices: Vec<BoardRow>,
    /// Live sessions whose item is done or closed; empty until `close.done` exists.
    pub safe_to_close: Vec<BoardRow>,
    /// Sessions with an open `session.turn_done`.
    pub finished: Vec<BoardRow>,
    /// Sessions working.
    pub working: Vec<BoardRow>,
    /// Items with no event for `stale_days`; empty for now.
    pub stale: Vec<BoardRow>,
    /// Any other live session.
    pub idle: Vec<BoardRow>,
}

/// One board row: one session or one item, never both.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardRow {
    /// `session:<id>` or `item:<id>` or `command:<id>`.
    pub key: String,
    /// In `needs_you`: why.
    pub why: Option<String>,
    /// One line for a person.
    pub text: Option<String>,
    /// A session summary.
    pub session: Option<Value>,
    /// An item summary.
    pub item: Option<Value>,
    /// Commands waiting for the owner.
    pub commands: Vec<Value>,
    /// In `notices`: when the notice was raised (RFC 3339). Left out on other rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// In `notices`, on a card of herd's supervisor: `{"decision", "command"}`, the command
    /// only for `act` (wire.md section 7). Left out on other rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<Value>,
    /// In `needs_you`, on a row that asks the owner to decide: its decision card (wire.md
    /// section 7). Left out on other rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    /// In `notices`, on herd's card that a lane meets the bar `[grades]` sets: `{"lane",
    /// "light"}`, the light it has earned. The board's button sets it with a `lane.switch`
    /// on the owner's click (wire.md section 7). Left out on other rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promote: Option<Value>,
    /// In `notices`, on a notice the board offers a button for: `{"kind":"review","sha"}`
    /// for an item past its `[reviews] rounds` (the head herd started no reviewer for), and
    /// `{"kind":"intake","url"}` for an item made from an issue with no acceptance criteria
    /// (wire.md section 7). Left out on other rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<Value>,
}

/// A decision card (wire.md section 7, "Decision cards"): what herd asks the owner, the
/// answers it takes, where the board says more, and until when it takes one, as a row of the
/// board's Inbox shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    /// `command:<id>` for an approval, `ask:<incident id>` for a question.
    pub key: String,
    /// `approval` (a command waits for the owner's click) or `question` (a session asked
    /// with `herd ask`).
    pub kind: String,
    /// One short line in herd's own words, built only from herd's ids and names.
    pub title: String,
    /// What is asked: the question as the agent wrote it, or what approving does.
    pub ask: String,
    /// The answers the card takes: `approve`, `deny`, `reply`, `later`.
    pub options: Vec<String>,
    /// Where the board says more: `/#cmd/<id>` or `/#home`.
    pub link: String,
    /// When the card stops taking an answer (RFC 3339), or null.
    pub expires_at: Option<String>,
    /// The command an approval is about.
    pub command: Option<String>,
    /// The session the card is about, if any.
    pub session: Option<String>,
    /// The item the card is about, if any.
    pub item: Option<String>,
}

// --------------------------------------------------------------------- bridge

/// The version of the read-only bridge (cli.md section 6): `schema` on `board.get` and on
/// every notice. It goes up only when a field the bridge lists is renamed, removed or changes
/// meaning; new fields come without it.
pub const BRIDGE_SCHEMA: u32 = 1;

/// One notice as the bridge gives it (cli.md section 6): a line of `herd notices --jsonl`,
/// and what the program `[notices]` names gets on standard input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notice {
    /// [`BRIDGE_SCHEMA`].
    pub schema: u32,
    /// The event's id, `<machine>.<epoch>.<seq>`: the same notice always has the same id.
    pub id: String,
    /// The event's cursor, to pass to `herd notices --since`.
    pub cursor: String,
    /// When herd raised it (RFC 3339).
    pub at: String,
    /// The profile name.
    pub profile: String,
    /// What kind of notice: `breaker`, `supervisor`, `dispatch`, `digest`, … (an open set).
    pub kind: String,
    /// One line for a person. Agents and the forge wrote parts of some notices.
    pub text: String,
    /// The plan it is about, or null.
    pub plan: Option<String>,
    /// The item it is about, or null.
    pub item: Option<String>,
    /// The session it is about, or null.
    pub session: Option<String>,
}

impl Notice {
    /// The notice a `notice.raised` event carries; `None` for any other event.
    pub fn from_event(e: &WireEvent) -> Option<Notice> {
        if e.kind != "notice.raised" {
            return None;
        }
        let text = |k: &str| e.payload[k].as_str().unwrap_or_default().to_string();
        Some(Notice {
            schema: BRIDGE_SCHEMA,
            id: e.id.clone(),
            cursor: e.cursor.clone(),
            at: e.ts.clone(),
            profile: e.profile.clone(),
            kind: text("kind"),
            text: text("text"),
            plan: e.subject.plan.clone(),
            item: e.subject.item.clone(),
            session: e.subject.session.clone(),
        })
    }
}

/// `herd notices --json` (cli.md section 6): the notices after the cursor read, and the cursor
/// to read from next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticesResult {
    /// [`BRIDGE_SCHEMA`].
    pub schema: u32,
    /// The notices, oldest first.
    pub notices: Vec<Notice>,
    /// The cursor to pass as the next `--since`.
    pub next: String,
}

// --------------------------------------------------------------------- policy

/// `policy.show` params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyShowParams {
    /// Show the effective level and trace of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Subject item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Subject plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Subject session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `policy.show` result (wire.md section 7).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyShowResult {
    /// Whether herd is paused.
    pub paused: bool,
    /// Effective level per leveled kind.
    pub levels: BTreeMap<String, String>,
    /// Live grants.
    pub grants: Vec<Value>,
    /// Profile files waiting for acknowledgement.
    pub pending: Vec<PendingAck>,
    /// What an away window may raise, from the acknowledged `[away]`, and the live window's
    /// end: `{"kinds", "new_work", "max_hours", "until"}` (api 0 addition);
    /// absent without an acknowledged profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub away: Option<Value>,
    /// While paused: the reason the pause was given with, when it had one (additive).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// The lanes of the acknowledged `policy.toml`, in file order, each with its match, its
    /// tables, `max_hours` and its light now (`light`, with `grant` and `until` while it is
    /// switched). Left out while there is no lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanes: Option<Value>,
    /// The presets of the lanes' lights while there are lanes: `today`, and each preset of
    /// the acknowledged `[presets]`, each the light it gives every lane (additive). Left out
    /// while there is no lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presets: Option<Value>,
    /// How long each preset that says so lasts, by name: `{"until": "07:00"}` or
    /// `{"for": "8h"}` (additive). Left out while no preset has a length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_lengths: Option<Value>,
    /// The bar of the acknowledged `[grades]` while there are lanes: `runs`, `pass`,
    /// `false_positives`, `overrides`, `audit` and the `window` of runs graded (additive).
    /// Each lane in `lanes` then has its `grade`. Left out without `[grades]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grades: Option<Value>,
    /// What a hand back does with the acts herd parked, from the acknowledged `[hand_back]`:
    /// `{"parked": "cards"|"type"|"drop"}` (additive). Absent without an acknowledged
    /// profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hand_back: Option<Value>,
    /// With `kind`: the kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// With `kind`: its class.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// With `kind`: the effective level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// With `kind`: the `decide()` trace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<Value>,
}

/// A profile file waiting for acknowledgement.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingAck {
    /// Path relative to `profile/`.
    pub file: String,
    /// `sha256:<hex>` of the live file.
    pub content_hash: String,
    /// The open `ack` command, if any.
    pub command: Option<String>,
}

/// `contract.get` params: `session`, or `role` with optional `plan`, `item`, `harness`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractGetParams {
    /// A session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// A role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Plan id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Manifest id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

/// `contract.get` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContractGetResult {
    /// The role.
    pub role: String,
    /// The rendered contract.
    pub text: String,
    /// `sha256:<hex>` of the text.
    pub hash: String,
}

// --------------------------------------------------------------- session strips (board v2)

/// `sessions.timeline` params (api 0 addition, board v2): the sessions whose strips to read;
/// none means every `starting` and `live` one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsTimelineParams {
    /// Session ids, at most 200.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

/// One session's strip: the buckets (0 is the oldest) that hold a mark of each kind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimelineRow {
    /// The session id.
    pub session: String,
    /// The owner's replies typed into it and messages posted to it.
    pub owner: Vec<u32>,
    /// Buckets in which it was `working` at some moment.
    pub agent: Vec<u32>,
    /// herd's nudges and wakes typed into it.
    pub nudge: Vec<u32>,
}

/// `sessions.timeline` result (api 0 addition, board v2): the six hours before `until`, in
/// `buckets` buckets of `bucket_s` seconds; `until` is the end of the bucket that holds now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionsTimelineResult {
    /// The start of bucket 0.
    pub since: String,
    /// The end of the last bucket.
    pub until: String,
    /// Seconds per bucket.
    pub bucket_s: u32,
    /// How many buckets.
    pub buckets: u32,
    /// One strip per session asked for (or per starting and live session).
    pub sessions: Vec<TimelineRow>,
}

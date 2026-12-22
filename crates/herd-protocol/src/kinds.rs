//! Typed params of the command kinds the walking skeleton runs (wire.md section 8, cli.md),
//! shared by the CLI, herdd and herd-exec so each kind has one definition.
//!
//! Every struct refuses unknown keys. `from_map` decodes and validates: a key that is
//! unknown, missing, of the wrong type or holding a value that fails validation is
//! `bad_request` with `detail.param` naming the key. `to_map` writes the canonical params
//! (absent optionals and false booleans left out).

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::envelope::{ErrorBody, ErrorCode};
use crate::ids;
use crate::values::{
    CommandKind, DoneRule, EvidenceResult, ItemState, Milestone, MoveSplit, PermMode,
    ResizeDirection, Role, SourceKind, Verdict,
};

fn is_false(b: &bool) -> bool {
    !*b
}

/// The kinds the walking skeleton runs; any other known kind is `unsupported`.
pub const SKELETON_KINDS: &[CommandKind] = &[
    CommandKind::PlanRegister,
    CommandKind::PlanImport,
    CommandKind::ItemCreate,
    CommandKind::ItemSet,
    CommandKind::ItemMilestone,
    CommandKind::ItemReport,
    CommandKind::ItemVerdict,
    CommandKind::ItemClose,
    CommandKind::SessionFinish,
    CommandKind::FactsRefresh,
    CommandKind::SessionStart,
    CommandKind::DispatchNext,
    CommandKind::PrSessionStart,
    CommandKind::PrMerge,
    CommandKind::ReviewStart,
    CommandKind::SessionClose,
    CommandKind::CloseDone,
    CommandKind::WorktreeRemove,
    CommandKind::MessagePost,
    CommandKind::PaneFocus,
    CommandKind::PaneMove,
    CommandKind::PaneSwap,
    CommandKind::PaneResize,
    CommandKind::PaneReply,
    CommandKind::SessionWake,
    CommandKind::NudgeContinue,
    CommandKind::NudgeReport,
    CommandKind::NudgeCi,
    CommandKind::NudgeConflict,
    CommandKind::NudgeComments,
    CommandKind::SessionRestart,
    CommandKind::PolicyPause,
    CommandKind::PolicyResume,
    CommandKind::Ack,
    CommandKind::GrantCreate,
    CommandKind::GrantRevoke,
    CommandKind::RuleExec,
    CommandKind::LitForce,
    CommandKind::LitClear,
    CommandKind::LaneSwitch,
    CommandKind::LaneSkip,
    CommandKind::SessionTakeOver,
    CommandKind::SessionHandBack,
    CommandKind::SessionGuard,
    CommandKind::SessionAdopt,
    CommandKind::SupervisorMode,
];

/// One kind's params.
pub trait KindParams: Serialize + DeserializeOwned + Sized {
    /// The kind these params belong to.
    const KIND: CommandKind;

    /// Checks of values that serde cannot express (id forms, values that reach an argv or a
    /// template, keys that go together).
    fn validate(&self) -> Result<(), ErrorBody>;

    /// The params as a JSON object.
    fn to_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }

    /// Decodes and validates params.
    fn from_map(map: Map<String, Value>) -> Result<Self, ErrorBody> {
        let v: Self = decode(Self::KIND, map)?;
        v.validate()?;
        Ok(v)
    }
}

/// Validates the params of a kind without keeping them: `bad_request` naming the key, or
/// `unsupported` for a kind outside [`SKELETON_KINDS`].
pub fn check_params(kind: CommandKind, params: &Map<String, Value>) -> Result<(), ErrorBody> {
    let p = params.clone();
    match kind {
        CommandKind::PlanRegister => PlanRegister::from_map(p).map(drop),
        CommandKind::PlanImport => PlanImport::from_map(p).map(drop),
        CommandKind::ItemCreate => ItemCreate::from_map(p).map(drop),
        CommandKind::ItemSet => ItemSet::from_map(p).map(drop),
        CommandKind::ItemMilestone => ItemMilestone::from_map(p).map(drop),
        CommandKind::ItemReport => ItemReport::from_map(p).map(drop),
        CommandKind::ItemVerdict => ItemVerdict::from_map(p).map(drop),
        CommandKind::ItemClose => ItemClose::from_map(p).map(drop),
        CommandKind::SessionFinish => SessionFinish::from_map(p).map(drop),
        CommandKind::FactsRefresh => FactsRefresh::from_map(p).map(drop),
        CommandKind::SessionStart => SessionStart::from_map(p).map(drop),
        CommandKind::SessionClose => SessionClose::from_map(p).map(drop),
        CommandKind::CloseDone => CloseDone::from_map(p).map(drop),
        CommandKind::WorktreeRemove => WorktreeRemove::from_map(p).map(drop),
        CommandKind::PolicyPause => PolicyPause::from_map(p).map(drop),
        CommandKind::PolicyResume => PolicyResume::from_map(p).map(drop),
        CommandKind::Ack => Ack::from_map(p).map(drop),
        CommandKind::GrantCreate => GrantCreate::from_map(p).map(drop),
        CommandKind::GrantRevoke => GrantRevoke::from_map(p).map(drop),
        CommandKind::LitForce => LitForce::from_map(p).map(drop),
        CommandKind::LitClear => LitClear::from_map(p).map(drop),
        CommandKind::LaneSwitch => LaneSwitch::from_map(p).map(drop),
        CommandKind::LaneSkip => LaneSkip::from_map(p).map(drop),
        CommandKind::SessionTakeOver => SessionTakeOver::from_map(p).map(drop),
        CommandKind::SessionHandBack => SessionHandBack::from_map(p).map(drop),
        CommandKind::SessionGuard => SessionGuard::from_map(p).map(drop),
        CommandKind::SessionAdopt => SessionAdopt::from_map(p).map(drop),
        CommandKind::SupervisorMode => SupervisorSwitch::from_map(p).map(drop),
        CommandKind::RuleExec => RuleExec::from_map(p).map(drop),
        CommandKind::MessagePost => MessagePost::from_map(p).map(drop),
        CommandKind::PaneFocus => PaneFocus::from_map(p).map(drop),
        CommandKind::PaneMove => PaneMove::from_map(p).map(drop),
        CommandKind::PaneSwap => PaneSwap::from_map(p).map(drop),
        CommandKind::PaneResize => PaneResize::from_map(p).map(drop),
        CommandKind::PaneReply => PaneReply::from_map(p).map(drop),
        CommandKind::SessionWake => SessionWake::from_map(p).map(drop),
        CommandKind::SessionRestart => SessionRestart::from_map(p).map(drop),
        k @ (CommandKind::NudgeContinue
        | CommandKind::NudgeReport
        | CommandKind::NudgeCi
        | CommandKind::NudgeConflict
        | CommandKind::NudgeComments) => Nudge::from_map_of(k, p).map(drop),
        CommandKind::PrSessionStart => PrSessionStart::from_map(p).map(drop),
        CommandKind::DispatchNext => DispatchNext::from_map(p).map(drop),
        CommandKind::PrMerge => PrMerge::from_map(p).map(drop),
        CommandKind::ReviewStart => ReviewStart::from_map(p).map(drop),
        other => Err(unsupported(other)),
    }
}

/// The key named in serde's "unknown field `x`" and "missing field `x`" messages.
fn key_in_message(msg: &str) -> Option<String> {
    for marker in ["unknown field `", "missing field `", "duplicate field `"] {
        if let Some(rest) = msg.split(marker).nth(1) {
            if let Some(key) = rest.split('`').next() {
                return Some(key.to_string());
            }
        }
    }
    None
}

fn decode<T: DeserializeOwned>(kind: CommandKind, map: Map<String, Value>) -> Result<T, ErrorBody> {
    match serde_json::from_value::<T>(Value::Object(map.clone())) {
        Ok(v) => Ok(v),
        Err(e) => {
            let msg = e.to_string();
            // A type error does not name its key: find the first key whose removal changes
            // the error.
            let param = key_in_message(&msg).or_else(|| {
                map.keys()
                    .find(|k| {
                        let mut without = map.clone();
                        without.remove(*k);
                        match serde_json::from_value::<T>(Value::Object(without)) {
                            Ok(_) => true,
                            Err(e2) => e2.to_string() != msg,
                        }
                    })
                    .cloned()
            });
            let mut err = ErrorBody::new(ErrorCode::BadRequest, format!("{kind}: {msg}"));
            if let Some(p) = param {
                err = err.detail("param", p);
            }
            Err(err)
        }
    }
}

fn bad(kind: CommandKind, param: &str, why: impl std::fmt::Display) -> ErrorBody {
    ErrorBody::bad_param(param, format!("{kind}: {param}: {why}"))
}

fn check(
    kind: CommandKind,
    param: &str,
    value: Option<&str>,
    f: impl Fn(&str) -> Result<(), crate::values::ParseError>,
) -> Result<(), ErrorBody> {
    match value {
        Some(v) => f(v).map_err(|e| bad(kind, param, e)),
        None => Ok(()),
    }
}

/// One line of text without control characters, at most `max` bytes.
fn line(max: usize) -> impl Fn(&str) -> Result<(), crate::values::ParseError> {
    move |s: &str| {
        if s.len() <= max && !s.chars().any(char::is_control) {
            Ok(())
        } else {
            Err(crate::values::ParseError::new("single line of text", s))
        }
    }
}

/// Text of at most `max` bytes whose only control characters are newline and tab (a verdict's
/// note; it may be blank, unlike a message's [`text`]).
fn note_text(max: usize) -> impl Fn(&str) -> Result<(), crate::values::ParseError> {
    move |s: &str| {
        if s.len() <= max && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            Ok(())
        } else {
            Err(crate::values::ParseError::new("text", s))
        }
    }
}

fn non_empty(kind: CommandKind, param: &str, s: &str) -> Result<(), ErrorBody> {
    if s.trim().is_empty() {
        Err(bad(kind, param, "must not be empty"))
    } else {
        Ok(())
    }
}

/// An item key or a full item id.
fn item_ref(s: &str) -> Result<(), crate::values::ParseError> {
    if s.contains('/') {
        ids::item_id(s).map(drop)
    } else {
        ids::item_key(s)
    }
}

/// A commit SHA: 4 to 64 hex characters.
fn sha(s: &str) -> Result<(), crate::values::ParseError> {
    if (4..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(crate::values::ParseError::new("commit", s))
    }
}

/// A harness's own session id as herd passes it on (`uuid` or `safe` form).
pub fn harness_session(s: &str) -> Result<(), crate::values::ParseError> {
    if (1..=128).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(crate::values::ParseError::new("harness session id", s))
    }
}

/// A path relative to the profile's `templates/`, without `..`.
fn template_path(s: &str) -> Result<(), crate::values::ParseError> {
    let ok = !s.is_empty()
        && s.len() <= 200
        && !s.starts_with('/')
        && !s.split('/').any(|p| p.is_empty() || p == "." || p == "..")
        && !s.chars().any(|c| c.is_control() || c == '\\' || c == '"');
    if ok {
        Ok(())
    } else {
        Err(crate::values::ParseError::new("template path", s))
    }
}

/// An absolute path without `"`, `\`, control characters or `..` (harness.md section 2).
fn abs_path(s: &str) -> Result<(), crate::values::ParseError> {
    let ok = s.starts_with('/')
        && s.len() <= 1024
        && !s.split('/').any(|p| p == "..")
        && !s.chars().any(|c| c.is_control() || c == '\\' || c == '"');
    if ok {
        Ok(())
    } else {
        Err(crate::values::ParseError::new("absolute path", s))
    }
}

/// A profile file path relative to `profile/`, without `..`.
fn profile_file(s: &str) -> Result<(), crate::values::ParseError> {
    template_path(s).map_err(|_| crate::values::ParseError::new("profile file", s))
}

/// `sha256:` + 64 lowercase hex characters.
fn content_hash(s: &str) -> Result<(), crate::values::ParseError> {
    match s.strip_prefix("sha256:") {
        Some(h) if h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => {
            Ok(())
        }
        _ => Err(crate::values::ParseError::new("content hash", s)),
    }
}

macro_rules! inherent {
    ($t:ty) => {
        impl $t {
            /// The params as a JSON object (see [`KindParams::to_map`]).
            pub fn to_map(&self) -> Map<String, Value> {
                <$t as KindParams>::to_map(self)
            }

            /// Decodes and validates params (see [`KindParams::from_map`]).
            pub fn from_map(map: Map<String, Value>) -> Result<$t, ErrorBody> {
                <$t as KindParams>::from_map(map)
            }
        }
    };
}

// -------------------------------------------------------------------- records

/// `plan.register`: `plan`; optional `title`, `create`, `name`, `harness_session`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRegister {
    /// Plan id.
    pub plan: String,
    /// Plan title, used when the plan is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Create the plan when it does not exist.
    #[serde(default, skip_serializing_if = "is_false")]
    pub create: bool,
    /// The planner's name (v1 `--name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The planner's harness session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
}

impl KindParams for PlanRegister {
    const KIND: CommandKind = CommandKind::PlanRegister;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "plan", Some(&self.plan), ids::plan_id)?;
        check(k, "title", self.title.as_deref(), line(200))?;
        check(k, "name", self.name.as_deref(), line(64))?;
        check(
            k,
            "harness_session",
            self.harness_session.as_deref(),
            harness_session,
        )
    }
}
inherent!(PlanRegister);

/// The plan of a `plan.import` (data.md section 10): `id`, `title`, `source_kind`,
/// `source_ref`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportPlan {
    /// Plan id: the hub's `slug`, else a slug made from the folder name.
    pub id: String,
    /// The plan folder's name.
    pub title: String,
    /// `markdown_dir` for a v1 plan folder.
    pub source_kind: SourceKind,
    /// The plan folder's absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
}

/// One item of a `plan.import`: a v1 `prs:` entry mapped by data.md section 10. Every
/// imported item has `done_rule = 'pr_merged'`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportItem {
    /// Item key (the v1 `id`, with characters outside the key pattern made `-`).
    pub key: String,
    /// The note's `title`, else its file name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The state the item arrives in.
    pub state: ItemState,
    /// For a `blocked` item: the state it returns to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_from: Option<ItemState>,
    /// `owner/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// Branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The PR number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    /// The note's absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_path: Option<String>,
    /// v1 `started` (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// v1 `updated` (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// `items.extra`: v1 leftovers (`v1_id`, `v1_pr`, `v1_status`, `v1_review`,
    /// `depends_on_text`, any other entry key).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

/// One session of a `plan.import`: the hub's planner, or an entry's worker. It arrives as a
/// `lost` row of harness `claude` (data.md section 10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportSession {
    /// `planner` or `worker`.
    pub role: Role,
    /// A worker's item key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The v1 agent name (`planner`, `prs[].worker`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The harness session id (`planner_session`, `prs[].session`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
}

/// One report of a `plan.import`: a `## Worker report: PR <id> (<date>)` section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportReport {
    /// The item key the report belongs to.
    pub item: String,
    /// The section's text.
    pub body: String,
    /// When it was written (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// `plan.import`: `plan`, `items[]`, `sessions[]`, `reports[]`; optional `unmapped[]` (what
/// the importer read and could not map, listed in the result and in `plan.imported`) and
/// `overwrite` (owner-confirmed). One plan may come in several commands, each under the
/// line limit (data.md section 10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanImport {
    /// The plan.
    pub plan: ImportPlan,
    /// The items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ImportItem>,
    /// The planner and the workers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<ImportSession>,
    /// The worker reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<ImportReport>,
    /// What could not be mapped, one line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
    /// Replace the mapped columns of items that exist (owner-confirmed).
    #[serde(default, skip_serializing_if = "is_false")]
    pub overwrite: bool,
}

/// The longest import report body: 512 KiB.
pub const IMPORT_REPORT_MAX: usize = 512 * 1024;

fn rfc3339(s: &str) -> Result<(), crate::values::ParseError> {
    crate::time::parse_ms(s).map(drop)
}

impl KindParams for PlanImport {
    const KIND: CommandKind = CommandKind::PlanImport;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "plan.id", Some(&self.plan.id), ids::plan_id)?;
        check(k, "plan.title", Some(&self.plan.title), line(200))?;
        check(
            k,
            "plan.source_ref",
            self.plan.source_ref.as_deref(),
            abs_path,
        )?;
        let mut keys = std::collections::BTreeSet::new();
        for i in &self.items {
            check(k, "items.key", Some(&i.key), ids::item_key)?;
            if !keys.insert(i.key.as_str()) {
                return Err(bad(k, "items.key", format!("{} is listed twice", i.key)));
            }
            check(k, "items.title", Some(&i.title), line(200))?;
            match (i.state, i.blocked_from) {
                (ItemState::Blocked, Some(ItemState::Running | ItemState::Draft)) => {}
                (ItemState::Blocked, _) => {
                    return Err(bad(k, "items.blocked_from", "running or draft"))
                }
                (_, Some(_)) => {
                    return Err(bad(k, "items.blocked_from", "only for a blocked item"))
                }
                (_, None) => {}
            }
            check(k, "items.repo", i.repo.as_deref(), ids::repo)?;
            check(k, "items.ticket", i.ticket.as_deref(), line(200))?;
            check(k, "items.branch", i.branch.as_deref(), ids::branch)?;
            if i.pr_number.is_some_and(|n| n <= 0) {
                return Err(bad(k, "items.pr_number", "a PR number"));
            }
            check(k, "items.note_path", i.note_path.as_deref(), abs_path)?;
            check(k, "items.started_at", i.started_at.as_deref(), rfc3339)?;
            check(k, "items.updated_at", i.updated_at.as_deref(), rfc3339)?;
        }
        let mut planners = 0;
        for s in &self.sessions {
            match (s.role, &s.item) {
                (Role::Planner, None) => planners += 1,
                (Role::Planner, Some(_)) => {
                    return Err(bad(k, "sessions.item", "a planner has no item"))
                }
                (Role::Worker, Some(key)) => check(k, "sessions.item", Some(key), ids::item_key)?,
                (Role::Worker, None) => {
                    return Err(bad(k, "sessions.item", "a worker needs its item key"))
                }
                (other, _) => {
                    return Err(bad(
                        k,
                        "sessions.role",
                        format!("{other}: only planner and worker are imported"),
                    ))
                }
            }
            if s.name.is_none() && s.harness_session.is_none() {
                return Err(bad(
                    k,
                    "sessions",
                    "a session needs a name or a harness session",
                ));
            }
            check(k, "sessions.name", s.name.as_deref(), ids::agent_name)?;
            check(
                k,
                "sessions.harness_session",
                s.harness_session.as_deref(),
                harness_session,
            )?;
        }
        if planners > 1 {
            return Err(bad(k, "sessions", "at most one planner"));
        }
        for r in &self.reports {
            check(k, "reports.item", Some(&r.item), ids::item_key)?;
            non_empty(k, "reports.body", &r.body)?;
            check(
                k,
                "reports.body",
                Some(&r.body),
                note_text(IMPORT_REPORT_MAX),
            )?;
            check(k, "reports.created_at", r.created_at.as_deref(), rfc3339)?;
        }
        for u in &self.unmapped {
            check(k, "unmapped", Some(u), line(4096))?;
        }
        Ok(())
    }
}
inherent!(PlanImport);

/// `item.create`: `plan`, `key`; optional `title`, `kind` or `done_rule`, `repo`,
/// `depends_on`, `note_path`, `harness`, `perm`, `model`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemCreate {
    /// Plan id.
    pub plan: String,
    /// Item key.
    pub key: String,
    /// Title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Input name for a done rule: `pr`, `direct`, `research`, `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The done rule itself (instead of `kind`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_rule: Option<DoneRule>,
    /// `owner/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Keys or item ids this item depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// The note's path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_path: Option<String>,
    /// Harness wish for dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Permission mode wish for dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<PermMode>,
    /// Model wish for dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl ItemCreate {
    /// The done rule from `done_rule` or `kind`; None when neither is given.
    pub fn resolved_done_rule(&self) -> Option<DoneRule> {
        self.done_rule.or_else(|| {
            self.kind
                .as_deref()
                .and_then(|k| DoneRule::from_input_kind(k).ok())
        })
    }

    /// `<plan>/<key>`.
    pub fn item_id(&self) -> String {
        format!("{}/{}", self.plan, self.key)
    }
}

impl KindParams for ItemCreate {
    const KIND: CommandKind = CommandKind::ItemCreate;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "plan", Some(&self.plan), ids::plan_id)?;
        check(k, "key", Some(&self.key), ids::item_key)?;
        check(k, "title", self.title.as_deref(), line(200))?;
        check(k, "kind", self.kind.as_deref(), |s| {
            DoneRule::from_input_kind(s).map(drop)
        })?;
        if self.kind.is_some() && self.done_rule.is_some() {
            return Err(bad(k, "done_rule", "give kind or done_rule, not both"));
        }
        check(k, "repo", self.repo.as_deref(), ids::repo)?;
        for d in &self.depends_on {
            check(k, "depends_on", Some(d), item_ref)?;
        }
        check(k, "note_path", self.note_path.as_deref(), abs_path)?;
        check(k, "harness", self.harness.as_deref(), ids::harness_id)?;
        check(k, "model", self.model.as_deref(), ids::model)
    }
}
inherent!(ItemCreate);

/// `item.set`: `item` (or `note` + `key`), `set`; optional `deps_add`, `deps_remove`,
/// `create`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemSet {
    /// `plan/key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// A note path (v1 addressing, with `key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// An entry key (v1 addressing, with `note`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Keys to set: `title`, `repo`, `ticket`, `branch`, `pr`, `commit`, `harness`, `perm`,
    /// `model`, or any other `[a-z_]+` key (stored in `extra`).
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    /// Dependencies to add.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps_add: Vec<String>,
    /// Dependencies to remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps_remove: Vec<String>,
    /// Make the item when the note lies under a plan source.
    #[serde(default, skip_serializing_if = "is_false")]
    pub create: bool,
}

impl KindParams for ItemSet {
    const KIND: CommandKind = CommandKind::ItemSet;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        match (&self.item, &self.note, &self.key) {
            (Some(item), None, None) => {
                check(k, "item", Some(item), |s| ids::item_id(s).map(drop))?
            }
            (None, Some(note), Some(key)) => {
                check(k, "note", Some(note), line(1024))?;
                check(k, "key", Some(key), ids::item_key)?;
            }
            (Some(_), _, _) => return Err(bad(k, "note", "give item, or note and key")),
            (None, _, _) => return Err(bad(k, "item", "give item, or note and key")),
        }
        for (key, value) in &self.set {
            let key_ok = !key.is_empty()
                && key.len() <= 64
                && key.bytes().all(|b| matches!(b, b'a'..=b'z' | b'_'));
            if !key_ok {
                return Err(bad(k, "set", format!("key {key:?} is not [a-z_]+")));
            }
            let param = format!("set.{key}");
            let r = match key.as_str() {
                "repo" => ids::repo(value),
                "branch" => ids::branch(value),
                "harness" => ids::harness_id(value),
                "perm" => PermMode::parse(value).map(drop),
                "model" => ids::model(value),
                "commit" => sha(value),
                _ => line(4096)(value),
            };
            r.map_err(|e| bad(k, &param, e))?;
        }
        for d in self.deps_add.iter().chain(&self.deps_remove) {
            check(k, "deps_add", Some(d), item_ref)?;
        }
        Ok(())
    }
}
inherent!(ItemSet);

/// `item.milestone`: `milestone`; optional `item` (default: the caller's item), `text`,
/// `commit`, `force` with `reason` (owner-confirmed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemMilestone {
    /// The milestone.
    pub milestone: Milestone,
    /// `plan/key`; absent: the caller's item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// What the worker says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The commit it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Skip the ready gate (owner-confirmed); needs `reason`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub force: bool,
    /// Why `force`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl KindParams for ItemMilestone {
    const KIND: CommandKind = CommandKind::ItemMilestone;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", self.item.as_deref(), |s| {
            ids::item_id(s).map(drop)
        })?;
        check(k, "commit", self.commit.as_deref(), sha)?;
        match (self.force, &self.reason) {
            (true, None) => Err(bad(k, "reason", "force needs a reason")),
            (false, Some(_)) => Err(bad(k, "reason", "reason goes with force")),
            (_, Some(r)) => non_empty(k, "reason", r),
            _ => Ok(()),
        }
    }
}
inherent!(ItemMilestone);

/// `item.report`: `body`; optional `item`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemReport {
    /// The report text.
    pub body: String,
    /// `plan/key`; absent: the caller's item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

impl KindParams for ItemReport {
    const KIND: CommandKind = CommandKind::ItemReport;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        non_empty(k, "body", &self.body)?;
        check(k, "item", self.item.as_deref(), |s| {
            ids::item_id(s).map(drop)
        })
    }
}
inherent!(ItemReport);

/// `item.verdict`: `item`, `verdict` (`merge`, `fix`), `sha`; optional `note`, `evidence`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemVerdict {
    /// `plan/key`.
    pub item: String,
    /// The verdict.
    pub verdict: Verdict,
    /// The head commit the verdict was given for.
    pub sha: String,
    /// What the reviewer says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The evidence table: one row per acceptance criterion. A session's `merge` counts as
    /// `fix` without a row for every criterion of the item's note (agents.md, "An
    /// independent review").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
}

/// One row of a verdict's evidence table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// The acceptance criterion: a "Done when" bullet of the item's note, as it is.
    pub criterion: String,
    /// What shows it: a test name, a command and its output, a file and line.
    pub proof: String,
    /// `pass` or `fail`.
    pub result: EvidenceResult,
}

/// The most rows an evidence table holds.
pub const EVIDENCE_MAX_ROWS: usize = 64;

impl KindParams for ItemVerdict {
    const KIND: CommandKind = CommandKind::ItemVerdict;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        check(k, "sha", Some(&self.sha), sha)?;
        check(k, "note", self.note.as_deref(), note_text(8192))?;
        if self.evidence.len() > EVIDENCE_MAX_ROWS {
            return Err(bad(
                k,
                "evidence",
                format!("at most {EVIDENCE_MAX_ROWS} rows"),
            ));
        }
        for row in &self.evidence {
            check(k, "evidence", Some(&row.criterion), line(1000))?;
            check(k, "evidence", Some(&row.proof), line(2000))?;
            non_empty(k, "evidence", &row.criterion)?;
            non_empty(k, "evidence", &row.proof)?;
        }
        Ok(())
    }
}
inherent!(ItemVerdict);

/// The fewest characters of the head a verdict's `sha` gives to count when it is not the
/// whole head.
pub const VERDICT_SHA_MIN_PREFIX: usize = 7;

/// Does a verdict given for `sha` count, while the facts hold `head`?
///
/// Both are compared in lower case. It counts when `sha` is the head, or when it is a
/// prefix of the head of at least [`VERDICT_SHA_MIN_PREFIX`] hex characters: the facts hold
/// one head, so such a prefix names it alone. No head, or a `sha` that is no hex, never
/// counts.
pub fn verdict_counts(sha: &str, head: Option<&str>) -> bool {
    let Some(head) = head.filter(|h| !h.is_empty()) else {
        return false;
    };
    if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let (sha, head) = (sha.to_ascii_lowercase(), head.to_ascii_lowercase());
    sha == head || (sha.len() >= VERDICT_SHA_MIN_PREFIX && head.starts_with(&sha))
}

/// `item.close` (a record; data.md section 4): the owner closes an item herd will never
/// finish. `item`; optional `reason`, one line, which becomes the `why` of its `item.state`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemClose {
    /// `plan/key`.
    pub item: String,
    /// Why, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl KindParams for ItemClose {
    const KIND: CommandKind = CommandKind::ItemClose;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        if let Some(r) = &self.reason {
            non_empty(k, "reason", r)?;
        }
        check(k, "reason", self.reason.as_deref(), line(200))
    }
}
inherent!(ItemClose);

/// `session.finish`: optional `text`, `body` (stored as a report of the session).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionFinish {
    /// One line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A report body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl KindParams for SessionFinish {
    const KIND: CommandKind = CommandKind::SessionFinish;
    fn validate(&self) -> Result<(), ErrorBody> {
        Ok(())
    }
}
inherent!(SessionFinish);

/// `facts.refresh`: exactly one of `plan` or `item`. Asks the sources to read the subject's
/// facts again, at most once per subject per `watch.facts_max_age_s`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactsRefresh {
    /// Every item of this plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// This item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

impl KindParams for FactsRefresh {
    const KIND: CommandKind = CommandKind::FactsRefresh;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "plan", self.plan.as_deref(), ids::plan_id)?;
        check(k, "item", self.item.as_deref(), |s| {
            ids::item_id(s).map(drop)
        })?;
        match (&self.plan, &self.item) {
            (Some(_), None) | (None, Some(_)) => Ok(()),
            _ => Err(bad(k, "plan", "give exactly one of plan and item")),
        }
    }
}
inherent!(FactsRefresh);

// ----------------------------------------------------------------------- acts

/// `session.start`: `role`; optional `plan`, `item`, `harness`, `perm`, `model`, `resume`,
/// `repo`, `workspace`, `focus`, `force`; for role `routine` also `prompt` and `cwd`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStart {
    /// The role.
    pub role: Role,
    /// Plan id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Manifest id; absent: the role's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Permission mode; absent: what the role allows for the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<PermMode>,
    /// Model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A harness session id to resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    /// `owner/name`, stored on the item if empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// herdr workspace label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Focus the new pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
    /// Skip the duplicate-work checks only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub force: bool,
    /// Role `routine`: a profile prompt template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Role `routine`: the start directory, under a `[paths]` root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

impl KindParams for SessionStart {
    const KIND: CommandKind = CommandKind::SessionStart;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "plan", self.plan.as_deref(), ids::plan_id)?;
        check(k, "item", self.item.as_deref(), |s| {
            ids::item_id(s).map(drop)
        })?;
        if let (Some(plan), Some(item)) = (&self.plan, &self.item) {
            if item.split('/').next() != Some(plan.as_str()) {
                return Err(bad(k, "item", format!("item {item} is not in plan {plan}")));
            }
        }
        check(k, "harness", self.harness.as_deref(), ids::harness_id)?;
        check(k, "model", self.model.as_deref(), ids::model)?;
        check(k, "resume", self.resume.as_deref(), harness_session)?;
        check(k, "repo", self.repo.as_deref(), ids::repo)?;
        check(k, "workspace", self.workspace.as_deref(), line(64))?;
        if self.role != Role::Routine {
            if self.prompt.is_some() {
                return Err(bad(k, "prompt", "only for role routine"));
            }
            if self.cwd.is_some() {
                return Err(bad(k, "cwd", "only for role routine"));
            }
        }
        check(k, "prompt", self.prompt.as_deref(), template_path)?;
        check(k, "cwd", self.cwd.as_deref(), abs_path)
    }
}
inherent!(SessionStart);

/// `session.close`: `session`; optional `force` (close the pane without the clean exit).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionClose {
    /// The session to close.
    pub session: String,
    /// Close the pane at once.
    #[serde(default, skip_serializing_if = "is_false")]
    pub force: bool,
}

impl KindParams for SessionClose {
    const KIND: CommandKind = CommandKind::SessionClose;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        non_empty(k, "session", &self.session)?;
        check(k, "session", Some(&self.session), line(64))
    }
}
inherent!(SessionClose);

/// `close.done`: `session`, a session that is safe to close (its item is done or closed);
/// herd closes it as `session.close` does without `force`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseDone {
    /// The session to close.
    pub session: String,
}

impl KindParams for CloseDone {
    const KIND: CommandKind = CommandKind::CloseDone;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        non_empty(k, "session", &self.session)?;
        check(k, "session", Some(&self.session), line(64))
    }
}
inherent!(CloseDone);

/// `worktree.remove`: `session`, an ended session whose worktree herd made; `wt rm` removes
/// the worktree and keeps the branch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRemove {
    /// The session whose worktree goes.
    pub session: String,
}

impl KindParams for WorktreeRemove {
    const KIND: CommandKind = CommandKind::WorktreeRemove;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        non_empty(k, "session", &self.session)?;
        check(k, "session", Some(&self.session), line(64))
    }
}
inherent!(WorktreeRemove);

// ---------------------------------------------------------- tighten and loosen

/// `policy.pause`: optional `reason`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyPause {
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl KindParams for PolicyPause {
    const KIND: CommandKind = CommandKind::PolicyPause;
    fn validate(&self) -> Result<(), ErrorBody> {
        check(Self::KIND, "reason", self.reason.as_deref(), line(500))
    }
}
inherent!(PolicyPause);

/// `supervisor.mode` (a loosening; wire.md section 8): sets the supervisor's mode. A mode
/// below the current one (`off` below `on_call` below `on_shift`) only tightens, so it runs at
/// once for every caller; a mode above it is the owner's own click, or waits for it. `until`
/// ends a switch up: at that time herd puts the supervisor back in the mode it had before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorSwitch {
    /// `off`, `on_call` or `on_shift`.
    pub mode: crate::values::SupervisorMode,
    /// When the switch ends, RFC 3339; none: it lasts until the next switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl KindParams for SupervisorSwitch {
    const KIND: CommandKind = CommandKind::SupervisorMode;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "until", self.until.as_deref(), rfc3339)?;
        if self.until.is_some() && self.mode == crate::values::SupervisorMode::Off {
            return Err(bad(
                k,
                "until",
                "off has no end: it lasts until the next switch",
            ));
        }
        Ok(())
    }
}
inherent!(SupervisorSwitch);

/// `policy.resume`: no params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyResume {}

impl KindParams for PolicyResume {
    const KIND: CommandKind = CommandKind::PolicyResume;
    fn validate(&self) -> Result<(), ErrorBody> {
        Ok(())
    }
}
inherent!(PolicyResume);

/// `grant.create` (a loosening, wire.md section 8). Two origins:
///
/// - `away`: optional `plan`, `repo` (the scope; both absent: everything), `kinds` (the act
///   kinds it raises), `level` (`click` or `auto`; absent: `auto`). herdd checks `kinds` and
///   `expires_at` against the acknowledged `[away]`.
/// - `lane`: the switch of a lane (profile.md section 3, "Lanes"): `lane` (its name) and
///   `light` (`dim` or `dark`), optional `kinds` (absent or empty: every kind of that light's
///   table) and `level` (the most it raises to). No `plan` or `repo`: the lane's match is the
///   scope. herdd checks `kinds` and `expires_at` against that lane's own table and
///   `max_hours`.
///
/// `expires_at` (RFC 3339) is required: a grant always ends.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantCreate {
    /// `away` or `lane`.
    pub origin: String,
    /// Only for this plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Only for this repository, `owner/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// With origin `lane`: the lane it switches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// With origin `lane`: `dim` or `dark`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<String>,
    /// The act kinds it raises.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// `click` or `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// When it ends, RFC 3339.
    pub expires_at: String,
}

impl GrantCreate {
    /// The kinds as parsed values (validated by `from_map`).
    pub fn parsed_kinds(&self) -> Vec<CommandKind> {
        self.kinds
            .iter()
            .filter_map(|k| CommandKind::parse(k).ok())
            .collect()
    }

    /// The level, `auto` when absent.
    pub fn parsed_level(&self) -> crate::values::Level {
        self.level
            .as_deref()
            .and_then(|l| crate::values::Level::parse(l).ok())
            .unwrap_or(crate::values::Level::Auto)
    }

    /// The origin (validated by `from_map`; `away` for anything else).
    pub fn parsed_origin(&self) -> crate::values::GrantOrigin {
        crate::values::GrantOrigin::parse(&self.origin).unwrap_or(crate::values::GrantOrigin::Away)
    }

    /// With origin `lane`: the lane and the light (validated by `from_map`).
    pub fn switch(&self) -> Option<(&str, crate::values::Light)> {
        match (&self.lane, &self.light) {
            (Some(lane), Some(light)) => crate::values::Light::parse(light)
                .ok()
                .map(|l| (lane.as_str(), l)),
            _ => None,
        }
    }
}

impl KindParams for GrantCreate {
    const KIND: CommandKind = CommandKind::GrantCreate;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        match self.origin.as_str() {
            "away" => {
                if self.lane.is_some() {
                    return Err(bad(k, "lane", "only with origin lane"));
                }
                if self.light.is_some() {
                    return Err(bad(k, "light", "only with origin lane"));
                }
                check(k, "plan", self.plan.as_deref(), ids::plan_id)?;
                check(k, "repo", self.repo.as_deref(), ids::repo)?;
                if self.kinds.is_empty() {
                    return Err(bad(k, "kinds", "name at least one act kind"));
                }
            }
            "lane" => {
                let Some(lane) = self.lane.as_deref() else {
                    return Err(bad(k, "lane", "name the lane"));
                };
                check(k, "lane", Some(lane), ids::lane_name)?;
                match self.light.as_deref() {
                    Some(l) if crate::values::Light::parse(l).is_ok() => {}
                    _ => return Err(bad(k, "light", "dim or dark")),
                }
                // The lane's match is the scope: a second one could only confuse.
                if self.plan.is_some() {
                    return Err(bad(k, "plan", "a lane grant takes its scope from the lane"));
                }
                if self.repo.is_some() {
                    return Err(bad(k, "repo", "a lane grant takes its scope from the lane"));
                }
            }
            _ => return Err(bad(k, "origin", "away or lane")),
        }
        for s in &self.kinds {
            match CommandKind::parse(s) {
                Ok(kind) if kind.class() == crate::values::CommandClass::Act => {}
                _ => return Err(bad(k, "kinds", format!("{s:?} is not an act kind"))),
            }
        }
        if let Some(l) = &self.level {
            if !matches!(l.as_str(), "click" | "auto") {
                return Err(bad(k, "level", "click or auto"));
            }
        }
        crate::time::parse_ms(&self.expires_at).map_err(|e| bad(k, "expires_at", e))?;
        Ok(())
    }
}
inherent!(GrantCreate);

/// `grant.revoke` (a tightening): `grant` (its id), or `origin` to revoke every live grant of
/// that origin (`away`: the away window; `lane`: every switch); exactly one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRevoke {
    /// The grant's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// Every live grant of this origin (`away` or `lane`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl KindParams for GrantRevoke {
    const KIND: CommandKind = CommandKind::GrantRevoke;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        match (&self.grant, &self.origin) {
            (Some(g), None) => check(k, "grant", Some(g), ids::command_id),
            (None, Some(o)) if crate::values::GrantOrigin::parse(o).is_ok() => Ok(()),
            (None, Some(_)) => Err(bad(k, "origin", "away or lane")),
            _ => Err(bad(k, "grant", "give grant or origin, exactly one")),
        }
    }
}
inherent!(GrantRevoke);

/// `lit.force` (a tightening; profile.md section 3, "Lanes"): `item` and `reason`. The
/// caller holds the item Lit: no lane grant applies to it while it has a hold. A caller has
/// one hold per item, so a second `lit.force` replaces the reason of its own first one and
/// no one else's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LitForce {
    /// The item, `plan/key`.
    pub item: String,
    /// Why, one line.
    pub reason: String,
}

impl KindParams for LitForce {
    const KIND: CommandKind = CommandKind::LitForce;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        non_empty(k, "reason", &self.reason)?;
        check(k, "reason", Some(&self.reason), line(200))
    }
}
inherent!(LitForce);

/// The most holds one `lit.clear` names.
pub const CLEAR_HOLDS_MAX: usize = 64;

/// `lit.clear` (a loosening): `item`; optional `holds`, the holds it lifts. Without `holds`
/// it lifts every hold the item has. A lane grant applies to the item again once it has no
/// hold left.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LitClear {
    /// The item, `plan/key`.
    pub item: String,
    /// The holds this clear lifts, at least one. It lifts these and no other, and only while
    /// each is there and reads as named. herdd writes every hold in full into a clear that
    /// waits for the owner, so an approval lifts exactly what the waiting command shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<Vec<HoldName>>,
}

impl KindParams for LitClear {
    const KIND: CommandKind = CommandKind::LitClear;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        let Some(holds) = &self.holds else {
            return Ok(());
        };
        if holds.is_empty() {
            return Err(bad(
                k,
                "holds",
                "name at least one hold, or leave holds out to lift all",
            ));
        }
        if holds.len() > CLEAR_HOLDS_MAX {
            return Err(bad(k, "holds", format!("at most {CLEAR_HOLDS_MAX} holds")));
        }
        for (n, h) in holds.iter().enumerate() {
            // Compared with what herd stored, which herd itself may have written: only the
            // id's shape is checked here.
            non_empty(k, "holds.id", &h.id)?;
            check(k, "holds.id", Some(&h.id), line(200))?;
            if holds[..n].iter().any(|x| x.id == h.id) {
                return Err(bad(k, "holds", format!("{} is named twice", h.id)));
            }
        }
        Ok(())
    }
}
inherent!(LitClear);

/// The most lanes one `lane.switch` sets.
pub const SWITCH_LANES_MAX: usize = 64;

/// `lane.switch` (a loosening; wire.md section 8): sets the light of each lane it names.
/// `lights` maps a lane's name to `lit`, `dim` or `dark`. Each lane it names loses its live
/// switches, and a `dim` or `dark` one gets a new switch of every kind of that light's table,
/// ending at `expires_at` or at the lane's `max_hours`, whichever comes first. `expires_at`
/// is required while a light is `dim` or `dark`, unless `preset` names a preset whose length
/// herdd reads from `policy.toml`, and refused when every light is `lit`. `starts_at` is a
/// later start: the lights wait until then, and herdd sets them at that time. `preset` says
/// the lights are one of the presets (profile.md section 3, "Presets"); herdd checks that
/// they are what that preset gives every lane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneSwitch {
    /// Lane name to its light.
    pub lights: BTreeMap<String, String>,
    /// When the lights are set, RFC 3339; none: now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<String>,
    /// When the switches it makes end, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// `today`, or the name of a preset of `[presets]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

impl LaneSwitch {
    /// Each lane and the light it is set to, by name (validated by `from_map`).
    pub fn parsed_lights(&self) -> Vec<(&str, crate::values::LaneLight)> {
        self.lights
            .iter()
            .filter_map(|(lane, l)| {
                crate::values::LaneLight::parse(l)
                    .ok()
                    .map(|l| (lane.as_str(), l))
            })
            .collect()
    }

    /// Whether it only turns lanes Lit: it ends switches and makes none, so it only tightens.
    pub fn only_lit(&self) -> bool {
        self.parsed_lights()
            .iter()
            .all(|(_, l)| *l == crate::values::LaneLight::Lit)
    }
}

impl KindParams for LaneSwitch {
    const KIND: CommandKind = CommandKind::LaneSwitch;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        if self.lights.is_empty() {
            return Err(bad(k, "lights", "name at least one lane"));
        }
        if self.lights.len() > SWITCH_LANES_MAX {
            return Err(bad(
                k,
                "lights",
                format!("at most {SWITCH_LANES_MAX} lanes"),
            ));
        }
        for (lane, light) in &self.lights {
            check(k, "lights", Some(lane), ids::lane_name)?;
            if crate::values::LaneLight::parse(light).is_err() {
                return Err(bad(
                    k,
                    "lights",
                    format!("lane {lane}: {light:?} is not lit, dim or dark"),
                ));
            }
        }
        if let Some(p) = &self.preset {
            check(k, "preset", Some(p), ids::lane_name)?;
        }
        let lit = self.only_lit();
        let ends = match (&self.expires_at, lit) {
            (Some(_), true) => {
                return Err(bad(
                    k,
                    "expires_at",
                    "only with a lane set to dim or dark: lit ends a switch, it makes none",
                ))
            }
            (None, false) if self.preset.is_none() => {
                return Err(bad(
                    k,
                    "expires_at",
                    "a lane set to dim or dark needs an end: a switch always ends",
                ))
            }
            (Some(t), false) => {
                Some(crate::time::parse_ms(t).map_err(|e| bad(k, "expires_at", e))?)
            }
            (None, _) => None,
        };
        let Some(t) = &self.starts_at else {
            return Ok(());
        };
        if lit {
            return Err(bad(
                k,
                "starts_at",
                "only with a lane set to dim or dark: lit applies at once",
            ));
        }
        let starts = crate::time::parse_ms(t).map_err(|e| bad(k, "starts_at", e))?;
        if ends.is_some_and(|e| e <= starts) {
            return Err(bad(k, "expires_at", "a switch must end after it starts"));
        }
        Ok(())
    }
}
inherent!(LaneSwitch);

/// `lane.skip` (a tightening; wire.md section 8): the next opening of a lane's schedule
/// doesn't happen (profile.md section 3, "Schedules").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneSkip {
    /// The lane whose next opening to skip.
    pub lane: String,
}

impl KindParams for LaneSkip {
    const KIND: CommandKind = CommandKind::LaneSkip;
    fn validate(&self) -> Result<(), ErrorBody> {
        check(Self::KIND, "lane", Some(&self.lane), ids::lane_name)
    }
}
inherent!(LaneSkip);

/// `session.take_over` (a tightening; wire.md section 8, "Take over and hand back"): the
/// owner holds the session. herd types nothing into it and parks every act on it that is not
/// the owner's own, until `session.hand_back`. `reason` is one line for the board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTakeOver {
    /// The session to hold.
    pub session: String,
    /// Why, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl KindParams for SessionTakeOver {
    const KIND: CommandKind = CommandKind::SessionTakeOver;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        session_ref(k, &self.session)?;
        if let Some(r) = &self.reason {
            non_empty(k, "reason", r)?;
        }
        check(k, "reason", self.reason.as_deref(), line(200))
    }
}
inherent!(SessionTakeOver);

/// `session.hand_back` (a loosening): ends the owner's hold of a session. The session goes
/// back to the guard mode it had before it was taken over, and what herd parked meanwhile is
/// dropped, never replayed. `note`, the owner's own words, is typed into the session as its
/// next message (a `pane.reply`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHandBack {
    /// The held session.
    pub session: String,
    /// What the session reads next, at most 4 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl KindParams for SessionHandBack {
    const KIND: CommandKind = CommandKind::SessionHandBack;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        session_ref(k, &self.session)?;
        check(k, "note", self.note.as_deref(), text(REPLY_MAX))
    }
}
inherent!(SessionHandBack);

/// `session.guard` (a loosening, except to `guarded`): sets the guard mode of a session that
/// is not held, `free` or `guarded`. Setting `guarded` only tightens, so it runs at once for
/// every caller that may send it; `held` is what `session.take_over` sets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGuard {
    /// The session.
    pub session: String,
    /// `free` or `guarded`.
    pub mode: String,
}

impl SessionGuard {
    /// The mode it sets (validated by `from_map`).
    pub fn parsed_mode(&self) -> crate::values::GuardMode {
        crate::values::GuardMode::parse(&self.mode).unwrap_or(crate::values::GuardMode::Guarded)
    }
}

impl KindParams for SessionGuard {
    const KIND: CommandKind = CommandKind::SessionGuard;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        session_ref(k, &self.session)?;
        match crate::values::GuardMode::parse(&self.mode) {
            Ok(crate::values::GuardMode::Free | crate::values::GuardMode::Guarded) => Ok(()),
            Ok(crate::values::GuardMode::Held) => Err(bad(
                k,
                "mode",
                "free or guarded: a session is held by session.take_over",
            )),
            Err(_) => Err(bad(k, "mode", "free or guarded")),
        }
    }
}
inherent!(SessionGuard);

/// `session.adopt` (a loosening; wire.md section 8, "session.adopt"): herd takes an agent it
/// did not start as its own, in place, with a role. `session` names the row herd keeps for the
/// agent, or `pane` the herdr pane it runs in: exactly one. `role` is `planner` (with `plan`),
/// `worker` (with `item`) or `desk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAdopt {
    /// The session id of the row herd keeps for the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The herdr pane the agent runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// `planner`, `worker` or `desk`.
    pub role: Role,
    /// The plan it plans; planner only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The item it works on, `plan/key`; worker only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

impl KindParams for SessionAdopt {
    const KIND: CommandKind = CommandKind::SessionAdopt;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        match (&self.session, &self.pane) {
            (Some(s), None) => check(k, "session", Some(s), ids::session_id)?,
            (None, Some(p)) => herdr_id(k, "pane", p)?,
            (Some(_), Some(_)) => return Err(bad(k, "pane", "give session or pane, not both")),
            (None, None) => return Err(bad(k, "session", "give session or pane")),
        }
        match self.role {
            Role::Planner | Role::Worker | Role::Desk => {}
            _ => return Err(bad(k, "role", "planner, worker or desk")),
        }
        match (self.role, &self.plan) {
            (Role::Planner, None) => return Err(bad(k, "plan", "a planner needs its plan")),
            (Role::Planner, Some(p)) => check(k, "plan", Some(p), ids::plan_id)?,
            (_, Some(_)) => return Err(bad(k, "plan", "only a planner names a plan")),
            (_, None) => {}
        }
        match (self.role, &self.item) {
            (Role::Worker, None) => return Err(bad(k, "item", "a worker needs its item")),
            (Role::Worker, Some(i)) => check(k, "item", Some(i), |v| ids::item_id(v).map(drop))?,
            (_, Some(_)) => return Err(bad(k, "item", "only a worker names an item")),
            (_, None) => {}
        }
        Ok(())
    }
}
inherent!(SessionAdopt);

/// One hold a `lit.clear` names: its `id`, and what the caller read of it. Each of `source`,
/// `reason`, `by` and `at` that is given must be what the hold says now, or the clear is
/// refused (`precondition`, reason `changed`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HoldName {
    /// The hold's id ([`crate::types::Hold`]).
    pub id: String,
    /// What made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Its reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<crate::types::WireActor>,
    /// When it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl HoldName {
    /// Whether `hold` is the one this names, and reads as named.
    pub fn reads_as(&self, hold: &crate::types::Hold) -> bool {
        fn same<T: PartialEq>(named: &Option<T>, now: &T) -> bool {
            named.as_ref().is_none_or(|n| n == now)
        }
        self.id == hold.id
            && same(&self.source, &hold.source)
            && same(&self.reason, &hold.reason)
            && same(&self.by, &hold.by)
            && same(&self.at, &hold.at)
    }
}

impl From<crate::types::Hold> for HoldName {
    /// Names a hold in full, as a clear that waits does.
    fn from(h: crate::types::Hold) -> HoldName {
        HoldName {
            id: h.id,
            source: Some(h.source),
            reason: Some(h.reason),
            by: Some(h.by),
            at: Some(h.at),
        }
    }
}

/// `rule.exec`: `rule` (the id of an `argv` rule of the acknowledged `rules.toml`); optional
/// `event` (the id of the event that fired it, `<machine>.<epoch>.<seq>` as on the wire) and
/// `period` (the period of a schedule that fired it, RFC 3339).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleExec {
    /// The rule id.
    pub rule: String,
    /// The event that fired it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// The schedule period that fired it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

impl KindParams for RuleExec {
    const KIND: CommandKind = CommandKind::RuleExec;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        let id_ok = !self.rule.is_empty()
            && self.rule.len() <= 64
            && self
                .rule
                .bytes()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !id_ok {
            return Err(bad(k, "rule", "not a rule id [a-z0-9-]{1,64}"));
        }
        check(k, "event", self.event.as_deref(), line(128))?;
        if let Some(p) = &self.period {
            crate::time::parse_ms(p).map_err(|e| bad(k, "period", e))?;
        }
        Ok(())
    }
}
inherent!(RuleExec);

/// The nudges that answer forge incidents (`pr.*`, data.md section 6): their item needs a
/// PR the forge reads.
pub const FORGE_NUDGES: &[CommandKind] = &[
    CommandKind::NudgeCi,
    CommandKind::NudgeConflict,
    CommandKind::NudgeComments,
];

/// `unsupported` for a kind outside [`SKELETON_KINDS`].
pub fn unsupported(kind: CommandKind) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Unsupported,
        format!("command kind {kind} is not supported by this build"),
    )
    .detail("kind", kind.as_str())
}

/// The longest message text (`message.post`): 8 KiB.
pub const MESSAGE_MAX: usize = 8 * 1024;

/// The longest reply text (`pane.reply`): 4 KiB.
pub const REPLY_MAX: usize = 4 * 1024;

/// Text of at most `max` bytes, not blank, with no control character but a newline.
fn text(max: usize) -> impl Fn(&str) -> Result<(), crate::values::ParseError> {
    move |s: &str| {
        let ok = s.len() <= max
            && !s.trim().is_empty()
            && !s.chars().any(|c| c.is_control() && c != '\n');
        if ok {
            Ok(())
        } else {
            Err(crate::values::ParseError::new(
                "text (not blank, no control characters but newline)",
                s,
            ))
        }
    }
}

/// A session reference: a session id, an agent name or a pane id (cli.md section 1). herdd
/// resolves it to a session id before the kind runs.
fn session_ref(kind: CommandKind, s: &str) -> Result<(), ErrorBody> {
    non_empty(kind, "session", s)?;
    check(kind, "session", Some(s), line(64))
}

/// `message.post`: `to` (a session, an item = its live worker, or a plan = its planner),
/// `text`. Stored and read with `herd events`; never typed into a pane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagePost {
    /// A session reference, an item id or a plan id.
    pub to: String,
    /// The message, plain text.
    pub text: String,
}

impl KindParams for MessagePost {
    const KIND: CommandKind = CommandKind::MessagePost;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        non_empty(k, "to", &self.to)?;
        check(k, "to", Some(&self.to), line(128))?;
        check(k, "text", Some(&self.text), text(MESSAGE_MAX))
    }
}
inherent!(MessagePost);

/// `pane.focus`: `session` (a session reference) or `pane` (a herdr pane id), exactly one.
/// A `pane`, and a `session` whose row herd did not start, are the owner's only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneFocus {
    /// The session whose pane gets the focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The herdr pane that gets the focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
}

impl KindParams for PaneFocus {
    const KIND: CommandKind = CommandKind::PaneFocus;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        match (&self.session, &self.pane) {
            (Some(s), None) => session_ref(k, s),
            (None, Some(p)) => {
                non_empty(k, "pane", p)?;
                check(k, "pane", Some(p), line(64))
            }
            (Some(_), Some(_)) => Err(bad(k, "pane", "give session or pane, not both")),
            (None, None) => Err(bad(k, "session", "give session or pane")),
        }
    }
}
inherent!(PaneFocus);

/// A herdr pane or tab id: not empty, one line, at most 64 bytes.
fn herdr_id(kind: CommandKind, param: &str, s: &str) -> Result<(), ErrorBody> {
    non_empty(kind, param, s)?;
    check(kind, param, Some(s), line(64))
}

/// A number in `lo..=hi`.
fn in_range(kind: CommandKind, param: &str, v: f64, lo: f64, hi: f64) -> Result<(), ErrorBody> {
    if (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(bad(kind, param, format!("must be from {lo} to {hi}")))
    }
}

/// `pane.move`: `pane`, `tab`, `split`; optional `target`, `ratio`. Moves herdr pane `pane`
/// into the existing, different tab `tab` of its own workspace, split beside `target` (a pane
/// of that tab; absent: the tab's focused pane). The owner's on the web only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneMove {
    /// The herdr pane that moves.
    pub pane: String,
    /// The herdr tab it moves into.
    pub tab: String,
    /// The pane of `tab` it is split beside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// `right` or `down` of the target.
    pub split: MoveSplit,
    /// The new split's ratio, 0.1 to 0.9 (absent: herdr's even split).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
}

impl KindParams for PaneMove {
    const KIND: CommandKind = CommandKind::PaneMove;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        herdr_id(k, "pane", &self.pane)?;
        herdr_id(k, "tab", &self.tab)?;
        if let Some(t) = &self.target {
            herdr_id(k, "target", t)?;
        }
        match self.ratio {
            Some(r) => in_range(k, "ratio", r, 0.1, 0.9),
            None => Ok(()),
        }
    }
}
inherent!(PaneMove);

/// `pane.swap`: `pane`, `target`: two herdr panes of the same tab trade places. The owner's on
/// the web only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneSwap {
    /// One herdr pane.
    pub pane: String,
    /// The other, in the same tab.
    pub target: String,
}

impl KindParams for PaneSwap {
    const KIND: CommandKind = CommandKind::PaneSwap;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        herdr_id(k, "pane", &self.pane)?;
        herdr_id(k, "target", &self.target)
    }
}
inherent!(PaneSwap);

/// `pane.resize`: `pane`, `direction`, `amount`: herdr moves the split nearest to the pane in
/// `direction` by `amount` (a ratio, 0.01 to 0.5). The owner's on the web only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneResize {
    /// The herdr pane.
    pub pane: String,
    /// `left`, `right`, `up` or `down`.
    pub direction: ResizeDirection,
    /// How far the split moves, as a ratio of the split.
    pub amount: f64,
}

impl KindParams for PaneResize {
    const KIND: CommandKind = CommandKind::PaneResize;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        herdr_id(k, "pane", &self.pane)?;
        in_range(k, "amount", self.amount, 0.01, 0.5)
    }
}
inherent!(PaneResize);

/// `pane.reply`: `session`, `text`: the owner's own text, typed into a resting pane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneReply {
    /// The session to reply to.
    pub session: String,
    /// What the owner types.
    pub text: String,
}

impl KindParams for PaneReply {
    const KIND: CommandKind = CommandKind::PaneReply;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        session_ref(k, &self.session)?;
        check(k, "text", Some(&self.text), text(REPLY_MAX))
    }
}
inherent!(PaneReply);

/// `session.wake`: `session`. Types the one fixed pointer line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionWake {
    /// The session with news.
    pub session: String,
}

impl KindParams for SessionWake {
    const KIND: CommandKind = CommandKind::SessionWake;
    fn validate(&self) -> Result<(), ErrorBody> {
        session_ref(Self::KIND, &self.session)
    }
}
inherent!(SessionWake);

/// `session.restart`: `session`. Close the pane, then start again on the same row with the
/// harness's resume arguments; a `lost` row is started only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRestart {
    /// The session to restart.
    pub session: String,
}

impl KindParams for SessionRestart {
    const KIND: CommandKind = CommandKind::SessionRestart;
    fn validate(&self) -> Result<(), ErrorBody> {
        session_ref(Self::KIND, &self.session)
    }
}
inherent!(SessionRestart);

/// The tasks of a PR session (wire.md section 8, `pr_session.start`).
pub const PR_TASKS: &[&str] = &["ci", "conflict", "comments", "review"];

/// `pr_session.start`: `repo`, `pr`, `task` (`ci`, `conflict`, `comments`, `review`);
/// optional `harness`, `perm`, `model`, `workspace`. Task `review` starts a reviewer, the
/// others a worker, in a worktree of the PR's branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrSessionStart {
    /// `owner/name`.
    pub repo: String,
    /// The PR number.
    pub pr: i64,
    /// What the session is for.
    pub task: String,
    /// Manifest id; absent: the role's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Permission mode; absent: what the role allows for the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<PermMode>,
    /// Model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// herdr workspace label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

impl PrSessionStart {
    /// The role the task starts: `reviewer` for `review`, else `worker`.
    pub fn role(&self) -> Role {
        if self.task == "review" {
            Role::Reviewer
        } else {
            Role::Worker
        }
    }
}

impl KindParams for PrSessionStart {
    const KIND: CommandKind = CommandKind::PrSessionStart;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "repo", Some(&self.repo), ids::repo)?;
        if self.pr <= 0 || self.pr > 99_999_999 {
            return Err(bad(k, "pr", "a PR number"));
        }
        if !PR_TASKS.contains(&self.task.as_str()) {
            return Err(bad(k, "task", "one of ci, conflict, comments, review"));
        }
        check(k, "harness", self.harness.as_deref(), ids::harness_id)?;
        check(k, "model", self.model.as_deref(), ids::model)?;
        check(k, "workspace", self.workspace.as_deref(), line(64))
    }
}
inherent!(PrSessionStart);

/// The longest `why` of a `dispatch.next`: 200 bytes.
pub const DISPATCH_WHY_MAX: usize = 200;

/// `dispatch.next`: `item`; optional `harness`, `perm`, `model`, `why`. Starts the worker of a
/// `todo` item whose dependencies are done, as `session.start` with role `worker` does. `why`
/// is herd's own line about what made the item ready ("a merged; b can start"): the board
/// shows it, and nothing reads it or types it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchNext {
    /// The item to start, as `plan/key`.
    pub item: String,
    /// Manifest id; absent: the worker role's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Permission mode; absent: what the worker role allows for the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<PermMode>,
    /// Model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What made the item ready, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl DispatchNext {
    /// The `session.start` this dispatch runs as: role `worker` for the item, with the same
    /// harness, permission mode and model.
    pub fn as_start(&self) -> SessionStart {
        SessionStart {
            role: Role::Worker,
            plan: None,
            item: Some(self.item.clone()),
            harness: self.harness.clone(),
            perm: self.perm,
            model: self.model.clone(),
            resume: None,
            repo: None,
            workspace: None,
            focus: None,
            force: false,
            prompt: None,
            cwd: None,
        }
    }
}

impl KindParams for DispatchNext {
    const KIND: CommandKind = CommandKind::DispatchNext;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        check(k, "harness", self.harness.as_deref(), ids::harness_id)?;
        check(k, "model", self.model.as_deref(), ids::model)?;
        check(k, "why", self.why.as_deref(), line(DISPATCH_WHY_MAX))
    }
}
inherent!(DispatchNext);

/// `pr.merge`: `item`; optional `sha`. Merges the item's pull request, or adds it to the
/// merge queue, as the repo's `[merge]` entry says, on the head its ready gate passed.
/// `sha` names that head (the whole head or a prefix of at least
/// [`VERDICT_SHA_MIN_PREFIX`] characters); absent, herd takes it from the gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrMerge {
    /// The item whose pull request to merge, as `plan/key`.
    pub item: String,
    /// The head the gate passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

impl KindParams for PrMerge {
    const KIND: CommandKind = CommandKind::PrMerge;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        check(k, "sha", self.sha.as_deref(), sha)
    }
}
inherent!(PrMerge);

/// `review.start`: `item`, `sha`. Starts a reviewer for the item's pull request at `sha`, the
/// head its ready gate passed, as `pr_session.start` with task `review` does: the same checks,
/// worktree, harness and first prompt. herdd files one for each head of a ready item that has
/// no verdict yet, while the approved `policy.toml` has a `[reviews]` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewStart {
    /// The item whose pull request to review, as `plan/key`.
    pub item: String,
    /// The head to review: the one the item's ready gate passed (the whole head or a prefix of
    /// at least [`VERDICT_SHA_MIN_PREFIX`] characters).
    pub sha: String,
}

impl ReviewStart {
    /// The `pr_session.start` this review runs as: a reviewer on `repo#pr`.
    pub fn as_pr_session(&self, repo: &str, pr: i64) -> PrSessionStart {
        PrSessionStart {
            repo: repo.to_string(),
            pr,
            task: "review".into(),
            harness: None,
            perm: None,
            model: None,
            workspace: None,
        }
    }
}

impl KindParams for ReviewStart {
    const KIND: CommandKind = CommandKind::ReviewStart;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        check(k, "item", Some(&self.item), |s| ids::item_id(s).map(drop))?;
        if self.sha.len() < VERDICT_SHA_MIN_PREFIX {
            return Err(bad(
                k,
                "sha",
                format!("a commit of at least {VERDICT_SHA_MIN_PREFIX} hex digits"),
            ));
        }
        check(k, "sha", Some(&self.sha), sha)
    }
}
inherent!(ReviewStart);

/// The params of every nudge: `session`; optional `incident` (the incident it answers).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nudge {
    /// The session to nudge.
    pub session: String,
    /// The incident the nudge answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<i64>,
}

impl Nudge {
    /// Decodes and validates the params of `kind`, one of the nudges this build runs.
    pub fn from_map_of(kind: CommandKind, map: Map<String, Value>) -> Result<Nudge, ErrorBody> {
        let v: Nudge = decode(kind, map)?;
        session_ref(kind, &v.session)?;
        if v.incident.is_some_and(|i| i <= 0) {
            return Err(bad(kind, "incident", "an incident id"));
        }
        Ok(v)
    }

    /// The params as a JSON object.
    pub fn to_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }
}

/// One profile file and the hash of the content acknowledged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckFile {
    /// Path relative to `profile/`.
    pub file: String,
    /// `sha256:<hex>`.
    pub content_hash: String,
}

/// `ack`: `{files: [{file, content_hash}, …]}`, or wire.md's single form
/// `{file, content_hash}`. `to_map` always writes `files`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Ack {
    /// The files acknowledged; at least one.
    pub files: Vec<AckFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckWire {
    #[serde(default)]
    files: Option<Vec<AckFile>>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    content_hash: Option<String>,
}

impl<'de> Deserialize<'de> for Ack {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let w = AckWire::deserialize(d)?;
        match (w.files, w.file, w.content_hash) {
            (Some(files), None, None) => Ok(Ack { files }),
            (None, Some(file), Some(content_hash)) => Ok(Ack {
                files: vec![AckFile { file, content_hash }],
            }),
            (Some(_), _, _) => Err(D::Error::custom(
                "unknown field `file`: give files, or file and content_hash",
            )),
            (None, None, _) => Err(D::Error::missing_field("file")),
            (None, Some(_), None) => Err(D::Error::missing_field("content_hash")),
        }
    }
}

impl KindParams for Ack {
    const KIND: CommandKind = CommandKind::Ack;
    fn validate(&self) -> Result<(), ErrorBody> {
        let k = Self::KIND;
        if self.files.is_empty() {
            return Err(bad(k, "files", "at least one file"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for f in &self.files {
            check(k, "file", Some(&f.file), profile_file)?;
            check(k, "content_hash", Some(&f.content_hash), content_hash)?;
            if !seen.insert(f.file.as_str()) {
                return Err(bad(k, "file", format!("{} is listed twice", f.file)));
            }
        }
        Ok(())
    }
}
inherent!(Ack);

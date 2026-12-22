//! Row and event types, identifiers and the value sets of data.md.
//!
//! Nothing here knows SQL or the engine. The value sets, identifier forms
//! and cursors moved to `herd-protocol` and are re-exported from here.
//!
//! Two kinds of value set (data.md R5):
//! - closed by design (item state, done rule, session state and status,
//!   command status): an enum here and a `CHECK` in the schema. Rows carry
//!   the enum.
//! - open (actor, channel, role, level, permission mode, origin, source and
//!   every kind): an enum here, plain `TEXT` in the schema. The store
//!   validates on write; rows carry the stored text, so a value written by a
//!   newer build is still readable.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{Error, Result};

// The value sets, identifier forms, cursors and `Ms` live in `herd-protocol` (shared with the
// CLI and herdd); they are re-exported here so every `herd_store::model::X` path still works.
// `parse` returns `herd_protocol::ParseError`, which converts into `Error::Invalid`.
pub use herd_protocol::ids;
pub use herd_protocol::values::*;
pub use herd_protocol::{Cursor, Ms, Since};

/// Store rules about event kinds. A trait so `kind.stands_alone()` reads as before the kinds
/// moved to `herd-protocol`; it is in scope wherever `herd_store::model::*` is.
pub trait StandsAlone {
    /// True for a kind that stands for itself: no row changes with it, so
    /// `Tx::append_event` takes it. Every other kind describes a change that one operation
    /// of `Tx` makes, and only that operation appends it; an event of such a kind without
    /// its row change would be a lie in the log that nothing can remove.
    fn stands_alone(self) -> bool;
}

impl StandsAlone for EventKind {
    // The match has no wildcard on purpose: a new kind does not compile until someone has
    // decided which side it is on.
    fn stands_alone(self) -> bool {
        use EventKind::*;
        match self {
            HerddStarted | ConfigLoaded | MessagePosted | RuleFired | RuleSkipped
            | NoticeRaised | FileWritten | SpoolRejected | HerdrConnected | HerdrLost | ForgeOk
            | ForgeFailed | SessionJudged | SupervisorDecided | PhonePushed | PhoneActed
            | LinearPosted | LinearStopAsked | IntakePosted | LaneOpened | LaneSkipped => true,
            // create_plan, update_plan
            PlanRegistered | PlanImported => false,
            // create_item, import_item, set_item, add_dep, remove_dep,
            // item_milestone, transition_item, file_report, import_report,
            // item_verdict
            ItemCreated | ItemChanged | ItemMilestone | ItemState | ItemReport | ItemVerdict => {
                false
            }
            // create_session, bind_session, report_harness_session,
            // finish_session, end_session, set_session_status; session.changed comes with
            // the session field it records (revision 3, update_session)
            SessionStarted | SessionBound | SessionIdChanged | SessionNested | SessionChanged
            | SessionFinished | SessionEnded | SessionStatus => false,
            // open_incident, close_incident
            Signal(_) | SignalClosed => false,
            // submit_command and every status move of a command
            CmdDecided | CmdApproved | CmdStarted | CmdFinished => false,
            // set_pause, set_policy, create_grant, revoke_grant
            PolicyLoosened | PolicyTightened | GrantCreated | GrantEnded => false,
            // take_over, hand_back
            SessionTakenOver | SessionHandedBack => false,
            // adopt_session
            SessionAdopted => false,
            // put_fact
            FactChanged => false,
        }
    }
}

/// Identity of this event stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub machine_id: String,
    pub epoch: String,
    pub profile: String,
    pub created_at: Ms,
}

// ----------------------------------------------------------------------- JSON

/// JSON text as stored in a `TEXT` column: compact, object keys sorted.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Json(String);

impl Json {
    pub fn empty_object() -> Json {
        Json("{}".to_string())
    }

    pub fn from_value(v: &Value) -> Json {
        let mut out = String::new();
        write_canonical(v, &mut out);
        Json(out)
    }

    pub fn object(map: Map<String, Value>) -> Json {
        Json::from_value(&Value::Object(map))
    }

    /// Parses text and stores it in canonical form.
    pub fn parse(text: &str) -> Result<Json> {
        let v: Value = serde_json::from_str(text).map_err(|e| Error::Invalid {
            what: "json",
            value: e.to_string(),
        })?;
        Ok(Json::from_value(&v))
    }

    /// Text read back from the database. Not re-parsed.
    pub(crate) fn stored(text: String) -> Json {
        Json(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn to_value(&self) -> Value {
        serde_json::from_str(&self.0).unwrap_or(Value::Null)
    }

    pub fn is_object(&self) -> bool {
        self.0.starts_with('{')
    }
}

/// Writes a value in the canonical form: compact, object keys sorted by
/// their bytes, at every depth.
///
/// The keys are sorted here, explicitly. The order in which `serde_json`'s
/// map hands out its keys depends on a build feature (`preserve_order`)
/// that any crate in the final program can switch on, and the canonical
/// form decides whether two commands have the same params and whether a
/// snapshot changed.
fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                // The Display of a string value is its JSON form, escapes
                // included.
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Number(n) => out.push_str(&canonical_number(n)),
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// A number in the canonical form (data.md R4): an integer that fits `i64` or `u64` as that
/// integer, anything else through `f64` and serde_json's float printing (`1e2` → `100.0`).
///
/// Printed here, not through `Number`'s `Display`: with serde_json's `arbitrary_precision`
/// feature (which any crate of the final program can switch on, and the `artifacts` crate
/// does) `Display` keeps the text as parsed, so `1e2` would stay `1e2` and two equal params
/// would compare different.
pub(crate) fn canonical_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        // `-0` is a float to serde_json without `arbitrary_precision` (`-0.0`); keep that.
        if i != 0 || !n.to_string().starts_with('-') {
            return i.to_string();
        }
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    // serde_json's serializer prints an f64 the same way under every feature set (with
    // `arbitrary_precision`, `Number::from_f64` would not).
    match n
        .as_f64()
        .filter(|f| f.is_finite())
        .map(|f| serde_json::to_string(&f))
    {
        Some(Ok(text)) => text,
        // Not representable as a finite f64 (only possible with `arbitrary_precision`):
        // the text as given.
        _ => n.to_string(),
    }
}

impl Serialize for Json {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.to_value().serialize(s)
    }
}

impl From<Value> for Json {
    fn from(v: Value) -> Json {
        Json::from_value(&v)
    }
}

// --------------------------------------------------------------- who and what

/// Who is calling (wire.md section 5). Derived by herdd, never taken from
/// the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Actor {
    pub kind: ActorKind,
    /// Session id or rule id; empty for the other kinds.
    pub id: String,
}

impl Actor {
    /// The actor as one word: its kind, and its id when it has one (`owner`, `local`,
    /// `session:<id>`, `rule:<id>`).
    pub fn key(&self) -> String {
        match self.id.is_empty() {
            true => self.kind.as_str().to_string(),
            false => format!("{}:{}", self.kind.as_str(), self.id),
        }
    }
}

/// Actor, channel and cause of one transaction. Every event and command the
/// transaction writes carries them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Origin {
    pub actor: Actor,
    pub channel: Channel,
    /// The command id or event id that led to this transaction, if any.
    pub cause: Option<String>,
}

impl Origin {
    /// herdd itself: watcher, reconcile, expiry.
    pub fn herdd() -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Herdd,
                id: String::new(),
            },
            channel: Channel::Internal,
            cause: None,
        }
    }

    /// The owner on the web channel.
    pub fn owner() -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Owner,
                id: String::new(),
            },
            channel: Channel::Web,
            cause: None,
        }
    }

    /// A session calling over the socket or from the spool.
    pub fn session(session_id: impl Into<String>, channel: Channel) -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Session,
                id: session_id.into(),
            },
            channel,
            cause: None,
        }
    }

    /// A caller no session matched.
    pub fn local(channel: Channel) -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Local,
                id: String::new(),
            },
            channel,
            cause: None,
        }
    }

    /// herd's supervisor (profile.md section 6): what it decided and the cards it posts.
    pub fn supervisor() -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Supervisor,
                id: String::new(),
            },
            channel: Channel::Internal,
            cause: None,
        }
    }

    /// A rule from the profile's rules file.
    pub fn rule(rule_id: impl Into<String>) -> Origin {
        Origin {
            actor: Actor {
                kind: ActorKind::Rule,
                id: rule_id.into(),
            },
            channel: Channel::Rule,
            cause: None,
        }
    }

    pub fn caused_by(mut self, cause: impl Into<String>) -> Origin {
        self.cause = Some(cause.into());
        self
    }

    /// The pairs of wire.md section 5.
    pub(crate) fn validate(&self) -> Result<()> {
        let ok = match (self.actor.kind, self.channel) {
            (ActorKind::Owner, Channel::Web) => self.actor.id.is_empty(),
            (ActorKind::Session, Channel::Socket | Channel::Spool) => !self.actor.id.is_empty(),
            (ActorKind::Local, Channel::Socket | Channel::Spool) => self.actor.id.is_empty(),
            (ActorKind::Rule, Channel::Rule) => !self.actor.id.is_empty(),
            (ActorKind::Herdd | ActorKind::Supervisor, Channel::Internal) => {
                self.actor.id.is_empty()
            }
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            Err(Error::invalid(
                "origin",
                format!(
                    "{} {:?} on {}",
                    self.actor.kind, self.actor.id, self.channel
                ),
            ))
        }
    }
}

/// What an event or a command is about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Subject {
    pub plan: Option<String>,
    pub item: Option<String>,
    pub session: Option<String>,
}

impl Subject {
    pub fn none() -> Subject {
        Subject::default()
    }
    pub fn plan(id: impl Into<String>) -> Subject {
        Subject {
            plan: Some(id.into()),
            ..Subject::default()
        }
    }
    pub fn session(id: impl Into<String>) -> Subject {
        Subject {
            session: Some(id.into()),
            ..Subject::default()
        }
    }
    pub fn with_session(mut self, id: impl Into<String>) -> Subject {
        self.session = Some(id.into());
        self
    }
    pub fn with_item(mut self, id: impl Into<String>) -> Subject {
        self.item = Some(id.into());
        self
    }
    pub fn with_plan(mut self, id: impl Into<String>) -> Subject {
        self.plan = Some(id.into());
        self
    }
}

// --------------------------------------------------------------------- events

/// An event to append. The store fills in seq, machine, epoch, time, actor
/// and channel; the cause defaults to the transaction's.
#[derive(Clone, Debug)]
pub struct EventDraft {
    pub kind: EventKind,
    pub subject: Subject,
    pub payload: Map<String, Value>,
    pub cause: Option<String>,
}

impl EventDraft {
    pub fn new(kind: EventKind) -> EventDraft {
        EventDraft {
            kind,
            subject: Subject::default(),
            payload: Map::new(),
            cause: None,
        }
    }

    pub fn subject(mut self, subject: Subject) -> EventDraft {
        self.subject = subject;
        self
    }

    pub fn field(mut self, key: &str, value: impl Into<Value>) -> EventDraft {
        self.payload.insert(key.to_string(), value.into());
        self
    }

    /// Adds every field of a JSON object.
    pub fn fields(mut self, object: Value) -> EventDraft {
        if let Value::Object(map) = object {
            self.payload.extend(map);
        }
        self
    }

    pub fn cause(mut self, cause: impl Into<String>) -> EventDraft {
        self.cause = Some(cause.into());
        self
    }
}

/// The event row, exactly the columns of data.md section 3.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Event {
    pub seq: i64,
    pub machine_id: String,
    pub epoch: String,
    pub ts: Ms,
    pub kind: String,
    pub actor_kind: String,
    pub actor_id: String,
    pub channel: String,
    pub cause: Option<String>,
    pub plan_id: Option<String>,
    pub item_id: Option<String>,
    pub session_id: Option<String>,
    pub payload: Json,
}

impl Event {
    /// `<machine>.<epoch>.<seq>`: stable for the life of the row.
    pub fn id(&self) -> String {
        format!("{}.{}.{}", self.machine_id, self.epoch, self.seq)
    }

    /// The cursor of this event in the stream of `current_epoch`.
    pub fn cursor(&self, current_epoch: &str) -> Cursor {
        Cursor::new(current_epoch, self.seq)
    }
}

/// Who reads an inbox (wire.md section 6, `inbox: true`): the owner on `web`, or a session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reader {
    /// The owner (`inbox` on `web`).
    Owner,
    /// A session, by its id.
    Session(String),
}

/// Which events a read keeps (wire.md section 6). Filters never create
/// gaps: the returned `next` advances over events that did not match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// Exact kinds, or prefixes written with a trailing `.*`. Empty: all.
    pub kinds: Vec<String>,
    pub plan: Option<String>,
    pub item: Option<String>,
    pub session: Option<String>,
    /// `inbox: true` for this reader: only the events that are news for it, by the one rule
    /// of data.md section 6 "Who has news". The reader's plans, item and role are taken from
    /// the rows as they are in the read transaction (`View::events` applies it).
    pub inbox: Option<Reader>,
}

fn kind_matches(pattern: &str, kind: &str) -> bool {
    match pattern.strip_suffix(".*") {
        Some(prefix) => {
            kind.len() > prefix.len()
                && kind.starts_with(prefix)
                && kind.as_bytes()[prefix.len()] == b'.'
        }
        None => pattern == kind,
    }
}

impl EventFilter {
    /// Everything but `inbox`, which needs the rows: `View::events` applies that part.
    pub(crate) fn matches_fields(&self, e: &Event) -> bool {
        if !self.kinds.is_empty() && !self.kinds.iter().any(|p| kind_matches(p, &e.kind)) {
            return false;
        }
        if self.plan.is_some() && self.plan != e.plan_id {
            return false;
        }
        if self.item.is_some() && self.item != e.item_id {
            return false;
        }
        if self.session.is_some() && self.session != e.session_id {
            return false;
        }
        true
    }
}

/// One read of events.
#[derive(Clone, Debug)]
pub struct EventQuery {
    pub since: Since,
    /// Default 200, at most 1000 (wire.md section 6).
    pub limit: usize,
    pub filter: EventFilter,
}

impl EventQuery {
    pub const DEFAULT_LIMIT: usize = 200;
    pub const MAX_LIMIT: usize = 1000;

    pub fn since(since: Since) -> EventQuery {
        EventQuery {
            since,
            limit: Self::DEFAULT_LIMIT,
            filter: EventFilter::default(),
        }
    }

    pub fn after(cursor: Cursor) -> EventQuery {
        Self::since(Since::Cursor(cursor))
    }

    pub fn limit(mut self, limit: usize) -> EventQuery {
        self.limit = limit;
        self
    }

    pub fn filter(mut self, filter: EventFilter) -> EventQuery {
        self.filter = filter;
        self
    }
}

/// The answer to one read: `{"events":[…],"next":…,"head":…,"more":…}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EventPage {
    pub events: Vec<Event>,
    /// Pass this as the next `since`.
    pub next: Cursor,
    pub head: Cursor,
    /// True when events after `next` exist.
    pub more: bool,
}

// ----------------------------------------------------------------------- rows

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub id: String,
    pub title: String,
    pub state: PlanState,
    pub source_kind: String,
    pub source_ref: Option<String>,
    pub planner_session_id: Option<String>,
    pub created_at: Ms,
    pub updated_at: Ms,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: String,
    pub plan_id: String,
    pub key: String,
    pub title: String,
    pub done_rule: DoneRule,
    pub state: ItemState,
    pub blocked_from: Option<ItemState>,
    pub repo: Option<String>,
    pub ticket: Option<String>,
    pub branch: Option<String>,
    pub pr_number: Option<i64>,
    pub base_sha: Option<String>,
    pub land_sha: Option<String>,
    pub done_ref: Option<String>,
    pub verdict: Option<Verdict>,
    pub verdict_sha: Option<String>,
    pub note_path: Option<String>,
    pub extra: Json,
    pub created_at: Ms,
    pub updated_at: Ms,
    pub started_at: Option<Ms>,
    pub done_at: Option<Ms>,
}

/// What herd's own event log says about one item ([`crate::View::item_log`]). Every seq and
/// time here is the log's, written with herd's clock when the thing happened. The times on
/// the item's row are not: an import and a plan note give `created_at`, `updated_at` and
/// `done_at` themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemLog {
    /// When herd made the item: the time of its `item.created` event.
    pub made_at: Option<Ms>,
    /// The seq and time of its newest `item.created`, `item.changed` or `item.state` event:
    /// when the item, its dependencies or its state last changed.
    pub changed: Option<(i64, Ms)>,
    /// How it came to the state it is in: its newest `item.state` event, else the
    /// `item.created` event it arrived with.
    pub state: Option<ItemStateMark>,
}

/// The event that last set an item's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemStateMark {
    pub seq: i64,
    pub at: Ms,
    /// `to` of an `item.state` event; for `item.created`, the state an import gave, else
    /// `todo`.
    pub to: String,
    /// `why` of an `item.state` event; None for `item.created`.
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ItemDep {
    pub item_id: String,
    pub depends_on: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub id: i64,
    pub item_id: Option<String>,
    pub session_id: Option<String>,
    pub body: String,
    pub created_at: Ms,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Session {
    pub id: String,
    pub harness: String,
    pub harness_session_id: Option<String>,
    pub harness_session_path: Option<String>,
    pub role: Option<String>,
    pub name: Option<String>,
    pub plan_id: Option<String>,
    pub item_id: Option<String>,
    pub cwd: Option<String>,
    pub worktree: Option<String>,
    pub perm: Option<String>,
    pub model: Option<String>,
    pub state: SessionState,
    pub status: SessionStatus,
    pub blocked_kind: Option<BlockedKind>,
    pub blocked_text: Option<String>,
    pub status_at: Option<Ms>,
    pub last_milestone_at: Option<Ms>,
    pub terminal_id: Option<String>,
    pub pane_id: Option<String>,
    pub bound_at: Option<Ms>,
    pub contract_via: Option<String>,
    pub composer_dirty: bool,
    pub created_at: Ms,
    pub ended_at: Option<Ms>,
    /// The harness version the session was started with; None when herd did
    /// not start it.
    pub harness_version: Option<String>,
    /// herdr's `completion_seq` for the session's agent as herd last read it: 0 when herdr
    /// reported none, None until the first reading (which is then taken as it is and
    /// tells nothing about a turn). The executor stores the first reading of an agent it
    /// starts when it binds it. After a restored binding to another terminal the observer
    /// leaves it None until it reads the agent at rest. See
    /// [`Tx::note_completion`](crate::Tx::note_completion).
    pub completion_seq: Option<i64>,
    /// When herd last saw the session finish a turn.
    pub last_turn_done_at: Option<Ms>,
}

/// The command row, exactly the columns of data.md section 3.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Command {
    pub id: String,
    pub kind: String,
    pub params: Json,
    pub actor_kind: String,
    pub actor_id: String,
    pub channel: String,
    pub cause: Option<String>,
    pub plan_id: Option<String>,
    pub item_id: Option<String>,
    pub session_id: Option<String>,
    pub created_at: Ms,
    pub expires_at: Option<Ms>,
    pub level: Option<String>,
    pub trace: Option<Json>,
    pub status: CommandStatus,
    pub reason: Option<String>,
    pub rendered: Option<String>,
    pub started_at: Option<Ms>,
    pub finished_at: Option<Ms>,
    pub result: Option<Json>,
    /// Who let an act command run, as stored (`owner`, `herd`). Set when
    /// the command becomes `approved` and cleared when it goes back to
    /// `suggested`. The column came with migration 0007: None for a command
    /// approved before it.
    pub approved_by: Option<String>,
}

impl Command {
    /// The class of the command's kind; None for a kind this build does not
    /// know.
    pub fn class(&self) -> Option<CommandClass> {
        CommandKind::parse(&self.kind).ok().map(CommandKind::class)
    }

    /// Who let the command run; None when the row does not say, or says
    /// something this build does not know.
    pub fn approver(&self) -> Option<ApprovedBy> {
        self.approved_by
            .as_deref()
            .and_then(|by| ApprovedBy::parse(by).ok())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Fact {
    pub source: String,
    pub subject: String,
    pub head: String,
    pub snapshot: Json,
    pub fetched_at: Ms,
}

/// Whether a forge snapshot of a pull request reads as ready to merge: not a draft, approved,
/// no failing or pending check and no conflict. The board's PRs screen groups such an open PR
/// under Ready to merge, and the review queue counts it ([`crate::View::waiting_for_owner`]).
pub fn pr_ready_to_merge(snap: &Value) -> bool {
    snap["draft"] != true
        && snap["review"] == "approved"
        && matches!(
            snap["checks"]["state"].as_str().unwrap_or("none"),
            "success" | "none"
        )
        && snap["mergeable"] != "conflict"
}

/// Why an item's pull request is not due for a review now ([`View::review_head`]).
///
/// [`View::review_head`]: crate::View::review_head
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewWait {
    /// `done_rule`, `state`, `pr`, `gate`, `head_moved` or `reviewed`.
    pub reason: &'static str,
    /// The same in a sentence.
    pub why: String,
}

/// One entry of the review queue: a pull request, or an item with none, that waits for the
/// owner (profile.md section 3, "`[backpressure]`").
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Waiting {
    /// The item that puts it in the queue, `plan/key`: of the items that record the pull
    /// request and wait, the first by plan and key.
    pub item: String,
    /// The pull request, `owner/name#n`; `None` for an item that records none.
    pub pr: Option<String>,
    /// Why it waits: `ready` (the item is `ready`), `verdict` (the item is `draft` and its
    /// counted verdict for the head it has now is `merge`) or `approved` (the forge reads its
    /// pull request as ready to merge, [`pr_ready_to_merge`]).
    pub why: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Incident {
    pub id: i64,
    pub kind: String,
    pub subject: String,
    pub head: String,
    pub item_id: Option<String>,
    pub session_id: Option<String>,
    pub opened_at: Ms,
    pub opened_seq: i64,
    pub closed_at: Option<Ms>,
    pub closed_seq: Option<i64>,
    /// Who opened it, as stored (`herdr`, `report`, `herd`). The column came
    /// with migration 0002; incidents opened before it read `herd`.
    pub source: String,
}

impl Incident {
    /// True when the stored source is `source`.
    pub fn source_is(&self, source: IncidentSource) -> bool {
        self.source == source.as_str()
    }
}

/// Who opened an incident. An open set, stored as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IncidentSource {
    /// The observer saw it in herdr (for example status `blocked`).
    Herdr,
    /// herd's own hook, extension or `herd ask` reported it.
    Report,
    /// herd's own evaluation of facts and rows (the `pr.*`, `item.*`, `plan.*` signals).
    Herd,
    /// A question sent with `herd ask`: the agent waits for an answer typed
    /// into its resting composer, so a reply or a wake may pass it. A permission request
    /// never becomes one: a report takes it over (see `Tx::open_incident`).
    Ask,
}

impl IncidentSource {
    /// Every source, in the order of the text values.
    pub const ALL: &'static [IncidentSource] = &[
        IncidentSource::Herdr,
        IncidentSource::Report,
        IncidentSource::Herd,
        IncidentSource::Ask,
    ];

    /// The stored text: `herdr`, `report`, `herd`, `ask`.
    pub fn as_str(self) -> &'static str {
        match self {
            IncidentSource::Herdr => "herdr",
            IncidentSource::Report => "report",
            IncidentSource::Herd => "herd",
            IncidentSource::Ask => "ask",
        }
    }

    /// The source a stored text names; `Error::Invalid` for any other text.
    pub fn parse(s: &str) -> Result<IncidentSource> {
        IncidentSource::ALL
            .iter()
            .copied()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| Error::invalid("incident source", s))
    }
}

impl std::fmt::Display for IncidentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for IncidentSource {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub id: String,
    pub origin: String,
    pub plan_id: Option<String>,
    pub repo: Option<String>,
    /// JSON array of act kinds.
    pub kinds: Json,
    pub level: String,
    pub created_at: Ms,
    pub expires_at: Ms,
    pub revoked_at: Option<Ms>,
    pub cause_seq: i64,
    /// The lane a switch names (origin `lane`); None for every other grant.
    pub lane: Option<String>,
    /// The light a switch gives its lane: `dim` or `dark`.
    pub light: Option<String>,
}

impl Grant {
    /// Whether this is the switch of a lane (profile.md section 3, "Lanes"). A switch
    /// reaches a command only through its item's lane: it is never matched by plan or
    /// repository, as other grants are.
    pub fn is_switch(&self) -> bool {
        self.lane.is_some() || self.origin == GrantOrigin::Lane.as_str()
    }

    /// The lane and the light of a switch. `None` for any other grant, and for a row whose
    /// lane or light cannot be read, which then raises nothing.
    pub fn switch(&self) -> Option<(&str, herd_protocol::Light)> {
        let light = herd_protocol::Light::parse(self.light.as_deref()?).ok()?;
        Some((self.lane.as_deref()?, light))
    }

    /// The act kinds it raises; a kind this build does not know is left out.
    pub fn kind_list(&self) -> Vec<CommandKind> {
        match self.kinds.to_value() {
            Value::Array(a) => a
                .iter()
                .filter_map(|k| k.as_str().and_then(|s| CommandKind::parse(s).ok()))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The level it raises to; `off` for a value this build does not know.
    pub fn level_value(&self) -> Level {
        Level::parse(&self.level).unwrap_or(Level::Off)
    }
}

/// One row of the cost ledger (data.md section 3, "The cost ledger"): what one session's
/// transcript says it used of one model on one local day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LedgerRow {
    pub session_id: String,
    /// The local midnight the day starts at.
    pub day: Ms,
    pub model: String,
    /// Input tokens read without the cache.
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

/// How herd's last read of a session's transcript went (data.md section 3, "The cost
/// ledger").
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LedgerRead {
    pub session_id: String,
    /// `ok`, `missing`, `unreadable`, `unsupported` or `off`; kept as text.
    pub status: String,
    pub why: Option<String>,
    /// The files read, with their size and time, as herdd wrote them (a JSON array).
    #[serde(skip)]
    pub files: Json,
    pub read_at: Ms,
}

/// The `lane_spend` row of everything herd counted in a day, for `[budget] total`: no lane is
/// named `*`.
pub const TOTAL_SPEND: &str = "*";

/// What one lane with a `[budget]` spent on the local day that ends at `until`, or with the
/// lane [`TOTAL_SPEND`], everything herd counted that day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LaneSpend {
    pub lane: String,
    /// The local midnight the day starts at.
    pub day: Ms,
    /// The next local midnight: from then on the row is yesterday's.
    pub until: Ms,
    /// Millionths of a US dollar.
    pub micros: i64,
    pub read_at: Ms,
}

/// One hold of a forced Lit (data.md section 3, `lit_holds`; profile.md section 3, "Lanes").
/// An item is forced Lit while it has at least one: no switch reaches it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LitHold {
    pub item_id: String,
    /// What made it ([`HoldSource`]). Kept as text, so a hold of a source a newer build
    /// made still holds here.
    pub source: String,
    /// Tells the holds of one source apart: empty where an item has one hold of the
    /// source, the caller ([`Actor::key`]) where every caller has its own.
    pub holder: String,
    pub reason: String,
    /// Who made it: the kind and id of an [`Actor`].
    pub by_kind: String,
    pub by_id: String,
    pub made_at: Ms,
    pub cause_seq: i64,
}

impl LitHold {
    /// Names the hold among its item's: the source, and the holder when it has one
    /// (`move`, `force:owner`, `force:session:<id>`).
    pub fn id(&self) -> String {
        match self.holder.is_empty() {
            true => self.source.clone(),
            false => format!("{}:{}", self.source, self.holder),
        }
    }

    /// The hold as the wire shows it.
    pub fn wire(&self) -> herd_protocol::types::Hold {
        herd_protocol::types::Hold {
            id: self.id(),
            source: self.source.clone(),
            reason: self.reason.clone(),
            by: herd_protocol::types::WireActor {
                kind: self.by_kind.clone(),
                id: self.by_id.clone(),
            },
            at: herd_protocol::format_ms(self.made_at),
        }
    }
}

/// The sandbox one start of a session ran in ([`crate::View::start_sandbox`]): its `sandbox`
/// step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartSandbox {
    /// The lane of the item when that start ran.
    pub lane: String,
    /// Its light then, `dim` or `dark`.
    pub light: String,
    /// When that start began.
    pub began: Ms,
}

/// A session's guard (wire.md section 8, "Take over and hand back"), kept as the
/// `policy_state` row `guard:<session>` (data.md section 3). A session with no row, or a row
/// whose mode is `free`, is free.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Guard {
    pub session: String,
    pub mode: herd_protocol::GuardMode,
    /// Who set it: for `held`, who holds the session.
    pub by: Actor,
    /// When it was set.
    pub since: Ms,
    /// The take-over's reason, when it gave one.
    pub reason: Option<String>,
    /// For `held`: the mode a hand back returns the session to.
    pub back_to: herd_protocol::GuardMode,
    /// The event that set it.
    pub cause_seq: i64,
}

impl Guard {
    /// The `policy_state` key of a session's guard.
    pub fn key(session: &str) -> String {
        format!("guard:{session}")
    }

    /// The row's value: everything but the session and the event, which the row has.
    pub(crate) fn value(&self) -> String {
        serde_json::json!({
            "mode": self.mode.as_str(),
            "by": {"kind": self.by.kind.as_str(), "id": self.by.id},
            "since": self.since,
            "reason": self.reason,
            "back_to": self.back_to.as_str(),
        })
        .to_string()
    }

    /// The guard a `policy_state` row holds.
    pub(crate) fn from_row(session: &str, row: &PolicyValue) -> crate::error::Result<Guard> {
        let bad = || crate::error::Error::Invalid {
            what: "guard",
            value: row.value.clone(),
        };
        let v: serde_json::Value = serde_json::from_str(&row.value).map_err(|_| bad())?;
        let mode = |k: &str| {
            v[k].as_str()
                .and_then(|m| herd_protocol::GuardMode::parse(m).ok())
                .ok_or_else(bad)
        };
        let by_kind = v["by"]["kind"]
            .as_str()
            .and_then(|k| herd_protocol::ActorKind::parse(k).ok())
            .ok_or_else(bad)?;
        Ok(Guard {
            session: session.to_string(),
            mode: mode("mode")?,
            by: Actor {
                kind: by_kind,
                id: v["by"]["id"].as_str().unwrap_or("").to_string(),
            },
            since: v["since"].as_i64().unwrap_or(row.set_at),
            reason: v["reason"].as_str().map(str::to_string),
            back_to: mode("back_to").unwrap_or(herd_protocol::GuardMode::Free),
            cause_seq: row.cause_seq,
        })
    }

    /// The guard as the wire shows it, with what herd parked while it is held.
    pub fn wire(&self, parked: Option<u32>) -> herd_protocol::types::WireGuard {
        herd_protocol::types::WireGuard {
            mode: self.mode.as_str().to_string(),
            by: herd_protocol::types::WireActor {
                kind: self.by.kind.as_str().to_string(),
                id: self.by.id.clone(),
            },
            since: herd_protocol::format_ms(self.since),
            reason: self.reason.clone(),
            parked,
        }
    }
}

/// A lane's later start (profile.md section 3, "A later start"): the `policy_state` row
/// `start:<lane>` a `lane.switch` with `starts_at` leaves. At `starts_at` herdd sets the
/// lane's light, until `until` (none for `lit`). One per lane: a later one replaces it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LaneStart {
    pub lane: String,
    pub light: herd_protocol::LaneLight,
    pub starts_at: Ms,
    pub until: Option<Ms>,
    /// The `lane.switch` that asked for it.
    pub command: String,
    /// The event that set it.
    pub cause_seq: i64,
}

impl LaneStart {
    /// The `policy_state` key prefix of the later starts.
    pub const PREFIX: &'static str = "start:";

    /// The `policy_state` key of a lane's later start.
    pub fn key(lane: &str) -> String {
        format!("{}{lane}", Self::PREFIX)
    }

    /// The row's value: everything but the lane and the event, which the row has.
    pub(crate) fn value(&self) -> String {
        serde_json::json!({
            "light": self.light.as_str(),
            "starts_at": self.starts_at,
            "until": self.until,
            "command": self.command,
        })
        .to_string()
    }

    /// The later start a `policy_state` row holds; `None` for a row that isn't one.
    pub(crate) fn from_row(row: &PolicyValue) -> Option<LaneStart> {
        let lane = row.key.strip_prefix(Self::PREFIX)?;
        let v: serde_json::Value = serde_json::from_str(&row.value).ok()?;
        Some(LaneStart {
            lane: lane.to_string(),
            light: herd_protocol::LaneLight::parse(v["light"].as_str()?).ok()?,
            starts_at: v["starts_at"].as_i64()?,
            until: v["until"].as_i64(),
            command: v["command"].as_str()?.to_string(),
            cause_seq: row.cause_seq,
        })
    }
}

/// What `Tx::take_over` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeOver {
    /// The session is held now; the waiting acts on it that were parked.
    Taken { guard: Guard, parked: Vec<String> },
    /// It was held already, by this guard; nothing changed.
    Already(Guard),
}

/// What `Tx::hand_back` did: the hold it ended, the mode the session has now, and the acts
/// herd had parked during the hold, which stay as they ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandBack {
    pub held: Guard,
    pub mode: herd_protocol::GuardMode,
    pub dropped: Vec<String>,
}

/// Whether a command is one herd parked for a hold that began at `since`: its reason is
/// `held`, and it was made or ended since then.
pub fn parked_since(c: &Command, since: Ms) -> bool {
    c.reason.as_deref() == Some("held") && c.created_at.max(c.finished_at.unwrap_or(0)) >= since
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PolicyValue {
    pub key: String,
    pub value: String,
    pub set_at: Ms,
    pub cause_seq: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Consumer {
    pub name: String,
    pub epoch: String,
    pub seq: i64,
    pub updated_at: Ms,
}

// --------------------------------------------------------------------- inputs

#[derive(Clone, Debug)]
pub struct NewPlan {
    pub id: String,
    pub title: String,
    pub source_kind: SourceKind,
    pub source_ref: Option<String>,
    pub planner_session_id: Option<String>,
}

impl NewPlan {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> NewPlan {
        NewPlan {
            id: id.into(),
            title: title.into(),
            source_kind: SourceKind::None,
            source_ref: None,
            planner_session_id: None,
        }
    }
}

/// Fields of a plan to change. `None` leaves a field as it is; for a
/// nullable column `Some(None)` clears it.
#[derive(Clone, Debug, Default)]
pub struct PlanPatch {
    pub title: Option<String>,
    pub state: Option<PlanState>,
    pub source_kind: Option<SourceKind>,
    pub source_ref: Option<Option<String>>,
    pub planner_session_id: Option<Option<String>>,
}

#[derive(Clone, Debug)]
pub struct NewItem {
    pub plan_id: String,
    pub key: String,
    pub title: String,
    pub done_rule: DoneRule,
    pub repo: Option<String>,
    pub ticket: Option<String>,
    pub branch: Option<String>,
    pub pr_number: Option<i64>,
    pub note_path: Option<String>,
    /// JSON object: keys with no column.
    pub extra: Map<String, Value>,
    /// Items this one depends on (cycles are refused).
    pub depends_on: Vec<String>,
}

impl NewItem {
    pub fn new(plan_id: impl Into<String>, key: impl Into<String>, done_rule: DoneRule) -> NewItem {
        NewItem {
            plan_id: plan_id.into(),
            key: key.into(),
            title: String::new(),
            done_rule,
            repo: None,
            ticket: None,
            branch: None,
            pr_number: None,
            note_path: None,
            extra: Map::new(),
            depends_on: Vec::new(),
        }
    }
}

/// `item.set`. `None` leaves a field as it is; `Some(None)` clears it.
#[derive(Clone, Debug, Default)]
pub struct ItemPatch {
    pub title: Option<String>,
    pub repo: Option<Option<String>>,
    pub ticket: Option<Option<String>>,
    pub branch: Option<Option<String>>,
    pub pr_number: Option<Option<i64>>,
    /// `commit` on the wire. Refused when the item is `done` or `closed`.
    pub land_sha: Option<Option<String>>,
    pub note_path: Option<Option<String>>,
    /// Keys to set in `extra`; a JSON null removes the key.
    pub extra: Map<String, Value>,
}

/// An item carried over by an import (data.md section 10): it arrives in
/// the state it had, with the times it had. No transition is recorded for
/// it; `item.created` carries `"imported": true` and the state.
#[derive(Clone, Debug)]
pub struct ImportedItem {
    pub item: NewItem,
    pub state: ItemState,
    /// Required when `state` is `blocked` (`running` or `draft`), and only
    /// then.
    pub blocked_from: Option<ItemState>,
    /// None: the earliest of the other times given, else the time of the
    /// import.
    pub created_at: Option<Ms>,
    pub started_at: Option<Ms>,
    /// None: the time of the import.
    pub updated_at: Option<Ms>,
    /// Only for a `done` item. None: `updated_at`.
    pub done_at: Option<Ms>,
}

impl ImportedItem {
    pub fn new(item: NewItem, state: ItemState) -> ImportedItem {
        ImportedItem {
            item,
            state,
            blocked_from: None,
            created_at: None,
            started_at: None,
            updated_at: None,
            done_at: None,
        }
    }
}

/// What a transition records besides the state itself.
#[derive(Clone, Debug, Default)]
pub struct TransitionData {
    /// todo → running: head of the remote default branch.
    pub base_sha: Option<String>,
    /// → done: what satisfied the done rule.
    pub done_ref: Option<String>,
}

/// What `session.adopt` gives a row herd did not start (wire.md section 8): a role, with its
/// plan (planner, worker) and item (worker), the agent's name as herdr lists it now, and the
/// harness's own session reference when herdr reports one.
#[derive(Clone, Debug)]
pub struct Adoption {
    pub role: Role,
    pub plan: Option<String>,
    pub item: Option<String>,
    /// herdr's name of the agent now; None keeps the row's.
    pub name: Option<String>,
    /// The harness's own session id herdr reports for the agent; set only on a row that has
    /// none, and only while no other row holds it.
    pub harness_session_id: Option<String>,
    /// The harness's session file herdr reports, kept as for the id.
    pub harness_session_path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NewSession {
    /// None: the store makes `s_` + ULID.
    pub id: Option<String>,
    pub harness: String,
    pub harness_session_id: Option<String>,
    pub harness_session_path: Option<String>,
    /// None for an agent herd did not start.
    pub role: Option<Role>,
    pub name: Option<String>,
    pub plan_id: Option<String>,
    pub item_id: Option<String>,
    pub cwd: Option<String>,
    pub worktree: Option<String>,
    pub perm: Option<PermMode>,
    pub model: Option<String>,
    /// `starting` for a start herd issued; `lost` for an imported row.
    pub state: SessionState,
    pub contract_via: Option<ContractVia>,
    /// The harness version probed for this start.
    pub harness_version: Option<String>,
}

impl NewSession {
    pub fn new(harness: impl Into<String>, role: Option<Role>) -> NewSession {
        NewSession {
            id: None,
            harness: harness.into(),
            harness_session_id: None,
            harness_session_path: None,
            role,
            name: None,
            plan_id: None,
            item_id: None,
            cwd: None,
            worktree: None,
            perm: None,
            model: None,
            state: SessionState::Starting,
            contract_via: None,
            harness_version: None,
        }
    }
}

/// Fields of a session to change. `None` leaves a field as it is.
#[derive(Clone, Debug, Default)]
pub struct SessionPatch {
    pub harness_session_path: Option<Option<String>>,
    pub name: Option<Option<String>>,
    pub plan_id: Option<Option<String>>,
    pub item_id: Option<Option<String>>,
    pub cwd: Option<Option<String>>,
    pub worktree: Option<Option<String>>,
    pub perm: Option<Option<PermMode>>,
    pub model: Option<Option<String>>,
    pub contract_via: Option<Option<ContractVia>>,
    pub composer_dirty: Option<bool>,
    pub last_milestone_at: Option<Option<Ms>>,
    /// The harness version a start probed; a restart sets it again.
    pub harness_version: Option<Option<String>>,
}

/// How a session row is started again in place (data.md section 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    /// A `lost` row whose harness id is resumed: `session.started` with `"resumed": true`.
    Resume,
    /// A `live` row whose pane herd closes and starts again (`session.restart`):
    /// `session.started` with `"restarted": true`. It never passes through `exited`.
    Restart,
}

/// How a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// Ended on purpose.
    Exited,
    /// Pane or agent gone without herd closing it.
    Lost,
}

/// The status a command is stored with: what `decide()` said. There is no
/// undecided status (data.md section 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decided {
    Observed,
    Refused,
    Suggested,
    Approved,
    /// Record, tighten and loosen commands that are applied in the
    /// transaction that stores them.
    Done,
}

impl Decided {
    pub fn status(self) -> CommandStatus {
        match self {
            Decided::Observed => CommandStatus::Observed,
            Decided::Refused => CommandStatus::Refused,
            Decided::Suggested => CommandStatus::Suggested,
            Decided::Approved => CommandStatus::Approved,
            Decided::Done => CommandStatus::Done,
        }
    }
}

/// What `decide()` said when it ran again for a stored command: at
/// approval and in the intent transaction (data.md section 7). The command
/// row then holds the level and trace of the decision that moved it, not
/// only those of the first one. `None` keeps what is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Redecision {
    pub level: Option<Level>,
    pub trace: Option<Value>,
}

impl Redecision {
    /// Nothing new to store: level and trace stay as they are.
    pub fn keep() -> Redecision {
        Redecision::default()
    }

    pub fn new(level: Level, trace: Value) -> Redecision {
        Redecision {
            level: Some(level),
            trace: Some(trace),
        }
    }
}

/// A command as the client sent it plus herdd's decision.
#[derive(Clone, Debug)]
pub struct NewCommand {
    /// Made by the client.
    pub id: String,
    pub kind: CommandKind,
    /// As sent, before defaults.
    pub params: Map<String, Value>,
    pub subject: Subject,
    pub expires_at: Option<Ms>,
    pub decided: Decided,
    pub level: Option<Level>,
    pub trace: Option<Value>,
    pub reason: Option<String>,
    /// The exact text the executor will type.
    pub rendered: Option<String>,
    /// For a command stored `done`: its result.
    pub result: Option<Value>,
}

impl NewCommand {
    pub fn new(id: impl Into<String>, kind: CommandKind, decided: Decided) -> NewCommand {
        NewCommand {
            id: id.into(),
            kind,
            params: Map::new(),
            subject: Subject::default(),
            expires_at: None,
            decided,
            level: None,
            trace: None,
            reason: None,
            rendered: None,
            result: None,
        }
    }

    pub fn params(mut self, params: Value) -> NewCommand {
        if let Value::Object(map) = params {
            self.params = map;
        }
        self
    }

    pub fn subject(mut self, subject: Subject) -> NewCommand {
        self.subject = subject;
        self
    }

    pub fn expires_at(mut self, at: Ms) -> NewCommand {
        self.expires_at = Some(at);
        self
    }

    pub fn level(mut self, level: Level) -> NewCommand {
        self.level = Some(level);
        self
    }

    pub fn reason(mut self, reason: impl Into<String>) -> NewCommand {
        self.reason = Some(reason.into());
        self
    }

    pub fn rendered(mut self, text: impl Into<String>) -> NewCommand {
        self.rendered = Some(text.into());
        self
    }
}

/// The result of storing a command.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a repeated command must not be applied again"]
pub enum Submitted {
    /// The command was stored now. Apply it in this transaction.
    New(Command),
    /// The id already exists with the same kind and params: this is the
    /// stored command. Nothing was written; apply nothing.
    Repeat(Command),
}

impl Submitted {
    pub fn command(&self) -> &Command {
        match self {
            Submitted::New(c) | Submitted::Repeat(c) => c,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Submitted::New(_))
    }
}

/// How an act command ended (data.md section 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Acted or applied.
    Done { result: Option<Value> },
    /// Acted and failed in a known way.
    Failed {
        reason: String,
        result: Option<Value>,
    },
    /// The outcome could not be established. Never retried.
    Unknown { reason: String },
}

#[derive(Clone, Debug)]
pub struct NewGrant {
    pub id: String,
    pub origin: GrantOrigin,
    pub plan_id: Option<String>,
    pub repo: Option<String>,
    pub kinds: Vec<CommandKind>,
    /// `click` or `auto`.
    pub level: Level,
    pub expires_at: Ms,
}

/// What storing a snapshot did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactOutcome {
    /// Head and snapshot are what was stored: only `fetched_at` moved and no
    /// event was appended (data.md R1).
    Unchanged,
    /// The snapshot is new or different; the event was appended.
    Changed { previous: Option<Fact>, seq: i64 },
}

/// What a `session_start` report did to the stored harness session id
/// (data.md section 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessIdReport {
    /// The id was NULL and is now set.
    Set,
    /// The same id as stored: nothing was written.
    Same,
    /// A different id from a source that may change it; the old id is here.
    Changed { old: String },
    /// A different id from another source: a nested run. Nothing changed.
    Nested,
}

/// Filters for listing items.
#[derive(Clone, Debug, Default)]
pub struct ItemFilter {
    pub plan: Option<String>,
    /// Empty: every state.
    pub states: Vec<ItemState>,
}

/// Filters for listing sessions.
#[derive(Clone, Debug, Default)]
pub struct SessionFilter {
    pub plan: Option<String>,
    pub item: Option<String>,
    /// Empty: every state.
    pub states: Vec<SessionState>,
}

/// Whether a typing act's result says its text reached the agent: typed (`typed: true`), or
/// carried by one of the harness's hooks (`hook`, harness.md section 5).
pub fn reached_agent(result: &serde_json::Value) -> bool {
    result.get("typed") == Some(&serde_json::Value::Bool(true))
        || result.get("hook").is_some_and(serde_json::Value::is_string)
}

/// Filters for listing commands.
#[derive(Clone, Debug, Default)]
pub struct CommandFilter {
    pub item: Option<String>,
    /// Empty: every status.
    pub statuses: Vec<CommandStatus>,
    /// Only commands of this kind.
    pub kind: Option<CommandKind>,
    /// Only commands whose subject is this session (read through `commands_by_session`).
    pub session: Option<String>,
}

impl CommandFilter {
    /// The commands of `kind` about `session`, any status.
    pub fn of_session(session: impl Into<String>, kind: CommandKind) -> CommandFilter {
        CommandFilter {
            session: Some(session.into()),
            kind: Some(kind),
            ..CommandFilter::default()
        }
    }

    /// Only these statuses.
    pub fn statuses(mut self, statuses: &[CommandStatus]) -> CommandFilter {
        self.statuses = statuses.to_vec();
        self
    }
}

/// What the board's six-hour strip of one session is drawn from ([`View::session_marks`]):
/// its turns, and what the owner and herd typed into it, since a time.
///
/// [`View::session_marks`]: crate::View::session_marks
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMarks {
    pub session: String,
    /// Whether it was `working` at the start: the status of its newest `session.status`
    /// event before then.
    pub working_at_start: bool,
    /// Its `session.status` events since then, oldest first: when, and whether it is
    /// `working` from then on.
    pub turns: Vec<(Ms, bool)>,
    /// When the owner's replies were typed into it (`pane.reply`, done) and the owner's
    /// messages were posted to it (`message.post`), from the web or the owner's own shell.
    pub owner: Vec<Ms>,
    /// When herd typed a nudge or a wake into it (`nudge.*`, `session.wake`, done and typed).
    pub nudges: Vec<Ms>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trip_and_rejects() {
        let c: Cursor = "b4e10c55:1042".parse().unwrap();
        assert_eq!(c, Cursor::new("b4e10c55", 1042));
        assert_eq!(c.to_string(), "b4e10c55:1042");
        for bad in [
            "",
            "b4e10c55",
            "b4e10c55:",
            "B4E10C55:1",
            "b4e10c5:1",
            "b4e10c55:-1",
            "b4e10c55:1x",
            "b4e10c55:+1",
        ] {
            assert!(bad.parse::<Cursor>().is_err(), "{bad:?} must be refused");
        }
        assert_eq!("0".parse::<Since>().unwrap(), Since::Zero);
        assert_eq!("head".parse::<Since>().unwrap(), Since::Head);
    }

    #[test]
    fn identifier_forms() {
        assert!(ids::plan_id("demo").is_ok());
        assert!(ids::plan_id("Demo").is_err());
        assert!(ids::plan_id("-demo").is_err());
        assert!(ids::plan_id(&"a".repeat(41)).is_err());
        assert!(ids::item_key("3b").is_ok());
        assert!(ids::item_key(".3b").is_err());
        assert!(ids::item_key(&"a".repeat(33)).is_err());
        assert_eq!(ids::item_id("demo/3b").unwrap(), ("demo", "3b"));
        assert!(ids::item_id("demo").is_err());
        assert!(ids::command_id("c_01JCMD0").is_ok());
        assert!(ids::command_id("short").is_err());
        assert!(ids::command_id("has space ok").is_err());
        assert!(ids::machine_id("7f3a9c21").is_ok());
        assert!(ids::machine_id("7F3A9C21").is_err());
        let u = ids::ulid(1_795_000_000_000, [7; 10]);
        assert_eq!(u.len(), 26);
        assert!(ids::session_id(&format!("s_{u}")).is_ok());
        assert!(ids::session_id("s_short").is_err());
        // ULIDs sort by time.
        assert!(ids::ulid(1, [0xff; 10]) < ids::ulid(2, [0; 10]));
        assert_eq!(ids::hex8([0x7f, 0x3a, 0x9c, 0x21]), "7f3a9c21");
    }

    #[test]
    fn transition_table_is_the_one_of_data_md() {
        use ItemState::*;
        let allowed: &[(ItemState, ItemState)] = &[
            (Todo, Running),
            (Running, Draft),
            (Running, Blocked),
            (Draft, Blocked),
            (Running, Ready),
            (Draft, Ready),
            (Ready, Draft),
            (Closed, Todo),
            (Done, Todo),
            (Todo, Done),
            (Running, Done),
            (Draft, Done),
            (Blocked, Done),
            (Ready, Done),
            (Todo, Closed),
            (Running, Closed),
            (Draft, Closed),
            (Blocked, Closed),
            (Ready, Closed),
        ];
        for from in ItemState::ALL {
            for to in ItemState::ALL {
                let expect = allowed.contains(&(*from, *to));
                assert_eq!(from.may_go(*to, None), expect, "{from} -> {to}");
            }
        }
        // blocked returns only to the state it left.
        assert!(Blocked.may_go(Running, Some(Running)));
        assert!(!Blocked.may_go(Draft, Some(Running)));
        assert!(Blocked.may_go(Draft, Some(Draft)));
    }

    #[test]
    fn kinds_parse_and_class() {
        assert_eq!(
            EventKind::parse("signal.pr.ci_failed").unwrap(),
            EventKind::Signal(IncidentKind::PrCiFailed)
        );
        assert!(EventKind::parse("signal.nope").is_err());
        assert!(EventKind::parse("made.up").is_err());
        assert_eq!(
            EventKind::parse("signal.closed").unwrap(),
            EventKind::SignalClosed
        );
        assert_eq!(CommandKind::NudgeCi.class(), CommandClass::Act);
        assert_eq!(CommandKind::ItemMilestone.class(), CommandClass::Record);
        assert_eq!(CommandKind::PolicyPause.class(), CommandClass::Tighten);
        assert_eq!(CommandKind::Ack.class(), CommandClass::Loosen);
        for k in CommandKind::ALL {
            assert_eq!(CommandKind::parse(k.as_str()).unwrap(), *k);
        }
    }

    #[test]
    fn filter_patterns() {
        assert!(kind_matches("signal.*", "signal.pr.merged"));
        assert!(!kind_matches("signal.*", "signal"));
        assert!(!kind_matches("signal.*", "signals.x"));
        assert!(kind_matches("item.state", "item.state"));
        assert!(!kind_matches("item.state", "item.stated"));
    }

    #[test]
    fn json_is_canonical() {
        let a = Json::parse(r#"{"b": 1, "a": {"z": 1, "y": 2}}"#).unwrap();
        let b = Json::parse(r#"{"a":{"y":2,"z":1},"b":1}"#).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.as_str(), r#"{"a":{"y":2,"z":1},"b":1}"#);
        assert!(Json::parse("{").is_err());
    }

    #[test]
    fn json_keys_are_sorted_whatever_order_the_map_keeps() {
        // The tests build serde_json with `preserve_order` (a dev
        // dependency of this crate switches it on), so a map here keeps
        // insertion order: the worst case for the canonical form, and the
        // one another crate in herdd's dependency graph can cause.
        let mut inner = Map::new();
        inner.insert("z".into(), Value::from(1));
        inner.insert("y".into(), Value::from(2));
        let mut outer = Map::new();
        outer.insert("b".into(), Value::Array(vec![Value::Object(inner.clone())]));
        outer.insert("a".into(), Value::Object(inner));
        outer.insert("\"q\"".into(), Value::Null);
        let first_key = outer.keys().next().cloned();
        assert_eq!(
            first_key.as_deref(),
            Some("b"),
            "this test must run with an order-preserving map; without one it proves nothing"
        );
        assert_eq!(
            Json::object(outer).as_str(),
            r#"{"\"q\"":null,"a":{"y":2,"z":1},"b":[{"y":2,"z":1}]}"#
        );
        // Scalars and escapes are what serde_json writes.
        assert_eq!(
            Json::from_value(&serde_json::json!(["a\nb", 1.5, -3, true, null])).as_str(),
            r#"["a\nb",1.5,-3,true,null]"#
        );
    }

    #[test]
    fn numbers_are_canonical_whatever_serde_json_features_the_build_has() {
        // In the herd workspace `artifacts` switches on serde_json's `arbitrary_precision`
        // for every crate; standalone this crate runs without it. Both must print the same.
        for (given, canonical) in [
            ("1e2", "100.0"),
            ("100", "100"),
            ("100.0", "100.0"),
            ("1.5", "1.5"),
            ("-3", "-3"),
            ("-0", "-0.0"),
            ("0", "0"),
            ("1E-2", "0.01"),
            ("9223372036854775807", "9223372036854775807"),
            ("18446744073709551615", "18446744073709551615"),
            ("18446744073709551616", "1.8446744073709552e+19"),
            ("123456789012345678901234567890", "1.2345678901234568e+29"),
        ] {
            let json = Json::parse(&format!(r#"{{"n":{given}}}"#)).unwrap();
            assert_eq!(json.as_str(), format!(r#"{{"n":{canonical}}}"#), "{given}");
        }
        assert_eq!(
            Json::parse(r#"{"a":[1e2,2.50]}"#).unwrap(),
            Json::parse(r#"{"a":[100.0,2.5]}"#).unwrap()
        );
    }

    #[test]
    fn origin_pairs() {
        assert!(Origin::herdd().validate().is_ok());
        assert!(Origin::owner().validate().is_ok());
        assert!(Origin::session("s_x", Channel::Socket).validate().is_ok());
        assert!(Origin::session("s_x", Channel::Web).validate().is_err());
        assert!(Origin::session("", Channel::Socket).validate().is_err());
        assert!(Origin::local(Channel::Spool).validate().is_ok());
        assert!(Origin::rule("r1").validate().is_ok());
    }
}

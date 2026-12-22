//! herd's supervisor: on call and on shift (profile.md section 6, "The supervisor").
//!
//! The owner switches it `off`, `on_call` or `on_shift` (`supervisor.mode`, kept as the policy
//! value `supervisor`). While it is on call or on shift and the approved `rules.toml` has a
//! `[supervisor]`, each rules tick this code, which asks no model, looks for a signal worth a
//! wake ([`due`]):
//!
//! - `needs_user`: an open `session.blocked` from `herd ask`, which the judge's `needs_user`
//!   opens too, of a live session herd started;
//! - `breaker`: a breaker hold on an item (breakers.rs): a breaker tripped and handed the
//!   item back to the owner;
//! - `ready_idle`: an item that has been ready to start for [`READY_WAIT`] while no worker
//!   works, and that nothing waits for the owner about;
//! - `pr_waiting`: an item that has been `ready` for [`PR_WAIT`] with a pull request the forge
//!   reads as open.
//!
//! Two more wake it only when `[supervisor] wake_on` names them ([`Triggers`]):
//!
//! - `turn_done`: a worker that finished a turn and still rests after [`TURN_WAIT`], with
//!   nothing herd filed about it waiting or running;
//! - `judge_blocked`: the judge's `blocked` about a worker that rests without progress.
//!
//! Nothing else wakes it: no timer, milestone, merge or permission prompt. A signal wakes it
//! once, and only when it arose after the supervisor's mode was last set. Wakes run one at a
//! time, oldest signal first. A signal that comes due while herd is paused, or once the day's
//! budget is spent, is dropped, not kept for later. One that comes while the supervisor has
//! put `max_tells_per_hour` cards in front of the owner in the last hour waits ([`tells_hour`]).
//!
//! A switch up may have an end (`supervisor.mode` with `until`): herd puts the supervisor back
//! in the mode it had before, by itself, once the time is up ([`lapse`]).
//!
//! It never touches a session that is held ([`Held`]): one the owner took over, or one herd
//! holds itself because herdr restored it outside its sandbox. A signal about such a session,
//! or about its item, wakes nothing while the hold lasts; it counts again once the session is
//! handed back. herd files nothing for it about the session or its item, and a wake whose
//! session is taken over while the program runs posts no card.
//!
//! Each wake is one run of the program (herd-exec's `ExecHandle::supervise`) on a compact JSON
//! ([`input`]) and ends in exactly one decision, recorded as actor `supervisor` with one
//! `supervisor.decided` event: `silent` posts nothing, `digest` is a line of the running
//! digest (that event, and the daily digest's "Supervisor" section), `tell` posts a card, and
//! `act` posts a card with the exact herd command it suggests. On call herd never runs that
//! command. On shift an `act` may instead name a command kind and its params, and herd files
//! it as actor `supervisor` ([`file`]): only a kind of `rights::SUPERVISOR_KINDS`, only about
//! the wake's own item or session, never about an item herd holds for the owner
//! ([`parked_by`]), through the same checks and the owner's levels as any caller's command. A card is a `notice.raised` of kind `supervisor`. An answer herd can't
//! read posts nothing and raises one notice per kind of failure. The meter counts each wake
//! and the cost the program reports in the counters `supervisor-wakes` and `supervisor-usd`
//! (millionths of a dollar), per local day; that cost is herd's own spend in the cost ledger
//! too, and a wake that reports none counts there as a call of unknown cost. On shift, once
//! its own budget, a lane's `[budget]` or the day's total is spent, herd puts it back on call
//! by itself and says so once ([`fall_back`]).
//!
//! The board's "decided without you" list ([`decided`]) shows what it filed that took effect
//! without the owner's click, each with its undo where there is one. When the owner is back
//! after a shift, one card sums it up ([`owner_back`]).

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use herd_profile::files::SupervisorCfg;
use herd_profile::{rights, schedule, ActiveProfile};
use herd_protocol::act::Supervised;
use herd_protocol::kinds::DispatchNext;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{
    format_ms, CommandClass, CommandKind, CommandStatus, Cursor, EventKind, GuardMode, HoldSource,
    IncidentKind, ItemState, Ms, PlanState, SessionState, SessionStatus, Since, SupervisorDecision,
    SupervisorMode,
};
use herd_store::model::{
    CommandFilter, EventDraft, EventFilter, EventQuery, IncidentSource, Item, ItemFilter, Origin,
    SessionFilter, Subject,
};
use serde_json::{json, Map, Value};

use crate::state::Shared;
use crate::wire::Caller;

/// The policy value that holds the mode (data.md section 3, `policy_state`).
pub(crate) const MODE_KEY: &str = "supervisor";

/// How long an item waits ready to start, with no worker working, before it wakes the
/// supervisor.
pub(crate) const READY_WAIT: Duration = Duration::from_secs(30 * 60);

/// How long an item waits `ready` with an open pull request before it wakes the supervisor.
pub(crate) const PR_WAIT: Duration = Duration::from_secs(8 * 3600);

/// The most lines of the running digest the supervisor sees.
const DIGEST_LINES: usize = 20;

/// The counters of the meter, per local day (data.md section 3). Its cost is the ledger's
/// counter of herd's own supervisor calls ([`crate::ledger::Own`]).
const WAKES: &str = "supervisor-wakes";
const STOPPED: &str = "supervisor-stopped";
/// The commands it filed on shift: the board reads its "decided without you" list only on a
/// day it filed one, or the day before.
const FILED: &str = "supervisor-filed";
/// The cards it put in front of the owner, its window each card's time: the fuse on cards an
/// hour ([`tells_hour`]).
const TELLS: &str = "supervisor-tells";
/// A shift's summary was posted, its window when ([`owner_back`]).
const SUMMED: &str = "supervisor-summary";

const HOUR: Ms = 3_600_000;

/// The supervisor of the approved `rules.toml`, when one may run: only from a `rules.toml`
/// the owner approved on the board, as for the judge.
pub(crate) fn configured(profile: &ActiveProfile) -> Option<&SupervisorCfg> {
    if !profile.acked || !profile.rules_trusted {
        return None;
    }
    profile
        .rules
        .as_ref()?
        .supervisor
        .as_ref()
        .filter(|s| !s.argv.is_empty())
}

/// When a switch up ends (`supervisor.mode` with `until`), and the mode herd puts the
/// supervisor back in then: the one it had before the switch, always a lower one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) until: Ms,
    pub(crate) back_to: SupervisorMode,
}

/// The value of the mode's policy row (data.md section 3): the mode alone, or for a switch
/// with an end `{"mode", "until", "back_to"}`. A row this build can't read is `off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModeRow {
    pub(crate) mode: SupervisorMode,
    pub(crate) end: Option<End>,
}

impl ModeRow {
    pub(crate) fn plain(mode: SupervisorMode) -> ModeRow {
        ModeRow { mode, end: None }
    }

    /// `mode` until `end`, if the end goes back to a lower mode; otherwise `mode` alone.
    pub(crate) fn with_end(mode: SupervisorMode, end: Option<End>) -> ModeRow {
        ModeRow {
            mode,
            end: end.filter(|e| e.back_to < mode),
        }
    }

    pub(crate) fn parse(value: &str) -> ModeRow {
        if let Ok(mode) = SupervisorMode::parse(value) {
            return ModeRow::plain(mode);
        }
        let Ok(v) = serde_json::from_str::<Value>(value) else {
            return ModeRow::plain(SupervisorMode::Off);
        };
        let mode = v["mode"]
            .as_str()
            .and_then(|m| SupervisorMode::parse(m).ok());
        let back_to = v["back_to"]
            .as_str()
            .and_then(|m| SupervisorMode::parse(m).ok());
        match (mode, v["until"].as_i64(), back_to) {
            (Some(mode), Some(until), Some(back_to)) => {
                ModeRow::with_end(mode, Some(End { until, back_to }))
            }
            (Some(mode), _, _) => ModeRow::plain(mode),
            _ => ModeRow::plain(SupervisorMode::Off),
        }
    }

    pub(crate) fn value(&self) -> String {
        match self.end {
            None => self.mode.as_str().to_string(),
            Some(e) => json!({"mode": self.mode.as_str(), "until": e.until,
                              "back_to": e.back_to.as_str()})
            .to_string(),
        }
    }
}

/// The mode's row, and since when it was set. No row is `off`.
pub(crate) fn row_of(v: &herd_store::View<'_>) -> herd_store::Result<(ModeRow, Ms)> {
    Ok(match v.policy(MODE_KEY)? {
        Some(p) => (ModeRow::parse(&p.value), p.set_at),
        None => (ModeRow::plain(SupervisorMode::Off), 0),
    })
}

/// The mode, and since when. No value is `off`; so is one this build doesn't know.
pub(crate) fn mode_of(v: &herd_store::View<'_>) -> herd_store::Result<(SupervisorMode, Ms)> {
    row_of(v).map(|(r, at)| (r.mode, at))
}

/// The start of the local day `now` falls in: the window of the meter's counters.
pub(crate) fn day_start(shared: &Shared, now: Ms) -> Ms {
    let zone = shared.zone.clone();
    schedule::latest_at(0, &[true; 7], now, &move |t| zone.offset_s(t))
        .unwrap_or(now - now.rem_euclid(86_400_000))
}

/// Today's wakes and cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Today {
    pub(crate) wakes: i64,
    /// Millionths of a US dollar.
    pub(crate) micros: i64,
}

impl Today {
    pub(crate) fn usd(self) -> f64 {
        self.micros as f64 / 1_000_000.0
    }

    /// Whether the day's budget is spent: its dollars or its wakes.
    pub(crate) fn over(self, cfg: &SupervisorCfg) -> bool {
        self.wakes >= i64::from(cfg.wakes()) || self.usd() >= cfg.budget()
    }
}

pub(crate) fn today(v: &herd_store::View<'_>, day: Ms) -> herd_store::Result<Today> {
    Ok(Today {
        wakes: v.counter(WAKES, day)?,
        micros: v.counter(crate::ledger::Own::Supervisor.usd(), day)?,
    })
}

/// The cards it posted in the hour before `now`, and, once they reach `max`, when the fuse
/// lets it wake again: an hour after the card that has to age out.
pub(crate) fn tells_hour(
    v: &herd_store::View<'_>,
    now: Ms,
    max: u32,
) -> herd_store::Result<(i64, Option<Ms>)> {
    let rows = v.counter_windows(TELLS, now - HOUR + 1)?;
    let n: i64 = rows.iter().map(|r| r.1).sum();
    if n < i64::from(max) {
        return Ok((n, None));
    }
    let mut over = n - i64::from(max) + 1;
    for (at, c) in rows {
        over -= c;
        if over <= 0 {
            return Ok((n, Some(at + HOUR)));
        }
    }
    Ok((n, Some(now + HOUR)))
}

/// The board's `supervisor` (wire.md section 7): the mode and when a switch of it ends,
/// whether a supervisor is set up, its budget and fuse, today's meter, the hour's cards and
/// the "decided without you" list ([`decided`]). `None` while it is off, none is set up and it
/// decided nothing without the owner in the last day.
pub(crate) fn board_field(
    v: &herd_store::View<'_>,
    profile: &ActiveProfile,
    day: Ms,
    now: Ms,
) -> herd_store::Result<Option<Value>> {
    let (row, _) = row_of(v)?;
    let mode = row.mode;
    let cfg = configured(profile);
    let list = decided(v, now)?;
    if mode == SupervisorMode::Off && cfg.is_none() && list.is_empty() {
        return Ok(None);
    }
    let t = today(v, day)?;
    let (tells, quiet) = tells_hour(v, now, cfg.map_or(u32::MAX, SupervisorCfg::tells))?;
    Ok(Some(json!({
        "mode": mode.as_str(),
        "until": row.end.map(|e| format_ms(e.until)),
        "then": row.end.map(|e| e.back_to.as_str()),
        "configured": cfg.is_some(),
        "budget_usd": cfg.map(SupervisorCfg::budget),
        "max_wakes": cfg.map(SupervisorCfg::wakes),
        "max_tells": cfg.map(SupervisorCfg::tells),
        "today": {"wakes": t.wakes, "usd": round_usd(t.usd())},
        "tells_hour": tells,
        "quiet_until": quiet.map(format_ms),
        "stopped": cfg.is_some_and(|c| t.over(c)),
        "decided": list,
    })))
}

/// How far back the "decided without you" list reaches.
const DECIDED_WINDOW: Ms = 24 * 3_600_000;

/// The most entries of that list.
const DECIDED_MAX: usize = 50;

/// The "decided without you" list (wire.md section 7, `supervisor.decided`): each command the
/// supervisor filed in the last day that took effect without the owner's click, newest
/// first, with its undo when there is one. Its commands are read only when it filed one on
/// this local day or the one before ([`FILED`]).
pub(crate) fn decided(v: &herd_store::View<'_>, now: Ms) -> herd_store::Result<Vec<Value>> {
    let recent = v
        .counter_latest(FILED)?
        .is_some_and(|(window, _)| window > now - 2 * DECIDED_WINDOW);
    if !recent {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let rows = v.commands_by_actor(herd_protocol::ActorKind::Supervisor, now - DECIDED_WINDOW)?;
    for c in rows.iter().rev() {
        let ran = matches!(
            c.status,
            CommandStatus::Approved
                | CommandStatus::Running
                | CommandStatus::Done
                | CommandStatus::Failed
                | CommandStatus::Unknown
        );
        if !ran || c.approver() == Some(herd_store::model::ApprovedBy::Owner) {
            continue;
        }
        out.push(entry(v, c)?);
        if out.len() == DECIDED_MAX {
            break;
        }
    }
    Ok(out)
}

/// One entry of the list: what ran, and how to take it back (`undo`: the kind and params the
/// owner files), or that it was taken back (`undone`), or why it can't be (`why_not`).
fn entry(v: &herd_store::View<'_>, c: &herd_store::model::Command) -> herd_store::Result<Value> {
    let params = c.params.to_value();
    let text = params["why"]
        .as_str()
        .or(params["reason"].as_str())
        .map(|t| t.strip_prefix("supervisor: ").unwrap_or(t).to_string());
    let (undo, undone, why_not) = undo_of(v, c, &params)?;
    Ok(json!({
        "command": c.id,
        "kind": c.kind,
        "at": format_ms(c.created_at),
        "status": c.status.as_str(),
        "item": c.item_id,
        "session": c.session_id,
        "text": text,
        "undo": undo,
        "undone": undone,
        "why_not": why_not,
    }))
}

/// The undo of one command the supervisor filed: lift the hold of its `lit.force` while that
/// hold is there; open again, on its conversation, the worker or planner its `session.close`
/// closed, while no other worker of its item (planner of its plan) runs. A started worker, a
/// failed command and one still in flight have none.
fn undo_of(
    v: &herd_store::View<'_>,
    c: &herd_store::model::Command,
    params: &Value,
) -> herd_store::Result<(Value, bool, Option<&'static str>)> {
    let none = |why| Ok((Value::Null, false, Some(why)));
    match c.status {
        CommandStatus::Done => {}
        CommandStatus::Failed => return none("it failed: nothing to take back"),
        CommandStatus::Unknown => return none("herd does not know whether it ran"),
        _ => return none("it is still running"),
    }
    match c.kind.as_str() {
        "lit.force" => {
            let result = c.result.as_ref().map(|r| r.to_value()).unwrap_or_default();
            let hold = &result["hold"];
            let item = params["item"].as_str().unwrap_or_default();
            let live = v.lit_holds(item)?.into_iter().find(|h| {
                let w = h.wire();
                Value::String(w.id.clone()) == hold["id"]
                    && Value::String(w.at.clone()) == hold["at"]
            });
            Ok(match live {
                Some(h) => {
                    let name: herd_protocol::kinds::HoldName = h.wire().into();
                    (
                        json!({"kind": "lit.clear", "label": "Lift its hold",
                               "params": {"item": item, "holds": [name]}}),
                        false,
                        None,
                    )
                }
                None => (Value::Null, true, None),
            })
        }
        "session.close" => {
            let sid = params["session"].as_str().unwrap_or_default();
            let Some(s) = v.session(sid)? else {
                return none("the session is gone");
            };
            let role = s.role.as_deref().unwrap_or_default();
            if !matches!(role, "worker" | "planner") {
                return none("herd opens again only a worker or a planner");
            }
            if s.state != SessionState::Exited {
                return none("it has not closed yet");
            }
            // Opened again, or another took its place: a worker of its item, a planner of its
            // plan. Resuming its conversation gives the new row its harness id.
            let filter = match role {
                "worker" => SessionFilter {
                    item: s.item_id.clone(),
                    states: vec![SessionState::Live, SessionState::Starting],
                    ..SessionFilter::default()
                },
                _ => SessionFilter {
                    plan: s.plan_id.clone(),
                    states: vec![SessionState::Live, SessionState::Starting],
                    ..SessionFilter::default()
                },
            };
            let again = v
                .sessions(&filter)?
                .iter()
                .any(|o| o.id != s.id && o.role.as_deref() == Some(role));
            if again {
                return Ok((Value::Null, true, None));
            }
            let Some(hs) = s.harness_session_id.clone() else {
                return none("herd has no conversation of it to resume");
            };
            let mut p = json!({"role": role, "harness": s.harness, "resume": hs});
            if let Some(plan) = &s.plan_id {
                p["plan"] = json!(plan);
            }
            if role == "worker" {
                if let Some(item) = &s.item_id {
                    p["item"] = json!(item);
                }
            }
            Ok((
                json!({"kind": "session.start", "label": "Open it again", "params": p}),
                false,
                None,
            ))
        }
        "session.restart" => none("a restart is not taken back"),
        "nudge.continue" | "nudge.ci" => none("a nudge was typed and is not taken back"),
        _ => none("a started worker is not taken back: close it from its row"),
    }
}

fn round_usd(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// The live sessions that are held, which the supervisor leaves alone: the owner took them
/// over, or herd holds them itself because herdr restored them outside their sandbox. Neither
/// lets the supervisor do anything there: `decide()` refuses every act on a held session but
/// the owner's own and herd's restart of a restored one, and the owner is in the pane or herd
/// restarts it by itself.
#[derive(Clone, Debug, Default)]
pub(crate) struct Held {
    /// Each held session's id, with its name.
    sessions: HashMap<String, String>,
    /// The item of each held session that has one, with the session's name.
    items: HashMap<String, String>,
}

impl Held {
    /// The name of the held session `subject` names, or of a held session of the item it
    /// names.
    pub(crate) fn of(&self, subject: &Subject) -> Option<&str> {
        let by_session = subject.session.as_ref().and_then(|s| self.sessions.get(s));
        let by_item = || subject.item.as_ref().and_then(|i| self.items.get(i));
        by_session.or_else(by_item).map(String::as_str)
    }

    fn holds(&self, session: &str) -> bool {
        self.sessions.contains_key(session)
    }
}

/// The [`Held`] sessions now. A guard herd cannot read counts as held.
pub(crate) fn held(v: &herd_store::View<'_>) -> herd_store::Result<Held> {
    let mut out = Held::default();
    for s in v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })? {
        let is_held = match v.guard(&s.id) {
            Ok(g) => g.is_some_and(|g| g.mode == GuardMode::Held),
            Err(_) => true,
        };
        if !is_held {
            continue;
        }
        let name = s.name.clone().unwrap_or_else(|| s.id.clone());
        if let Some(item) = &s.item_id {
            out.items.insert(item.clone(), name.clone());
        }
        out.sessions.insert(s.id, name);
    }
    Ok(out)
}

/// One signal worth a wake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wake {
    /// `needs_user`, `breaker`, `ready_idle` or `pr_waiting`; with `wake_on`, also
    /// `turn_done` and `judge_blocked`.
    pub(crate) signal: &'static str,
    /// Names the signal once: `needs_user:<incident>`, `ready_idle:<item>@<since>`.
    pub(crate) key: String,
    /// When it came due.
    pub(crate) at: Ms,
    /// One line for the supervisor.
    pub(crate) why: String,
    pub(crate) subject: Subject,
}

/// The counter that says a signal was dealt with: it woke the supervisor, or was dropped.
fn seen(key: &str) -> String {
    format!("supervisor:{key}")
}

/// The plan an item id names (`<plan>/<n>`), for an item herd has no row of.
fn plan_of(item: Option<&str>) -> Option<String> {
    item.and_then(herd_profile::rights::plan_of_item)
        .map(str::to_string)
}

/// How long a finished turn waits before it wakes the supervisor: a session that goes on by
/// itself, or that herd nudges or wakes, within a minute wakes nothing.
pub(crate) const TURN_WAIT: Duration = Duration::from_secs(60);

/// How long each signal waits before it wakes the supervisor.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Waits {
    /// An item ready to start while no worker works ([`READY_WAIT`]).
    pub(crate) ready: Ms,
    /// An item `ready` with an open pull request ([`PR_WAIT`]).
    pub(crate) pr: Ms,
    /// A finished turn ([`TURN_WAIT`]).
    pub(crate) turn: Ms,
}

/// The signals `wake_on` adds to the four that always wake it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Triggers {
    pub(crate) turn_done: bool,
    pub(crate) judge_blocked: bool,
}

impl Triggers {
    fn of(cfg: &SupervisorCfg) -> Triggers {
        Triggers {
            turn_done: cfg.wakes_on("turn_done"),
            judge_blocked: cfg.wakes_on("judge_blocked"),
        }
    }
}

/// The judge's answer about one stretch of a stuck worker: its verdict (empty without one),
/// its reason, cut short, and when it came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) verdict: String,
    pub(crate) reason: String,
    pub(crate) at: Ms,
}

/// The judge's answer about one stretch: the `session.judged` that answers `incident`. Read
/// from the stretch's start on.
fn verdict_of(
    v: &herd_store::View<'_>,
    session: &str,
    incident: i64,
    opened_at: Ms,
) -> herd_store::Result<Option<Verdict>> {
    let mut found = None;
    each_event(v, EventKind::SessionJudged, opened_at, Some(session), |e| {
        let p = e.payload.to_value();
        if p["incident"] == json!(incident) {
            found = Some(Verdict {
                verdict: p["verdict"].as_str().unwrap_or_default().to_string(),
                reason: cut(p["reason"].as_str().unwrap_or_default(), PACKET_ERROR_MAX),
                at: e.ts,
            });
            return false;
        }
        true
    })?;
    Ok(found)
}

/// What one look finds: the wakes due, and the judge's verdicts read for the first time.
#[derive(Debug, Default)]
pub(crate) struct Due {
    pub(crate) wakes: Vec<Wake>,
    pub(crate) verdicts: HashMap<i64, Verdict>,
}

/// The signals worth a wake now, oldest first: each came due at or after `on_since`, when the
/// supervisor went on call, none woke it or was dropped before, and none is about a [`Held`]
/// session or its item. This is the whole filter; anything it doesn't name never wakes the
/// supervisor. `known` holds the judge's verdicts read before, by stretch.
pub(crate) fn due(
    v: &herd_store::View<'_>,
    now: Ms,
    on_since: Ms,
    waits: Waits,
    triggers: Triggers,
    known: &HashMap<i64, Verdict>,
) -> herd_store::Result<Due> {
    let (ready_wait, pr_wait) = (waits.ready, waits.pr);
    let mut out = Vec::new();
    let mut verdicts = HashMap::new();
    let live = v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    let started = |id: &Option<String>| {
        id.as_ref()
            .and_then(|id| live.iter().find(|s| &s.id == id))
            .filter(|s| s.role.is_some())
    };
    for i in v.open_incidents()? {
        // With `wake_on`: a worker that finished a turn and still rests a minute later, with
        // nothing herd filed about it waiting or running. A question is `needs_user` instead.
        if triggers.turn_done && i.kind == IncidentKind::SessionTurnDone.as_str() {
            let Some(s) = started(&i.session_id).filter(|s| {
                s.status != SessionStatus::Blocked
                    && s.role.as_deref() == Some(herd_protocol::Role::Worker.as_str())
            }) else {
                continue;
            };
            let at = i.opened_at + waits.turn;
            if now < at {
                continue;
            }
            let pending = v
                .commands(&CommandFilter {
                    session: Some(s.id.clone()),
                    ..CommandFilter::default()
                })?
                .iter()
                .any(|c| {
                    matches!(
                        c.status,
                        CommandStatus::Suggested | CommandStatus::Approved | CommandStatus::Running
                    )
                });
            if pending {
                continue;
            }
            let who = s.name.clone().unwrap_or_else(|| s.id.clone());
            out.push(Wake {
                signal: "turn_done",
                key: format!("turn_done:{}", i.id),
                at,
                why: format!("{who} finished a turn and rests"),
                subject: Subject {
                    plan: s.plan_id.clone().or_else(|| plan_of(s.item_id.as_deref())),
                    item: s.item_id.clone(),
                    session: Some(s.id.clone()),
                },
            });
            continue;
        }
        // With `wake_on`: the judge, asked about a worker that rests without progress, says
        // something outside it stops it. Its verdict is read once per stretch.
        if triggers.judge_blocked && i.kind == IncidentKind::SessionIdleStuck.as_str() {
            let Some(s) = started(&i.session_id) else {
                continue;
            };
            let key = format!("judge_blocked:{}", i.id);
            if v.counter(&seen(&key), 0)? > 0 {
                continue;
            }
            let found = match known.get(&i.id) {
                Some(x) => Some(x.clone()),
                None if v.counter(&format!("judge:{}", s.id), i.opened_at)? == 0 => None,
                None => {
                    let x = verdict_of(v, &s.id, i.id, i.opened_at)?;
                    if let Some(x) = &x {
                        verdicts.insert(i.id, x.clone());
                    }
                    x
                }
            };
            let Some(found) = found.filter(|x| x.verdict == "blocked") else {
                continue;
            };
            let who = s.name.clone().unwrap_or_else(|| s.id.clone());
            let because = match found.reason.as_str() {
                "" => String::new(),
                r => format!(": {r}"),
            };
            out.push(Wake {
                signal: "judge_blocked",
                key,
                at: found.at,
                why: format!("herd's judge says something outside {who} stops it{because}"),
                subject: Subject {
                    plan: s.plan_id.clone().or_else(|| plan_of(s.item_id.as_deref())),
                    item: s.item_id.clone(),
                    session: Some(s.id.clone()),
                },
            });
            continue;
        }
        // A question to the owner, from `herd ask` or the judge. A permission prompt is a
        // `session.blocked` from a hook or herdr: the owner answers it in the pane.
        if i.kind != IncidentKind::SessionBlocked.as_str() || !i.source_is(IncidentSource::Ask) {
            continue;
        }
        let Some(s) = i
            .session_id
            .as_ref()
            .and_then(|id| live.iter().find(|s| &s.id == id))
            .filter(|s| s.role.is_some())
        else {
            continue;
        };
        let who = s.name.clone().unwrap_or_else(|| s.id.clone());
        let what = s.blocked_text.as_deref().unwrap_or("a question");
        let item = i.item_id.clone().or_else(|| s.item_id.clone());
        let plan = s.plan_id.clone().or_else(|| plan_of(item.as_deref()));
        out.push(Wake {
            signal: "needs_user",
            key: format!("needs_user:{}", i.id),
            at: i.opened_at,
            why: format!("{who} waits for the owner: {what}"),
            subject: Subject {
                plan,
                item,
                session: i.session_id.clone(),
            },
        });
    }
    // A breaker trip: the breaker's hold on the item lasts until the owner clears it (its
    // signal closes at once, breakers.rs). A hold made again is a new trip.
    for h in v.lit_holds_all()? {
        if h.source != HoldSource::Breaker.as_str() {
            continue;
        }
        let session = live
            .iter()
            .find(|s| s.item_id.as_deref() == Some(h.item_id.as_str()));
        let plan = match v.item(&h.item_id)? {
            Some(item) => Some(item.plan_id),
            None => plan_of(Some(&h.item_id)),
        };
        out.push(Wake {
            signal: "breaker",
            key: format!("breaker:{}@{}", h.item_id, h.made_at),
            at: h.made_at,
            why: format!("{} is handed back to the owner: {}", h.item_id, h.reason),
            subject: Subject {
                plan,
                item: Some(h.item_id.clone()),
                session: session.map(|s| s.id.clone()),
            },
        });
    }
    // Idle work with a ready item: no worker works, and an item could start.
    let working = live.iter().any(|s| {
        s.role.as_deref() == Some(herd_protocol::Role::Worker.as_str())
            && s.status == SessionStatus::Working
    });
    if !working {
        for p in v.plans()? {
            if p.state != PlanState::Active {
                continue;
            }
            for id in v.startable(&p.id)? {
                let Some(item) = v.item(&id)? else { continue };
                // Ready since the item last changed or its last dependency was done.
                let mut since = item.updated_at;
                for d in v.deps(&id)? {
                    if let Some(dep) = v.item(&d.depends_on)? {
                        since = since.max(dep.done_at.unwrap_or(dep.updated_at));
                    }
                }
                let at = since + ready_wait;
                let key = format!("ready_idle:{id}@{since}");
                if now < at || at < on_since || v.counter(&seen(&key), 0)? > 0 {
                    continue;
                }
                // A card about it already waits for the owner, or its start runs.
                let waiting = v
                    .commands(&CommandFilter {
                        item: Some(id.clone()),
                        ..CommandFilter::default()
                    })?
                    .iter()
                    .any(|c| {
                        matches!(
                            c.status,
                            CommandStatus::Suggested
                                | CommandStatus::Approved
                                | CommandStatus::Running
                        )
                    });
                if waiting {
                    continue;
                }
                out.push(Wake {
                    signal: "ready_idle",
                    key,
                    at,
                    why: format!(
                        "{id} ({}) has been ready to start since {} and no worker is working",
                        title_for_agents(&item),
                        format_ms(since)
                    ),
                    subject: Subject::plan(p.id.clone()).with_item(id.clone()),
                });
            }
        }
    }
    // A pull request that waits long: its item is ready, and the forge reads it as open.
    for item in v.items(&ItemFilter {
        plan: None,
        states: vec![ItemState::Ready],
    })? {
        let Some((pr, snap, _)) = crate::forge::pr_fact(v, &item)? else {
            continue;
        };
        if snap["state"] != "open" {
            continue;
        }
        let at = item.updated_at + pr_wait;
        if now < at {
            continue;
        }
        out.push(Wake {
            signal: "pr_waiting",
            key: format!("pr_waiting:{}@{}", item.id, item.updated_at),
            at,
            why: format!(
                "{}/{}#{} of {} has been ready since {} and is still open",
                pr.owner,
                pr.name,
                pr.number,
                item.id,
                format_ms(item.updated_at)
            ),
            subject: Subject::plan(item.plan_id.clone()).with_item(item.id.clone()),
        });
    }
    // A held session is the owner's, or waits for herd's restart: its signals wait for the
    // hand back, uncounted.
    let held = held(v)?;
    let mut fresh = Vec::new();
    for w in out {
        if w.at >= on_since && held.of(&w.subject).is_none() && v.counter(&seen(&w.key), 0)? == 0 {
            fresh.push(w);
        }
    }
    fresh.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.key.cmp(&b.key)));
    Ok(Due {
        wakes: fresh,
        verdicts,
    })
}

/// Today's lines of the running digest, oldest first, at most [`DIGEST_LINES`]: each
/// `digest` decision since `day`, with its time.
fn digest_lines(v: &herd_store::View<'_>, day: Ms) -> herd_store::Result<Vec<String>> {
    let mut out = Vec::new();
    let Some(first) = crate::digest::first_seq(v, day)? else {
        return Ok(out);
    };
    let epoch = v.head()?.epoch;
    let mut q = EventQuery::since(Since::Cursor(Cursor {
        epoch,
        seq: first - 1,
    }))
    .limit(EventQuery::MAX_LIMIT)
    .filter(EventFilter {
        kinds: vec![EventKind::SupervisorDecided.as_str().to_string()],
        ..EventFilter::default()
    });
    loop {
        let page = v.events(&q)?;
        for e in &page.events {
            let p = e.payload.to_value();
            if p["decision"] == "digest" {
                let at = format_ms(e.ts);
                out.push(format!(
                    "{} {}",
                    &at[11..16],
                    p["text"].as_str().unwrap_or_default()
                ));
            }
        }
        if !page.more {
            break;
        }
        q = EventQuery::after(page.next)
            .limit(EventQuery::MAX_LIMIT)
            .filter(q.filter.clone());
    }
    let skip = out.len().saturating_sub(DIGEST_LINES);
    Ok(out.split_off(skip))
}

/// The most check names of each kind, and changed paths, the packet holds.
const PACKET_NAMES: usize = 10;
const PACKET_PATHS: usize = 20;
/// The longest check name, path, branch or head the packet keeps, in characters.
const PACKET_NAME_MAX: usize = 120;
/// The longest CI error line the packet keeps, in characters (the forge keeps 200).
const PACKET_ERROR_MAX: usize = 200;

/// `s` cut to `max` characters, with no control characters.
fn cut(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// At most `max` of the strings of `v`, each cut to [`PACKET_NAME_MAX`], and how many it has.
fn names(v: &Value, max: usize) -> (Vec<String>, usize) {
    let all: Vec<&str> = v
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let kept = all
        .iter()
        .take(max)
        .map(|n| cut(n, PACKET_NAME_MAX))
        .collect();
    (kept, all.len())
}

/// What the supervisor gets of an item's pull request, from the forge's last read: its state
/// and head, a summary of its checks and the diff stat. Bounded: at most [`PACKET_NAMES`]
/// failed and pending checks and [`PACKET_PATHS`] paths, each cut short, with the totals.
pub(crate) fn pr_summary(pr: &herd_forge::PrRef, snap: &Value, read_at: Ms) -> Value {
    let text = |v: &Value| v.as_str().map(|t| cut(t, PACKET_NAME_MAX));
    let c = &snap["checks"];
    let ci = match c.is_object() {
        true => {
            let (failed, failed_total) = names(&c["failed"], PACKET_NAMES);
            let (pending, pending_total) = names(&c["pending"], PACKET_NAMES);
            json!({
                "state": text(&c["state"]),
                "failed": failed,
                "failed_total": failed_total,
                "pending": pending,
                "pending_total": pending_total,
                "on": text(&c["sha"]),
                "error": c["error"].as_str().map(|e| cut(e, PACKET_ERROR_MAX)),
            })
        }
        false => Value::Null,
    };
    // A read without the files leaves them out: not read, never none.
    let diff = match snap.get("files").filter(|f| f.is_array()) {
        Some(files) => {
            let (paths, listed) = names(files, PACKET_PATHS);
            json!({
                "files": snap["files_total"].as_u64().unwrap_or(listed as u64),
                "additions": snap["additions"].as_i64(),
                "deletions": snap["deletions"].as_i64(),
                "paths": paths,
            })
        }
        None => json!({
            "files": null,
            "additions": snap["additions"].as_i64(),
            "deletions": snap["deletions"].as_i64(),
            "paths": [],
        }),
    };
    json!({
        "repo": format!("{}/{}", pr.owner, pr.name),
        "number": pr.number,
        "state": text(&snap["state"]),
        "draft": snap["draft"].as_bool(),
        "head": text(&snap["head"]),
        "base": text(&snap["base"]),
        "ci": ci,
        "diff": diff,
        "read_at": format_ms(read_at),
    })
}

/// The item's title as the supervisor reads it: for an item an issue or a pull request made,
/// herd's own words naming it, never the title its author wrote (herd-profile's
/// `title_for_agents`). Empty: no title.
fn title_for_agents(i: &Item) -> String {
    herd_profile::template::title_for_agents(&i.title, &i.key, &i.extra.to_value())
        .unwrap_or_default()
}

/// What the supervisor gets on standard input for one wake: the signal, the session and the
/// item it concerns, the item's pull request as the forge last read it, a short summary of the
/// board, the running digest, today's meter, its mode, and on shift the kinds it may file.
/// herd-exec adds the session's last screen. Agents and GitHub wrote parts of it.
pub(crate) fn input(
    v: &herd_store::View<'_>,
    w: &Wake,
    day: Ms,
    cfg: &SupervisorCfg,
) -> herd_store::Result<Value> {
    let session = match &w.subject.session {
        Some(id) => v.session(id)?.map(|s| {
            json!({
                "id": s.id, "name": s.name, "role": s.role, "harness": s.harness,
                "status": s.status.as_str(), "question": s.blocked_text, "item": s.item_id,
            })
        }),
        None => None,
    };
    let mut pr = Value::Null;
    let item = match &w.subject.item {
        Some(id) => match v.item(id)? {
            Some(i) => {
                let deps: Vec<String> = v.deps(id)?.into_iter().map(|d| d.depends_on).collect();
                if let Some((r, snap, read_at)) = crate::forge::pr_fact(v, &i)? {
                    pr = pr_summary(&r, &snap, read_at);
                }
                Some(json!({
                    "id": i.id, "title": title_for_agents(&i), "state": i.state.as_str(), "repo": i.repo,
                    "pr": i.pr_number, "branch": i.branch, "depends_on": deps,
                }))
            }
            None => None,
        },
        None => None,
    };
    // A held session is counted as held, whatever its pane does.
    let held = held(v)?;
    let mut sessions = json!({"working": 0, "resting": 0, "blocked": 0, "held": 0});
    for s in v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })? {
        if s.role.is_none() {
            continue;
        }
        let k = match s.status {
            _ if held.holds(&s.id) => "held",
            SessionStatus::Working => "working",
            SessionStatus::Blocked => "blocked",
            _ => "resting",
        };
        sessions[k] = json!(sessions[k].as_i64().unwrap_or(0) + 1);
    }
    let mut items = serde_json::Map::new();
    for i in v.items(&ItemFilter {
        plan: None,
        states: vec![
            ItemState::Todo,
            ItemState::Running,
            ItemState::Draft,
            ItemState::Blocked,
            ItemState::Ready,
        ],
    })? {
        let n = items
            .get(i.state.as_str())
            .and_then(Value::as_i64)
            .unwrap_or(0);
        items.insert(i.state.as_str().to_string(), json!(n + 1));
    }
    let waiting = v
        .commands(&CommandFilter::default().statuses(&[CommandStatus::Suggested]))?
        .len();
    let t = today(v, day)?;
    // On shift, the kinds an act may name for herd to file.
    let (mode, _) = mode_of(v)?;
    let may_file: Vec<&str> = match mode {
        SupervisorMode::OnShift => rights::SUPERVISOR_KINDS
            .iter()
            .map(|k| k.as_str())
            .collect(),
        _ => Vec::new(),
    };
    Ok(json!({
        "wake": {"signal": w.signal, "why": w.why, "at": format_ms(w.at)},
        "session": session,
        "item": item,
        "pr": pr,
        "board": {
            "paused": v.paused()?,
            "sessions": sessions,
            "items": items,
            "waiting_for_owner": waiting,
        },
        "digest": digest_lines(v, day)?,
        "today": {"wakes": t.wakes, "usd": round_usd(t.usd()), "budget_usd": cfg.budget()},
        "mode": mode.as_str(),
        "may_file": may_file,
    }))
}

/// How long a ready item, a ready pull request and a finished turn wait before they wake the
/// supervisor.
fn waits(shared: &Shared) -> Waits {
    match shared.timings.supervisor_wait_override {
        Some(d) => Waits {
            ready: d.as_millis() as Ms,
            pr: d.as_millis() as Ms,
            turn: d.as_millis() as Ms,
        },
        None => Waits {
            ready: READY_WAIT.as_millis() as Ms,
            pr: PR_WAIT.as_millis() as Ms,
            turn: TURN_WAIT.as_millis() as Ms,
        },
    }
}

/// Ends a switch whose time is up (`supervisor.mode` with `until`): herd puts the supervisor
/// back in the mode it had before, with one `policy.tightened` by herdd. It only ever goes
/// down: a switch up is the owner's.
async fn lapse(shared: &Arc<Shared>) {
    let now = shared.now();
    let due = shared
        .store
        .read(move |v| Ok::<_, herd_store::Error>(row_of(v)?.0.end.is_some_and(|e| e.until <= now)))
        .await
        .unwrap_or(false);
    if !due {
        return;
    }
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let (row, _) = row_of(tx)?;
            let Some(end) = row.end.filter(|e| e.until <= now) else {
                return Ok(());
            };
            let to = end.back_to.min(row.mode);
            tx.set_policy(
                MODE_KEY,
                &ModeRow::plain(to).value(),
                EventDraft::new(EventKind::PolicyTightened)
                    .field("what", "supervisor")
                    .field(
                        "detail",
                        json!({"mode": to.as_str(), "from": row.mode.as_str(),
                               "why": format!("the time you gave it ended at {}",
                                              format_ms(end.until))}),
                    ),
            )?;
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

/// Puts the supervisor back on call by itself (a tightening, by herd): its own budget, a
/// lane's `[budget]` or the day's total is spent while it is on shift. One `policy.tightened` and one notice, so
/// it says so once; it stays on call until the owner puts it on shift again. When its own
/// budget is spent, the day's stop notice is counted as said too.
fn fall_back(tx: &mut herd_store::Tx<'_>, why: &str, own: bool, day: Ms) -> herd_store::Result<()> {
    // A switch with an end that goes back below on call keeps its end.
    let end = row_of(tx)?.0.end;
    tx.set_policy(
        MODE_KEY,
        &ModeRow::with_end(SupervisorMode::OnCall, end).value(),
        EventDraft::new(EventKind::PolicyTightened)
            .field("what", "supervisor")
            .field(
                "detail",
                json!({"mode": SupervisorMode::OnCall.as_str(),
                       "from": SupervisorMode::OnShift.as_str(), "why": why}),
            ),
    )?;
    if own {
        tx.count(STOPPED, day)?;
    }
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .field("kind", "supervisor")
            .field(
                "text",
                format!(
                    "herd's supervisor is back on call: {why}. {}It files nothing until you put \
                     it on shift again on the board",
                    if own {
                        "It sleeps until midnight, and signals until then are dropped. "
                    } else {
                        ""
                    }
                ),
            ),
    )?;
    Ok(())
}

/// Why the supervisor may not act on shift now, when a budget is spent: its own day's budget,
/// or a lane's `[budget]` or the day's total. The flag says whether it is its own. Before a wake that is today's
/// dollars or wakes. After one (`this`: its cost in millionths of a dollar) the wake is
/// counted with its cost, and only the dollars can be spent: the wake itself was within the
/// day's wakes.
fn spent(
    v: &herd_store::View<'_>,
    cfg: &SupervisorCfg,
    policy: Option<&herd_profile::files::PolicyToml>,
    day: Ms,
    now: Ms,
    this: Option<i64>,
) -> herd_store::Result<Option<(String, bool)>> {
    let mut t = today(v, day)?;
    let over = match this {
        Some(micros) => {
            t.wakes += 1;
            t.micros += micros;
            t.usd() >= cfg.budget()
        }
        None => t.over(cfg),
    };
    if over {
        return Ok(Some((
            format!(
                "it reached today's budget (${:.2} of ${:.2}, {} of {} wakes)",
                t.usd(),
                cfg.budget(),
                t.wakes,
                cfg.wakes()
            ),
            true,
        )));
    }
    Ok(crate::ledger::budget_over(v, policy, now)?.map(|why| (why, false)))
}

/// One supervisor pass of the rules loop: ends a switch whose time is up, then, while it is on
/// call or on shift and set up, and no wake runs, wakes it for the oldest signal that is due,
/// or drops what is due while herd is paused or the day's budget is spent. On shift with a
/// budget spent it goes back on call first ([`fall_back`]). While it posted its
/// `max_tells_per_hour` cards in the last hour, nothing wakes it: the signals wait.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    lapse(shared).await;
    let Some(cfg) = configured(profile).cloned() else {
        return;
    };
    if shared.executor().is_none() || shared.supervising.load(Ordering::SeqCst) {
        return;
    }
    let now = shared.now();
    let day = day_start(shared, now);
    let waits = waits(shared);
    let triggers = Triggers::of(&cfg);
    let known = crate::state::lock(&shared.verdicts).clone();
    let had = !known.is_empty();
    let policy = profile.policy.clone().filter(|_| profile.acked);
    let c2 = cfg.clone();
    let found = shared
        .store
        .read(move |v| {
            let (mode, since) = mode_of(v)?;
            if mode == SupervisorMode::Off {
                return Ok::<_, herd_store::Error>(None);
            }
            let back = match mode {
                SupervisorMode::OnShift => spent(v, &c2, policy.as_ref(), day, now, None)?,
                _ => None,
            };
            let due = due(v, now, since, waits, triggers, &known)?;
            let fused = tells_hour(v, now, c2.tells())?.1.is_some();
            Ok(Some((due, today(v, day)?, v.paused()?, back, fused)))
        })
        .await
        .ok()
        .flatten();
    let Some((due, t, paused, back, fused)) = found else {
        return;
    };
    if !due.verdicts.is_empty() || had {
        let mut seen = crate::state::lock(&shared.verdicts);
        seen.extend(due.verdicts);
        seen.retain(|_, x| x.at > now - 2 * 24 * HOUR);
    }
    let wakes = due.wakes;
    if let Some((why, own)) = back {
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                // Only from on shift: the owner may have switched it meanwhile.
                if mode_of(tx)?.0 != SupervisorMode::OnShift {
                    return Ok(());
                }
                fall_back(tx, &why, own, day)
            })
            .await;
    }
    if wakes.is_empty() {
        return;
    }
    let over = t.over(&cfg);
    if paused || over {
        let keys: Vec<String> = wakes.iter().map(|w| seen(&w.key)).collect();
        let budget = cfg.budget();
        let max = cfg.wakes();
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                for k in &keys {
                    tx.count(k, 0)?;
                }
                // One notice a day when the budget stops it, kept across restarts.
                if over && tx.count(STOPPED, day)? == 1 {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .field("kind", "supervisor")
                            .field(
                                "text",
                                format!(
                                    "herd's supervisor reached today's budget (${:.2} of ${budget:.2}, \
                                     {} of {max} wakes) and sleeps until midnight. Signals until \
                                     then are dropped",
                                    t.usd(),
                                    t.wakes
                                ),
                            ),
                    )?;
                }
                Ok::<_, herd_store::Error>(())
            })
            .await;
        return;
    }
    // The fuse on cards: the signals wait until it lets the supervisor wake again.
    if fused {
        return;
    }
    let Some(w) = wakes.into_iter().next() else {
        return;
    };
    shared.supervising.store(true, Ordering::SeqCst);
    let s = shared.clone();
    let policy = profile.policy.clone().filter(|_| profile.acked);
    tokio::spawn(async move {
        wake(&s, w, day, cfg, policy).await;
        s.supervising.store(false, Ordering::SeqCst);
    });
}

/// The id of the command the supervisor files for a wake: the same for the same wake, so a
/// wake recorded only after a restart files nothing twice.
fn filing_id(key: &str) -> String {
    // FNV-1a, 64 bits.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("c_sup_{h:016x}")
}

/// What the store says about a wake's subject, for [`filing`].
#[derive(Clone, Debug, Default)]
struct SubjectFacts {
    /// The wake's item, or its session's.
    item: Option<String>,
    /// A hold herd keeps on that item for the owner: the refusal's reason, and what holds it
    /// ([`parked_by`]).
    parked: Option<(&'static str, &'static str)>,
    /// The [`Held`] session the subject names, or of its item: its name.
    held: Option<String>,
    /// The harness, permission mode and model the item records (`herd item add --harness`).
    extra: Map<String, Value>,
    /// The session's name.
    session_name: Option<String>,
    /// The open `pr.ci_failed` of the item, and `session.idle_stuck` of the session, a nudge
    /// answers: checked again when it runs.
    ci_failed: Option<i64>,
    idle_stuck: Option<i64>,
}

/// The hold of an item that makes it the owner's, so the supervisor files nothing about it or
/// its sessions: a breaker's, its `[budget] item`'s, its band's or a hard stop's. Its reason
/// for the refusal (`breaker` for a breaker and a budget, as before; `band`, `hard_stop`) and
/// what holds it. A hold the owner or a caller forced, a move's and a take over's are not
/// this: a take over is [`Held`].
fn parked_by(holds: &[herd_store::model::LitHold]) -> Option<(&'static str, &'static str)> {
    let has = |src: HoldSource| holds.iter().any(|h| h.source == src.as_str());
    if has(HoldSource::Breaker) {
        Some(("breaker", "a breaker"))
    } else if has(HoldSource::Budget) {
        Some(("breaker", "its [budget] per item"))
    } else if has(HoldSource::Band) {
        Some(("band", "its band"))
    } else if has(HoldSource::HardStop) {
        Some(("hard_stop", "a hard stop"))
    } else {
        None
    }
}

fn subject_facts(v: &herd_store::View<'_>, w: &Wake) -> herd_store::Result<SubjectFacts> {
    let mut f = SubjectFacts {
        held: held(v)?.of(&w.subject).map(str::to_string),
        ..SubjectFacts::default()
    };
    let session = match &w.subject.session {
        Some(id) => v.session(id)?,
        None => None,
    };
    f.session_name = session.as_ref().and_then(|s| s.name.clone());
    f.item = w
        .subject
        .item
        .clone()
        .or_else(|| session.and_then(|s| s.item_id));
    for i in v.open_incidents()? {
        if i.kind == IncidentKind::PrCiFailed.as_str() && i.item_id.is_some() && i.item_id == f.item
        {
            f.ci_failed = Some(i.id);
        }
        if i.kind == IncidentKind::SessionIdleStuck.as_str()
            && i.session_id.is_some()
            && i.session_id == w.subject.session
        {
            f.idle_stuck = Some(i.id);
        }
    }
    if let Some(id) = &f.item {
        f.parked = parked_by(&v.lit_holds(id)?);
        if let Some(item) = v.item(id)? {
            if let Value::Object(x) = item.extra.to_value() {
                for k in ["harness", "perm", "model"] {
                    if let Some(s) = x.get(k).filter(|s| s.is_string()) {
                        f.extra.insert(k.into(), s.clone());
                    }
                }
            }
        }
    }
    Ok(f)
}

/// The kinds the supervisor files about the wake's session, not its item.
fn about_session(kind: CommandKind) -> bool {
    matches!(
        kind,
        CommandKind::SessionClose
            | CommandKind::SessionRestart
            | CommandKind::NudgeContinue
            | CommandKind::NudgeCi
    )
}

/// The command herd files for an `act` on shift, as `(kind, params)`, or why it files none
/// (`(reason, message)`): a kind of [`rights::SUPERVISOR_KINDS`], about the wake's own item or
/// session, not a [`Held`] session or its item, and not an item herd holds for the owner
/// ([`parked_by`]) or a session of it. herd builds the params itself from the item or session
/// and the supervisor's line; nothing else the answer says is kept.
fn filing(
    kind: CommandKind,
    sent: &Map<String, Value>,
    text: &str,
    w: &Wake,
    f: &SubjectFacts,
) -> Result<Map<String, Value>, (&'static str, String)> {
    if !rights::SUPERVISOR_KINDS.contains(&kind) {
        let may: Vec<&str> = rights::SUPERVISOR_KINDS
            .iter()
            .map(|k| k.as_str())
            .collect();
        return Err((
            "not_allowed",
            format!("the supervisor files only {}, never {kind}", may.join(", ")),
        ));
    }
    // Read after the program ran: the owner may have taken the session over meanwhile.
    if let Some(name) = &f.held {
        return Err((
            "held",
            format!(
                "{name} is held: herd files nothing about it or its item until it is handed \
                 back"
            ),
        ));
    }
    let named = |key: &str| sent.get(key).and_then(Value::as_str).map(str::to_string);
    let parked = || match (&f.item, f.parked) {
        (Some(item), Some((reason, by))) => Err((
            reason,
            format!("{by} handed {item} to the owner: herd files nothing about it"),
        )),
        _ => Ok(()),
    };
    let mut p = Map::new();
    if about_session(kind) {
        let Some(session) = w.subject.session.clone() else {
            return Err(("subject", "this wake is about no session".into()));
        };
        if let Some(n) = named("session") {
            if n != session && Some(&n) != f.session_name.as_ref() {
                return Err((
                    "subject",
                    format!("it may act only on the session this wake is about, not {n}"),
                ));
            }
        }
        parked()?;
        p.insert("session".into(), json!(session));
        // A nudge answers what herd sees: CI it read as failed, a stretch without progress.
        match kind {
            CommandKind::NudgeCi => match f.ci_failed {
                Some(id) => {
                    p.insert("incident".into(), json!(id));
                }
                None => {
                    return Err((
                        "no_ci_failure",
                        "herd reads no failed CI on this item's pull request".into(),
                    ))
                }
            },
            CommandKind::NudgeContinue => {
                if let Some(id) = f.idle_stuck {
                    p.insert("incident".into(), json!(id));
                }
            }
            _ => {}
        }
        return Ok(p);
    }
    let Some(item) = w.subject.item.clone() else {
        return Err(("subject", "this wake is about no item".into()));
    };
    if let Some(n) = named("item").filter(|n| n != &item) {
        return Err((
            "subject",
            format!("it may act only on the item this wake is about, not {n}"),
        ));
    }
    parked()?;
    p.insert("item".into(), json!(item));
    if kind == CommandKind::LitForce {
        let reason = named("reason")
            .map(|r| r.lines().next().unwrap_or_default().trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| text.to_string());
        let reason: String = reason.chars().take(200).collect();
        p.insert(
            "reason".into(),
            json!(format!("supervisor: {reason}")
                .chars()
                .take(200)
                .collect::<String>()),
        );
        return Ok(p);
    }
    // dispatch.next: the item, the supervisor's line as its why, and what the item records,
    // as herd's own filing has them.
    p.insert("why".into(), json!(text));
    let mut full = p.clone();
    full.extend(f.extra.clone());
    if DispatchNext::from_map(full.clone()).is_ok() {
        Ok(full)
    } else {
        Ok(p)
    }
}

/// Files the command of an `act` on shift, as actor `supervisor` through the normal submit
/// path: the act check and `decide()` with the owner's levels, the deny list and the caps. The
/// answer for `supervisor.decided`: what was filed and how it stands, or why nothing was.
async fn file(
    shared: &Arc<Shared>,
    w: &Wake,
    kind: CommandKind,
    sent: &Map<String, Value>,
    text: &str,
    ttl_h: u32,
) -> Value {
    let w2 = w.clone();
    let facts = shared
        .store
        .read(move |v| subject_facts(v, &w2))
        .await
        .unwrap_or_default();
    let params = match filing(kind, sent, text, w, &facts) {
        Ok(p) => p,
        Err((reason, message)) => {
            return json!({"kind": kind.as_str(), "filed": false, "reason": reason,
                          "message": message});
        }
    };
    let expires_at = (kind.class() == CommandClass::Act)
        .then(|| format_ms(shared.now() + i64::from(ttl_h) * 3_600_000));
    let p = CmdSubmitParams {
        id: filing_id(&w.key),
        kind: kind.as_str().to_string(),
        params: params.clone(),
        expires_at,
        wait_ms: None,
        dry_run: false,
    };
    match crate::submit::submit(shared, &Caller::supervisor(), p, None).await {
        Ok(v) => {
            let c = &v["command"];
            json!({"kind": kind.as_str(), "filed": true, "params": params,
                   "command": c["id"], "status": c["status"], "reason": c["reason"]})
        }
        Err(e) => json!({"kind": kind.as_str(), "filed": false, "params": params,
                         "reason": e.detail.get("reason").cloned()
                             .unwrap_or_else(|| json!(e.code.as_str())),
                         "message": e.message}),
    }
}

/// One line about what came of an `act` on shift, for its card and the brief.
pub(crate) fn outcome_line(o: &Value) -> String {
    let kind = o["kind"].as_str().unwrap_or("a command");
    if o["filed"] != true {
        let why = o["message"]
            .as_str()
            .or(o["reason"].as_str())
            .unwrap_or("it was not allowed");
        return format!("herd did not file {kind}: {why}");
    }
    match o["status"].as_str().unwrap_or_default() {
        "suggested" => format!("{kind} waits for you"),
        "observed" => format!("{kind} was only recorded (its level is observe)"),
        "refused" => format!(
            "{kind} was refused ({})",
            o["reason"].as_str().unwrap_or("refused")
        ),
        "approved" | "running" | "done" => format!("{kind} ran without you"),
        s => format!("{kind} is {s}"),
    }
}

/// Wakes the supervisor once for `w` and records what came of it in one transaction, as
/// actor `supervisor`: the meter, the signal counted as seen, one `supervisor.decided`, and
/// for `tell` and `act` the card. On shift an `act` that names a kind is first filed as a
/// command ([`file`]); it gets a card of its own only when herd filed nothing or refused it.
/// A wake whose cost spends a budget files nothing, and the next pass puts the supervisor back
/// on call. A wake that runs while the owner switches the supervisor off, or takes its session
/// over, still records its decision, and posts no card. When herdd stops meanwhile nothing is recorded, and the signal wakes it
/// again after the restart.
async fn wake(
    shared: &Arc<Shared>,
    w: Wake,
    day: Ms,
    cfg: SupervisorCfg,
    policy: Option<herd_profile::files::PolicyToml>,
) {
    let Some(exec) = shared.executor().cloned() else {
        return;
    };
    let w2 = w.clone();
    let c2 = cfg.clone();
    let built = shared.store.read(move |v| input(v, &w2, day, &c2)).await;
    let Ok(input) = built else {
        return;
    };
    let started = shared.now();
    let got = exec.supervise(w.key.clone(), input).await;
    if shared.stopping.load(Ordering::SeqCst) {
        return;
    }
    let ms = shared.now() - started;
    let (answer, error, why, cost) = match got {
        Supervised::Stopped | Supervised::Off => return,
        Supervised::Answer { answer, cost_usd } => (Some(answer), None, String::new(), cost_usd),
        Supervised::Failed {
            error,
            why,
            cost_usd,
        } => (None, Some(error), why, cost_usd),
    };
    let micros = cost.map(|c| (c * 1_000_000.0).round() as i64).unwrap_or(0);
    // On shift, an act that names a kind is filed, unless this wake spent a budget.
    let now = shared.now();
    let pol = policy.clone();
    let c3 = cfg.clone();
    let (mode, back) = shared
        .store
        .read(move |v| {
            let (mode, _) = mode_of(v)?;
            let back = match mode {
                // With this wake's cost; the wake itself was within the day's wakes.
                SupervisorMode::OnShift => spent(v, &c3, pol.as_ref(), day, now, Some(micros))?,
                _ => None,
            };
            Ok::<_, herd_store::Error>((mode, back))
        })
        .await
        .unwrap_or((SupervisorMode::Off, None));
    let act = answer
        .as_ref()
        .filter(|a| a.decision == SupervisorDecision::Act)
        .and_then(|a| {
            Some((
                a.kind?,
                a.params.clone().unwrap_or_default(),
                a.text.clone(),
            ))
        });
    let mut outcome: Option<Value> = None;
    if let (SupervisorMode::OnShift, Some((kind, params, text))) = (mode, act) {
        outcome = Some(match &back {
            Some((why, _)) => json!({"kind": kind.as_str(), "filed": false, "reason": "budget",
                                     "message": why}),
            None => {
                // A card waits as long as any suggestion of a rule.
                let ttl_h = shared
                    .profile()
                    .profile
                    .as_ref()
                    .map(|p| p.watch.suggestion_ttl_h)
                    .unwrap_or(8);
                file(shared, &w, kind, &params, &text, ttl_h).await
            }
        });
    }
    let (rec, err) = (w.clone(), error.clone());
    let reason = why.clone();
    let _ = shared
        .store
        .write(Origin::supervisor(), move |tx| {
            let (mode, _) = mode_of(tx)?;
            tx.count_by(WAKES, day, 1)?;
            // Its cost is herd's own spend in the ledger, and its meter.
            let ran = crate::ledger::ran(err.as_deref());
            crate::ledger::count_call(tx, crate::ledger::Own::Supervisor, day, ran, cost)?;
            tx.count(&seen(&rec.key), 0)?;
            let filed = outcome.as_ref().is_some_and(|o| o["filed"] == true);
            if filed {
                tx.count(FILED, day)?;
            }
            let decision = answer.as_ref().map(|a| a.decision);
            let mut e = EventDraft::new(EventKind::SupervisorDecided)
                .subject(rec.subject.clone())
                .field("signal", rec.signal)
                .field("key", rec.key.as_str())
                .field("why", rec.why.as_str())
                .field("decision", decision.map(SupervisorDecision::as_str))
                .field("mode", mode.as_str())
                .field("ms", ms)
                .field("cost_usd", cost);
            if let Some(a) = &answer {
                e = e.field("text", a.text.as_str());
                if let Some(c) = &a.command {
                    e = e.field("command", c.as_str());
                }
            }
            if let Some(o) = &outcome {
                e = e.field("filed", o.clone());
            }
            if let Some(error) = &err {
                e = e
                    .field("error", error.as_str())
                    .field("reason", reason.as_str());
            }
            tx.append_event(e)?;
            // A card for a tell or an act, unless the act's command is on the board already:
            // it runs, waits for the owner as a card of its own, or was only recorded. None
            // about a session that was taken over while the program ran.
            let shown = outcome
                .as_ref()
                .is_some_and(|o| o["filed"] == true && o["status"] != "refused");
            let quiet = held(tx)?.of(&rec.subject).is_some();
            let card = answer.filter(|a| {
                matches!(
                    a.decision,
                    SupervisorDecision::Tell | SupervisorDecision::Act
                ) && mode != SupervisorMode::Off
                    && !shown
                    && !quiet
            });
            // The fuse counts each card it puts in front of the owner: its own, or a command
            // it filed that waits for the owner's click.
            let waits = outcome
                .as_ref()
                .is_some_and(|o| o["filed"] == true && o["status"] == "suggested");
            if card.is_some() || waits {
                tx.count(TELLS, now)?;
            }
            if let Some(a) = card {
                let text = match &outcome {
                    Some(o) => format!("herd's supervisor: {} ({})", a.text, outcome_line(o)),
                    None => format!("herd's supervisor: {}", a.text),
                };
                let mut n = EventDraft::new(EventKind::NoticeRaised)
                    .subject(rec.subject.clone())
                    .field("kind", "supervisor")
                    .field("decision", a.decision.as_str())
                    .field("text", text);
                if let Some(c) = &a.command {
                    n = n.field("command", c.as_str());
                }
                tx.append_event(n)?;
            }
            Ok::<_, herd_store::Error>(())
        })
        .await;
    if let Some(error) = error {
        shared
            .notice_once(
                &format!("supervisor:{error}"),
                "supervisor",
                format!(
                    "herd's supervisor gave no answer ({why}), so it posted nothing for this \
                     wake. Its output is in log/supervisor.log"
                ),
            )
            .await;
    }
}

/// How far back a shift's summary reaches, at most.
const SUMMARY_WINDOW: Ms = 24 * HOUR;

/// Calls `each` with every event of `kind` from `since` on, oldest first.
fn each_event(
    v: &herd_store::View<'_>,
    kind: EventKind,
    since: Ms,
    session: Option<&str>,
    mut each: impl FnMut(&herd_store::model::Event) -> bool,
) -> herd_store::Result<()> {
    let Some(first) = crate::digest::first_seq(v, since)? else {
        return Ok(());
    };
    let epoch = v.head()?.epoch;
    let mut q = EventQuery::since(Since::Cursor(Cursor {
        epoch,
        seq: first - 1,
    }))
    .limit(EventQuery::MAX_LIMIT)
    .filter(EventFilter {
        kinds: vec![kind.as_str().to_string()],
        session: session.map(str::to_string),
        ..EventFilter::default()
    });
    loop {
        let page = v.events(&q)?;
        for e in &page.events {
            if !each(e) {
                return Ok(());
            }
        }
        if !page.more {
            return Ok(());
        }
        q = EventQuery::after(page.next)
            .limit(EventQuery::MAX_LIMIT)
            .filter(q.filter.clone());
    }
}

/// The summary of a shift, when one is due: the supervisor is not on shift, and it woke on
/// shift since the last summary (at most [`SUMMARY_WINDOW`] back). What it holds: the wakes
/// and their span, the cards, what herd filed for it and how each stands now, what it filed
/// nothing for and why, and what waits for the owner now. `None` after a quiet shift.
pub(crate) fn summary(v: &herd_store::View<'_>, now: Ms) -> herd_store::Result<Option<Value>> {
    if mode_of(v)?.0 == SupervisorMode::OnShift {
        return Ok(None);
    }
    let last = v.counter_latest(SUMMED)?.map(|(at, _)| at);
    let since = last.map_or(now - SUMMARY_WINDOW, |l| (l + 1).max(now - SUMMARY_WINDOW));
    let (mut wakes, mut cards) = (0_i64, 0_i64);
    let (mut from, mut to) = (None, 0);
    let mut commands: Vec<String> = Vec::new();
    let mut skipped: Map<String, Value> = Map::new();
    each_event(v, EventKind::SupervisorDecided, since, None, |e| {
        let p = e.payload.to_value();
        if e.ts < since || p["mode"] != SupervisorMode::OnShift.as_str() {
            return true;
        }
        wakes += 1;
        from.get_or_insert(e.ts);
        to = e.ts;
        let filed = &p["filed"];
        if matches!(p["decision"].as_str(), Some("tell" | "act"))
            && !(filed["filed"] == true && filed["status"] != "refused")
        {
            cards += 1;
        }
        if filed["filed"] == true {
            if let Some(id) = filed["command"].as_str() {
                commands.push(id.to_string());
            }
        } else if let Some(reason) = filed["reason"].as_str() {
            let n = skipped.get(reason).and_then(Value::as_i64).unwrap_or(0);
            skipped.insert(reason.to_string(), json!(n + 1));
        }
        true
    })?;
    let Some(from) = from else {
        return Ok(None);
    };
    let (mut ran, mut waiting, mut refused, mut failed, mut other) = (0, 0, 0, 0, 0);
    for id in &commands {
        match v.command(id)?.map(|c| c.status) {
            Some(CommandStatus::Approved | CommandStatus::Running | CommandStatus::Done) => {
                ran += 1
            }
            Some(CommandStatus::Suggested) => waiting += 1,
            Some(CommandStatus::Refused) => refused += 1,
            Some(CommandStatus::Failed | CommandStatus::Unknown) => failed += 1,
            _ => other += 1,
        }
    }
    let questions = v
        .open_incidents()?
        .iter()
        .filter(|i| {
            i.kind == IncidentKind::SessionBlocked.as_str() && i.source_is(IncidentSource::Ask)
        })
        .count();
    let mut held_items: Vec<String> = v
        .lit_holds_all()?
        .into_iter()
        .filter(|h| parked_by(std::slice::from_ref(h)).is_some())
        .map(|h| h.item_id)
        .collect();
    held_items.sort();
    held_items.dedup();
    Ok(Some(json!({
        "from": format_ms(from),
        "to": format_ms(to),
        "wakes": wakes,
        "cards": cards,
        "filed": {"ran": ran, "waiting": waiting, "refused": refused, "failed": failed,
                  "other": other},
        "not_filed": skipped,
        "needs_you": {"commands": waiting, "questions": questions, "held": held_items},
    })))
}

/// The local `HH:MM` of `t`.
fn local_hhmm(zone: &dyn herd_store::inject::LocalZone, t: Ms) -> String {
    let at = format_ms(t + i64::from(zone.offset_s(t)) * 1000);
    at[11..16].to_string()
}

/// The summary's card: a few short sentences.
pub(crate) fn summary_text(b: &Value, hhmm: &dyn Fn(Ms) -> String) -> String {
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let at = |v: &Value| {
        v.as_str()
            .and_then(|s| herd_protocol::parse_ms(s).ok())
            .map(hhmm)
            .unwrap_or_default()
    };
    let plural = |k: i64, one: &str, many: &str| {
        if k == 1 {
            format!("1 {one}")
        } else {
            format!("{k} {many}")
        }
    };
    let mut out = vec![format!(
        "While you were away, herd's supervisor woke {} on shift ({} to {}) and posted {}.",
        plural(n(&b["wakes"]), "time", "times"),
        at(&b["from"]),
        at(&b["to"]),
        plural(n(&b["cards"]), "card", "cards"),
    )];
    let f = &b["filed"];
    let total: i64 = ["ran", "waiting", "refused", "failed", "other"]
        .iter()
        .map(|k| n(&f[*k]))
        .sum();
    if total > 0 {
        let mut parts = Vec::new();
        for (k, words) in [
            ("ran", "ran"),
            ("waiting", "wait for you"),
            ("refused", "were refused"),
            ("failed", "failed"),
            ("other", "expired or were dismissed"),
        ] {
            if n(&f[k]) > 0 {
                parts.push(format!("{} {words}", n(&f[k])));
            }
        }
        out.push(format!(
            "It filed {}: {}.",
            plural(total, "command", "commands"),
            parts.join(", ")
        ));
    }
    if let Some(skipped) = b["not_filed"].as_object().filter(|m| !m.is_empty()) {
        let k: i64 = skipped.values().map(n).sum();
        let why: Vec<String> = skipped
            .iter()
            .map(|(r, c)| format!("{r} {}", n(c)))
            .collect();
        out.push(format!(
            "herd filed nothing for {} ({}).",
            plural(k, "act", "acts"),
            why.join(", ")
        ));
    }
    let y = &b["needs_you"];
    let mut needs = Vec::new();
    if n(&y["commands"]) > 0 {
        needs.push(plural(n(&y["commands"]), "command", "commands"));
    }
    if n(&y["questions"]) > 0 {
        needs.push(plural(n(&y["questions"]), "question", "questions"));
    }
    if let Some(items) = y["held"].as_array().filter(|a| !a.is_empty()) {
        let names: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
        needs.push(format!("held for you: {}", names.join(", ")));
    }
    if needs.is_empty() {
        out.push("Nothing waits for you.".into());
    } else {
        out.push(format!("Waiting for you: {}.", needs.join("; ")));
    }
    out.join(" ")
}

/// The owner is back: the board's `presence.here` after a shift ended (it opens, its tab comes
/// back, or the owner clicks, types or scrolls in it), or the owner's own switch of the
/// supervisor on the board. Posts the shift's summary when one is due ([`summary`]), once: a
/// `notice.raised` of kind `shift` by herdd, with its figures as `shift`.
pub(crate) async fn owner_back(shared: &Arc<Shared>) {
    let now = shared.now();
    let due = shared.store.read(move |v| summary(v, now)).await;
    if !matches!(due, Ok(Some(_))) {
        return;
    }
    let zone = shared.zone.clone();
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let Some(b) = summary(tx, now)? else {
                return Ok(());
            };
            let text = summary_text(&b, &|t| local_hhmm(zone.as_ref(), t));
            tx.count(SUMMED, now)?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "shift")
                    .field("text", text)
                    .field("shift", b),
            )?;
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(budget: f64, wakes: u32) -> SupervisorCfg {
        SupervisorCfg {
            argv: vec!["/bin/true".into()],
            timeout_s: None,
            budget_usd: Some(budget),
            max_wakes: Some(wakes),
            max_tells_per_hour: None,
            wake_on: vec![],
        }
    }

    fn wake(item: Option<&str>, session: Option<&str>) -> Wake {
        Wake {
            signal: "needs_user",
            key: "needs_user:7".into(),
            at: 0,
            why: String::new(),
            subject: Subject {
                plan: Some("demo".into()),
                item: item.map(str::to_string),
                session: session.map(str::to_string),
            },
        }
    }

    #[test]
    fn it_files_only_its_kinds_about_its_own_wake() {
        let w = wake(Some("demo/3b"), Some("s_1"));
        let f = SubjectFacts {
            session_name: Some("demo-3b".into()),
            ..SubjectFacts::default()
        };
        let p = |v: Value| v.as_object().cloned().unwrap();
        // Never a kind off the list, a loosening least of all.
        for k in [
            CommandKind::PrMerge,
            CommandKind::GrantCreate,
            CommandKind::SupervisorMode,
            CommandKind::LitClear,
            CommandKind::SessionStart,
        ] {
            let e = filing(k, &Map::new(), "x", &w, &f).unwrap_err();
            assert_eq!(e.0, "not_allowed", "{k}");
        }
        // Its own session, by id or name, and nothing else it sent.
        let close = filing(
            CommandKind::SessionClose,
            &p(json!({"session": "demo-3b", "force": true})),
            "stop it",
            &w,
            &f,
        )
        .unwrap();
        assert_eq!(Value::Object(close), json!({"session": "s_1"}));
        let other = filing(
            CommandKind::SessionClose,
            &p(json!({"session": "s_2"})),
            "stop it",
            &w,
            &f,
        );
        assert_eq!(other.unwrap_err().0, "subject");
        let other = filing(
            CommandKind::DispatchNext,
            &p(json!({"item": "demo/9"})),
            "go",
            &w,
            &f,
        );
        assert_eq!(other.unwrap_err().0, "subject");
        assert_eq!(
            filing(
                CommandKind::SessionClose,
                &Map::new(),
                "x",
                &wake(Some("demo/3b"), None),
                &f
            )
            .unwrap_err()
            .0,
            "subject"
        );
        // The hold names the supervisor's line; the start carries it as its why.
        let force = filing(CommandKind::LitForce, &Map::new(), "risky", &w, &f).unwrap();
        assert_eq!(
            Value::Object(force),
            json!({"item": "demo/3b", "reason": "supervisor: risky"})
        );
        let start = filing(CommandKind::DispatchNext, &Map::new(), "go", &w, &f).unwrap();
        assert_eq!(
            Value::Object(start),
            json!({"item": "demo/3b", "why": "go"})
        );
        // The new kinds take the wake's session, and nothing else it sent.
        let ci = SubjectFacts {
            ci_failed: Some(5),
            ..f.clone()
        };
        for k in [
            CommandKind::SessionRestart,
            CommandKind::NudgeContinue,
            CommandKind::NudgeCi,
        ] {
            let p2 = filing(k, &p(json!({"session": "s_1", "text": "go"})), "x", &w, &ci);
            let mut want = json!({"session": "s_1"});
            if k == CommandKind::NudgeCi {
                want["incident"] = json!(5);
            }
            assert_eq!(Value::Object(p2.unwrap()), want, "{k}");
            let e = filing(k, &p(json!({"session": "s_9"})), "x", &w, &ci).unwrap_err();
            assert_eq!(e.0, "subject", "{k}");
        }
        // A nudge about CI needs CI herd read as failed; one to carry on answers the open
        // stretch without progress, when there is one.
        let e = filing(CommandKind::NudgeCi, &Map::new(), "x", &w, &f).unwrap_err();
        assert_eq!(e.0, "no_ci_failure");
        let stuck = SubjectFacts {
            idle_stuck: Some(9),
            ..f.clone()
        };
        let go = filing(CommandKind::NudgeContinue, &Map::new(), "x", &w, &stuck).unwrap();
        assert_eq!(Value::Object(go), json!({"session": "s_1", "incident": 9}));
        // An item herd holds for the owner is the owner's, and so are its sessions: a
        // breaker's or its budget's hold (`breaker`), its band's or a hard stop's.
        let item = SubjectFacts {
            item: Some("demo/3b".into()),
            ..f.clone()
        };
        let holds = |source: HoldSource| {
            parked_by(&[herd_store::model::LitHold {
                item_id: "demo/3b".into(),
                source: source.as_str().into(),
                holder: String::new(),
                reason: String::new(),
                by_kind: String::new(),
                by_id: String::new(),
                made_at: 0,
                cause_seq: 0,
            }])
        };
        for (source, reason, by) in [
            (HoldSource::Breaker, "breaker", "a breaker handed demo/3b"),
            (
                HoldSource::Budget,
                "breaker",
                "its [budget] per item handed demo/3b",
            ),
            (HoldSource::Band, "band", "its band handed demo/3b"),
            (
                HoldSource::HardStop,
                "hard_stop",
                "a hard stop handed demo/3b",
            ),
        ] {
            let parked = SubjectFacts {
                parked: holds(source),
                ..item.clone()
            };
            for k in rights::SUPERVISOR_KINDS {
                let e = filing(k, &Map::new(), "x", &w, &parked).unwrap_err();
                assert_eq!(e.0, reason, "{k} {source:?}");
                assert!(e.1.starts_with(by), "{e:?}");
            }
        }
        // A hold the owner forced, or a move's, is not one of these.
        assert_eq!(holds(HoldSource::Force), None);
        assert_eq!(holds(HoldSource::Move), None);
        // So is a session that is held, and its item: nothing of the three is filed.
        let held = SubjectFacts {
            held: Some("demo-3b".into()),
            ..f.clone()
        };
        for k in rights::SUPERVISOR_KINDS {
            let e = filing(k, &Map::new(), "x", &w, &held).unwrap_err();
            assert_eq!(e.0, "held", "{k}");
        }
        // The command id is one per wake, and a valid one.
        assert_eq!(filing_id("needs_user:7"), filing_id("needs_user:7"));
        assert_ne!(filing_id("needs_user:7"), filing_id("needs_user:8"));
        assert!(herd_protocol::ids::command_id(&filing_id("ready_idle:demo/3a@1")).is_ok());
    }

    /// A session that is held, and its item, wake nothing until the hand back: if the filter
    /// let them through, the supervisor would be woken about a pane the owner is typing in,
    /// and on shift could file a close or a start about it.
    #[test]
    fn a_held_session_and_its_item_wake_nothing_until_handed_back() {
        use herd_protocol::{DoneRule, Role};
        use herd_store::model::{NewItem, NewPlan, NewSession};
        use herd_store::{OpenOptions, Store};

        let dir = herd_testkit::test_dir();
        let (store, _) = Store::open(OpenOptions::new(
            dir.path().join("herd.db"),
            "7f3a9c21",
            "example",
        ))
        .unwrap();
        // A worker of demo/3b asks the owner something, and a breaker holds its item.
        let worker = store
            .write(Origin::herdd(), |tx| {
                tx.create_plan(
                    NewPlan::new("demo", "Demo plan"),
                    EventDraft::new(EventKind::PlanRegistered),
                )?;
                tx.create_item(NewItem::new("demo", "3b", DoneRule::Manual))?;
                let mut new = NewSession::new("claude", Some(Role::Worker));
                new.plan_id = Some("demo".into());
                new.item_id = Some("demo/3b".into());
                new.name = Some("w-3b".into());
                let s = tx.create_session(new)?;
                tx.bind_session(&s.id, "t1", "w1:p1", false)?;
                tx.open_incident(
                    IncidentKind::SessionBlocked,
                    &format!("session:{}", s.id),
                    "q1",
                    Subject::default(),
                    IncidentSource::Ask,
                )?;
                tx.hold_lit(
                    "demo/3b",
                    HoldSource::Breaker,
                    &Origin::herdd().actor,
                    "breaker on session.no_progress: no progress",
                )?;
                Ok::<_, herd_store::Error>(s.id)
            })
            .wait()
            .unwrap();
        let signals = || {
            let mut out: Vec<&'static str> = store
                .read(|v| {
                    due(
                        v,
                        0,
                        0,
                        Waits::default(),
                        Triggers::default(),
                        &HashMap::new(),
                    )
                })
                .wait()
                .unwrap()
                .wakes
                .into_iter()
                .map(|w| w.signal)
                .collect();
            out.sort();
            out
        };
        let write = |what: &'static str| {
            let id = worker.clone();
            store
                .write(Origin::owner(), move |tx| match what {
                    "take" => tx.take_over(&id, &Origin::owner().actor, None).map(drop),
                    "restored" => tx.hold_restored(&id, "t1", "outside its sandbox").map(drop),
                    _ => tx.hand_back(&id, None).map(drop),
                })
                .wait()
                .unwrap()
        };
        assert_eq!(signals(), ["breaker", "needs_user"]);
        write("take");
        assert!(
            signals().is_empty(),
            "nothing about a session the owner holds"
        );
        let h = store.read(held).wait().unwrap();
        assert_eq!(h.of(&Subject::session(worker.clone())), Some("w-3b"));
        assert_eq!(
            h.of(&Subject::plan("demo".to_string()).with_item("demo/3b".to_string())),
            Some("w-3b"),
            "nor about its item"
        );
        assert_eq!(h.of(&Subject::plan("demo".to_string())), None);
        // Handed back, the signals that still stand count again: they were not used up.
        write("back");
        assert_eq!(signals(), ["breaker", "needs_user"]);
        // herd's own hold of a restored session keeps the supervisor away as well.
        write("restored");
        assert!(signals().is_empty());
    }

    #[test]
    fn a_switch_with_an_end_reads_back_and_only_ever_goes_down() {
        use SupervisorMode::*;
        assert_eq!(ModeRow::parse("on_call"), ModeRow::plain(OnCall));
        assert_eq!(ModeRow::parse("not a mode"), ModeRow::plain(Off));
        let end = End {
            until: 1_000,
            back_to: OnCall,
        };
        let row = ModeRow::with_end(OnShift, Some(end));
        assert_eq!(ModeRow::parse(&row.value()), row);
        assert_eq!(row.end, Some(end));
        // An end that goes back up, or nowhere, is no end.
        assert_eq!(ModeRow::with_end(OnCall, Some(end)).end, None);
        assert_eq!(ModeRow::with_end(OnCall, Some(end)).value(), "on_call");
        // A row a newer build wrote with an end this one can't read keeps its mode.
        assert_eq!(
            ModeRow::parse(r#"{"mode":"on_shift","until":"soon"}"#),
            ModeRow::plain(OnShift)
        );
    }

    #[test]
    fn the_packet_keeps_a_bounded_summary_of_the_pull_request() {
        let pr = herd_forge::PrRef {
            owner: "example-org".into(),
            name: "app".into(),
            number: 14,
        };
        let failed: Vec<String> = (0..30).map(|i| format!("check-{i}")).collect();
        let files: Vec<String> = (0..100).map(|i| format!("src/{i}.rs")).collect();
        let snap = json!({
            "state": "open", "draft": false, "head": "abc123", "base": "main",
            "checks": {"state": "failure", "failed": failed, "pending": [],
                       "sha": "abc123", "error": "x".repeat(500)},
            "additions": 10, "deletions": 2, "files": files, "files_total": 140,
        });
        let s = pr_summary(&pr, &snap, 0);
        assert_eq!(s["repo"], "example-org/app");
        assert_eq!(s["head"], "abc123");
        assert_eq!(s["ci"]["failed"].as_array().unwrap().len(), PACKET_NAMES);
        assert_eq!(s["ci"]["failed_total"], 30);
        assert_eq!(
            s["ci"]["error"].as_str().unwrap().chars().count(),
            PACKET_ERROR_MAX
        );
        assert_eq!(s["diff"]["files"], 140);
        assert_eq!(s["diff"]["paths"].as_array().unwrap().len(), PACKET_PATHS);
        // A read without checks or files says so: null, not none.
        let s = pr_summary(&pr, &json!({"state": "open"}), 0);
        assert!(s["ci"].is_null() && s["diff"]["files"].is_null(), "{s}");
    }

    #[test]
    fn the_shift_summary_says_what_happened_and_what_waits() {
        let b = json!({
            "from": "2026-12-20T23:10:00Z", "to": "2026-12-21T05:40:00Z",
            "wakes": 5, "cards": 1,
            "filed": {"ran": 2, "waiting": 1, "refused": 0, "failed": 0, "other": 0},
            "not_filed": {"held": 1},
            "needs_you": {"commands": 1, "questions": 0, "held": ["demo/3b"]},
        });
        let t = summary_text(&b, &|t| format_ms(t)[11..16].to_string());
        assert_eq!(
            t,
            "While you were away, herd's supervisor woke 5 times on shift (23:10 to 05:40) and \
             posted 1 card. It filed 3 commands: 2 ran, 1 wait for you. herd filed nothing for \
             1 act (held 1). Waiting for you: 1 command; held for you: demo/3b."
        );
    }

    #[test]
    fn the_budget_is_spent_by_dollars_or_by_wakes() {
        let c = cfg(2.0, 40);
        assert!(!Today {
            wakes: 39,
            micros: 1_999_999
        }
        .over(&c));
        assert!(Today {
            wakes: 40,
            micros: 0
        }
        .over(&c));
        assert!(Today {
            wakes: 1,
            micros: 2_000_000
        }
        .over(&c));
    }
}

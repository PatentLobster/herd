//! `plan.import` (data.md section 10): the store side of an import. The caller reads the
//! notes and maps them; this module decides, in the command's transaction, what each part
//! becomes: an item that does not exist is created in its state with its times; one that
//! exists is left unchanged and listed as skipped with the fields that differ, or, with
//! `overwrite`, gets the mapped columns replaced (its state only while it has no event after
//! its import). Sessions arrive `lost`, deduplicated by their harness session id; reports are
//! deduplicated by item, body and time, so a re-run and a plan split over several commands
//! write each one once. Everything is listed in the command's result and in `plan.imported`.
//!
//! An overwrite may replace an item's repository, and an item's lane follows its repository
//! (profile.md section 3, "Lanes"). Unless the owner filed the import on the board, an item
//! the overwrite lands in a lane it was not in is forced Lit ([`MoveGuard`]), as for
//! `item.set`: approving the record does not put the item under that lane's switch.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use herd_profile::rights;
use herd_protocol::kinds::{ImportItem, ImportSession, PlanImport};
use herd_protocol::{
    parse_ms, CommandKind, DoneRule, ErrorBody, ErrorCode, EventKind, ItemState, Ms, Role,
    SessionState, Since,
};
use herd_store::model::{
    Actor, Command, Decided, EventDraft, EventFilter, EventQuery, ImportedItem, Item, ItemPatch,
    NewCommand, NewItem, NewPlan, NewSession, PlanPatch, Subject,
};
use herd_store::Tx;
use serde_json::{json, Map, Value};

use crate::lanes::MoveGuard;
use crate::submit::RecErr;
use crate::wire::Caller;

/// The harness every v1 session ran (data.md section 10).
const V1_HARNESS: &str = "claude";

/// What an existing item gets from an import with `overwrite`.
struct Overwrite {
    patch: ItemPatch,
    state: Option<(ItemState, Option<ItemState>)>,
    /// Every overwritten field with its old value.
    old: Map<String, Value>,
    /// The lane the new repository lands the item in, when it was not in that lane.
    lane: Option<String>,
}

/// The decisions of one `plan.import`, made from reads before anything is written.
#[derive(Default)]
struct Planned {
    plan_exists: bool,
    plan_patch: PlanPatch,
    plan_old: Map<String, Value>,
    /// Indexes into `items` of the items to create.
    create: Vec<usize>,
    overwrite: Vec<(usize, Overwrite)>,
    skipped_items: Vec<Value>,
    /// Indexes into `sessions` of the rows to create, with the id each gets.
    sessions: Vec<(usize, String)>,
    skipped_sessions: Vec<Value>,
    /// The planner row created now, if any.
    planner: Option<String>,
    /// Indexes into `reports` of the reports to store, with their time.
    reports: Vec<(usize, Option<Ms>)>,
    skipped_reports: usize,
    notes: Vec<String>,
}

fn not_found(what: &str, key: &str) -> RecErr {
    RecErr::Body(ErrorBody::new(ErrorCode::NotFound, format!("no {what} {key}")).detail(what, key))
}

fn ms(s: &Option<String>) -> Option<Ms> {
    s.as_deref().and_then(|t| parse_ms(t).ok())
}

/// The mapped fields of an existing item that differ from the import, each with its stored
/// value: title, repo, ticket, branch, pr, note_path, state (with blocked_from), and every
/// `extra` key the import names.
fn differs(row: &Item, i: &ImportItem) -> Map<String, Value> {
    let mut d = Map::new();
    let mut put = |name: &str, old: Value, new: Value| {
        if old != new {
            d.insert(name.to_string(), old);
        }
    };
    put("title", json!(row.title), json!(i.title));
    put("repo", json!(row.repo), json!(i.repo));
    put("ticket", json!(row.ticket), json!(i.ticket));
    put("branch", json!(row.branch), json!(i.branch));
    put("pr", json!(row.pr_number), json!(i.pr_number));
    put("note_path", json!(row.note_path), json!(i.note_path));
    put("state", json!(row.state.as_str()), json!(i.state.as_str()));
    put(
        "blocked_from",
        json!(row.blocked_from.map(ItemState::as_str)),
        json!(i.blocked_from.map(ItemState::as_str)),
    );
    let extra = match row.extra.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (k, v) in &i.extra {
        let old = extra.get(k).cloned().unwrap_or(Value::Null);
        if &old != v {
            d.insert(format!("extra.{k}"), old);
        }
    }
    d
}

/// Whether the item has an event that no `plan.import` made: something happened to it after
/// its import, so an overwrite keeps its state and sessions.
fn touched_after_import(tx: &Tx<'_>, item: &str) -> herd_store::Result<bool> {
    let mut kinds: HashMap<String, bool> = HashMap::new();
    let mut q = EventQuery::since(Since::Zero)
        .limit(EventQuery::MAX_LIMIT)
        .filter(EventFilter {
            item: Some(item.to_string()),
            ..EventFilter::default()
        });
    loop {
        let page = tx.events(&q)?;
        for e in &page.events {
            let Some(cause) = &e.cause else {
                return Ok(true);
            };
            let by_import = match kinds.get(cause) {
                Some(b) => *b,
                None => {
                    let b = tx
                        .command(cause)?
                        .is_some_and(|c| c.kind == CommandKind::PlanImport.as_str());
                    kinds.insert(cause.clone(), b);
                    b
                }
            };
            if !by_import {
                return Ok(true);
            }
        }
        if !page.more {
            return Ok(false);
        }
        q = EventQuery::after(page.next)
            .limit(EventQuery::MAX_LIMIT)
            .filter(q.filter.clone());
    }
}

fn plan_of(tx: &mut Tx<'_>, p: &PlanImport, guard: &MoveGuard) -> Result<Planned, RecErr> {
    let plan_id = p.plan.id.as_str();
    let mut out = Planned {
        notes: p.unmapped.clone(),
        ..Planned::default()
    };
    let existing = tx.plan(plan_id)?;
    out.plan_exists = existing.is_some();
    if let (Some(row), true) = (&existing, p.overwrite) {
        if row.title != p.plan.title {
            out.plan_old.insert("title".into(), json!(row.title));
            out.plan_patch.title = Some(p.plan.title.clone());
        }
        if row.source_kind != p.plan.source_kind.as_str() {
            out.plan_old
                .insert("source_kind".into(), json!(row.source_kind));
            out.plan_patch.source_kind = Some(p.plan.source_kind);
        }
        if row.source_ref != p.plan.source_ref {
            out.plan_old
                .insert("source_ref".into(), json!(row.source_ref));
            out.plan_patch.source_ref = Some(p.plan.source_ref.clone());
        }
    }
    // Items: created when missing; skipped, or overwritten, when they exist.
    let mut created_keys = BTreeSet::new();
    let mut session_ok_keys = BTreeSet::new();
    for (n, i) in p.items.iter().enumerate() {
        let id = format!("{plan_id}/{}", i.key);
        match tx.item(&id)? {
            None => {
                out.create.push(n);
                created_keys.insert(i.key.clone());
                session_ok_keys.insert(i.key.clone());
            }
            Some(row) => {
                let d = differs(&row, i);
                if !p.overwrite {
                    let fields: Vec<&String> = d.keys().collect();
                    out.skipped_items
                        .push(json!({"key": i.key, "exists": id, "differs": fields}));
                    continue;
                }
                let touched = touched_after_import(tx, &id)?;
                let mut patch = ItemPatch::default();
                let mut old = Map::new();
                for (field, was) in &d {
                    match field.as_str() {
                        "title" => patch.title = Some(i.title.clone()),
                        "repo" => patch.repo = Some(i.repo.clone()),
                        "ticket" => patch.ticket = Some(i.ticket.clone()),
                        "branch" => patch.branch = Some(i.branch.clone()),
                        "pr" => patch.pr_number = Some(i.pr_number),
                        "note_path" => patch.note_path = Some(i.note_path.clone()),
                        "state" | "blocked_from" => continue,
                        f => {
                            if let Some(k) = f.strip_prefix("extra.") {
                                patch.extra.insert(k.to_string(), i.extra[k].clone());
                            }
                        }
                    }
                    old.insert(field.clone(), was.clone());
                }
                let state_differs = d.contains_key("state") || d.contains_key("blocked_from");
                let state = if state_differs && !touched {
                    for f in ["state", "blocked_from"] {
                        if let Some(was) = d.get(f) {
                            old.insert(f.into(), was.clone());
                        }
                    }
                    Some((i.state, i.blocked_from))
                } else {
                    if state_differs {
                        out.notes.push(format!(
                            "{id}: state {} kept (the item has events after its import)",
                            row.state
                        ));
                    }
                    None
                };
                if !touched {
                    session_ok_keys.insert(i.key.clone());
                }
                if old.is_empty() {
                    out.skipped_items
                        .push(json!({"key": i.key, "exists": id, "differs": []}));
                } else {
                    let lane = match &patch.repo {
                        Some(repo) => {
                            let mut after = row.clone();
                            after.repo = repo.clone();
                            guard.entered(&row, &after).map(|e| e.lane)
                        }
                        None => None,
                    };
                    let over = Overwrite {
                        patch,
                        state,
                        old,
                        lane,
                    };
                    out.overwrite.push((n, over));
                }
            }
        }
    }
    // Sessions: `lost` rows, never one whose harness id another row holds.
    let planner_set = existing.as_ref().and_then(|r| r.planner_session_id.clone());
    let mut held_now: BTreeSet<String> = BTreeSet::new();
    for (n, s) in p.sessions.iter().enumerate() {
        let what = match (&s.role, &s.item) {
            (Role::Worker, Some(k)) => format!("worker of {plan_id}/{k}"),
            _ => format!("planner of {plan_id}"),
        };
        let skip = |why: String| json!({"session": what, "name": s.name, "harness_session": s.harness_session, "why": why});
        if s.role == Role::Planner {
            if let Some(ps) = &planner_set {
                out.skipped_sessions
                    .push(skip(format!("the plan has planner {ps}")));
                continue;
            }
        } else if let Some(k) = &s.item {
            let exists_now = session_ok_keys.contains(k);
            if !exists_now {
                let why = if tx.item(&format!("{plan_id}/{k}"))?.is_some() {
                    "the item existed before this import".to_string()
                } else {
                    "no such item".to_string()
                };
                out.skipped_sessions.push(skip(why));
                continue;
            }
        }
        if let Some(h) = &s.harness_session {
            if let Some(holder) = tx.session_by_harness_id(V1_HARNESS, h)? {
                out.skipped_sessions.push(skip(format!(
                    "session {} ({}) holds that harness session",
                    holder.id, holder.state
                )));
                continue;
            }
            if !held_now.insert(h.clone()) {
                out.skipped_sessions
                    .push(skip("named twice in this import".into()));
                continue;
            }
        }
        let sid = tx.new_session_id();
        if s.role == Role::Planner {
            out.planner = Some(sid.clone());
        }
        out.sessions.push((n, sid));
    }
    // Reports: each once, for an item of this plan.
    let mut seen: BTreeMap<String, Vec<(String, Option<Ms>)>> = BTreeMap::new();
    for (n, r) in p.reports.iter().enumerate() {
        let id = format!("{plan_id}/{}", r.item);
        let item = if created_keys.contains(&r.item) {
            None
        } else {
            match tx.item(&id)? {
                Some(row) => Some(row),
                None => {
                    out.notes
                        .push(format!("report for {id} not imported: no such item"));
                    out.skipped_reports += 1;
                    continue;
                }
            }
        };
        let at = ms(&r.created_at);
        let stored = match seen.get(&id) {
            Some(s) => s.clone(),
            None => {
                let s: Vec<(String, Option<Ms>)> = match &item {
                    Some(row) => tx
                        .reports(&row.id)?
                        .into_iter()
                        .map(|x| (x.body, Some(x.created_at)))
                        .collect(),
                    None => Vec::new(),
                };
                seen.insert(id.clone(), s.clone());
                s
            }
        };
        let dup = stored
            .iter()
            .any(|(body, t)| body == &r.body && (at.is_none() || *t == at));
        if dup {
            out.skipped_reports += 1;
            continue;
        }
        if let Some(s) = seen.get_mut(&id) {
            s.push((r.body.clone(), at));
        }
        out.reports.push((n, at));
    }
    Ok(out)
}

/// The import summary: the command's result and the payload of `plan.imported`.
fn summary(p: &PlanImport, planned: &Planned) -> Value {
    let created: Vec<&str> = planned
        .create
        .iter()
        .map(|n| p.items[*n].key.as_str())
        .collect();
    let overwritten: Vec<Value> = planned
        .overwrite
        .iter()
        .map(|(n, o)| json!({"key": p.items[*n].key, "fields": o.old}))
        .collect();
    let sessions: Vec<Value> = planned
        .sessions
        .iter()
        .map(|(n, sid)| {
            let s: &ImportSession = &p.sessions[*n];
            json!({"session": sid, "role": s.role.as_str(), "item": s.item, "name": s.name,
                   "harness_session": s.harness_session})
        })
        .collect();
    let depends: Vec<Value> = p
        .items
        .iter()
        .filter_map(|i| {
            i.extra
                .get("depends_on_text")
                .map(|t| json!({"key": i.key, "depends_on_text": t}))
        })
        .collect();
    let mut v = json!({
        "plan": p.plan.id,
        "created": created,
        "skipped": planned.skipped_items,
        "overwritten": overwritten,
        "sessions": sessions,
        "sessions_skipped": planned.skipped_sessions,
        "reports": planned.reports.len(),
        "reports_skipped": planned.skipped_reports,
        "depends_on_text": depends,
        "unmapped": planned.notes,
    });
    if p.overwrite {
        v["overwrite"] = json!(true);
        if !planned.plan_old.is_empty() {
            v["plan_overwritten"] = Value::Object(planned.plan_old.clone());
        }
    }
    v
}

/// Writes what `planned` holds. `hold` is the lane guard of an import the owner did not file
/// on the board, with the caller who filed it: an item its overwrite moves into a lane is
/// forced Lit, and the result lists it under `forced_lit`.
fn write(
    tx: &mut Tx<'_>,
    p: &PlanImport,
    planned: Planned,
    hold: Option<(&MoveGuard, &Actor)>,
) -> Result<Value, RecErr> {
    let plan_id = p.plan.id.clone();
    let mut sum = summary(p, &planned);
    let event = EventDraft::new(EventKind::PlanImported).field("import", sum.clone());
    if planned.plan_exists {
        tx.import_into_plan(&plan_id, planned.plan_patch, event)?;
    } else {
        let mut new = NewPlan::new(plan_id.clone(), p.plan.title.clone());
        new.source_kind = p.plan.source_kind;
        new.source_ref = p.plan.source_ref.clone();
        // The planner row is made next; the plan names it from the start.
        new.planner_session_id = planned.planner.clone();
        tx.create_plan(new, event)?;
    }
    for n in &planned.create {
        let i = &p.items[*n];
        let mut new = NewItem::new(plan_id.clone(), i.key.clone(), DoneRule::PrMerged);
        new.title = i.title.clone();
        new.repo = i.repo.clone();
        new.ticket = i.ticket.clone();
        new.branch = i.branch.clone();
        new.pr_number = i.pr_number;
        new.note_path = i.note_path.clone();
        new.extra = i.extra.clone();
        let mut imported = ImportedItem::new(new, i.state);
        imported.blocked_from = i.blocked_from;
        imported.started_at = ms(&i.started_at);
        imported.updated_at = ms(&i.updated_at);
        tx.import_item(imported)?;
    }
    let mut forced = Vec::new();
    for (n, o) in planned.overwrite {
        let key = &p.items[n].key;
        let id = format!("{plan_id}/{key}");
        let before = tx.item(&id)?;
        let after = tx.set_item(&id, o.patch)?;
        if let (Some((guard, by)), Some(before)) = (hold, before) {
            if let Some(reason) = guard.keep_lit(tx, by, &before, &after)? {
                forced.push(json!({"key": key, "reason": reason}));
            }
        }
        if let Some((state, from)) = o.state {
            tx.overwrite_imported_state(&id, state, from)?;
        }
    }
    if !forced.is_empty() {
        sum["forced_lit"] = Value::Array(forced);
    }
    for (n, sid) in &planned.sessions {
        let s = &p.sessions[*n];
        let mut new = NewSession::new(V1_HARNESS, Some(s.role));
        new.id = Some(sid.clone());
        new.harness_session_id = s.harness_session.clone();
        new.name = s.name.clone();
        new.plan_id = Some(plan_id.clone());
        new.item_id = s.item.as_ref().map(|k| format!("{plan_id}/{k}"));
        new.state = SessionState::Lost;
        tx.create_session(new)?;
        if s.role == Role::Planner && planned.plan_exists {
            tx.set_planner(&plan_id, Some(sid))?;
        }
    }
    for (n, at) in &planned.reports {
        let r = &p.reports[*n];
        let id = format!("{plan_id}/{}", r.item);
        // A report without a time keeps the earliest time the item has.
        let at = match at {
            Some(t) => *t,
            None => tx
                .item(&id)?
                .map(|i| i.created_at)
                .ok_or_else(|| not_found("item", &id))?,
        };
        tx.import_report(&id, &r.body, at)?;
    }
    Ok(sum)
}

/// `plan.import` submitted: rights, then the owner-confirmed `overwrite`, then the import.
/// `guard` holds the lanes an overwrite may move an item between.
pub(crate) fn apply(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    params: Map<String, Value>,
    guard: &MoveGuard,
) -> Result<Command, RecErr> {
    let kind = CommandKind::PlanImport;
    let p = PlanImport::from_map(params.clone())?;
    let pv = Value::Object(params);
    let subject = Subject::plan(p.plan.id.as_str());
    let who = rights::Who {
        actor: caller.actor,
        role: caller.role(),
        own_item: false,
        plans_it: false,
    };
    if !rights::may(kind, &who) {
        let s = tx.submit_command(
            NewCommand::new(id, kind, Decided::Refused)
                .params(pv)
                .subject(subject)
                .reason("not_allowed"),
        )?;
        return Ok(s.command().clone());
    }
    if p.overwrite && !caller.owner_web() {
        // data.md section 4: an import with `overwrite` waits for the owner, showing what it
        // would change item by item.
        let planned = plan_of(tx, &p, guard)?;
        let s = tx.submit_command(
            NewCommand::new(id, kind, Decided::Suggested)
                .params(pv)
                .subject(subject)
                .reason(overwrite_reason(&p, &planned)),
        )?;
        return Ok(s.command().clone());
    }
    let s = tx.submit_command(
        NewCommand::new(id, kind, Decided::Done)
            .params(pv)
            .subject(subject),
    )?;
    if !s.is_new() {
        return Ok(s.command().clone());
    }
    let planned = plan_of(tx, &p, guard)?;
    // Only the owner turns a light down: the owner's own import on the board holds nothing.
    let by = caller.origin().actor;
    let hold = (!caller.owner_web()).then_some((guard, &by));
    let sum = write(tx, &p, planned, hold)?;
    Ok(tx.set_command_result(id, &sum)?)
}

/// An owner-confirmed `plan.import` approved: the import runs in the approving transaction
/// (the command is `done` already) and its summary becomes the result. Someone else filed
/// it (`filer`), so `guard` keeps Lit every item it moves into a lane.
pub(crate) fn apply_approved(
    tx: &mut Tx<'_>,
    id: &str,
    params: Map<String, Value>,
    guard: &MoveGuard,
    filer: &Actor,
) -> herd_store::Result<Command> {
    let p = match PlanImport::from_map(params) {
        Ok(p) => p,
        Err(e) => {
            return Err(herd_store::Error::Precondition {
                reason: "invalid",
                message: e.message,
            })
        }
    };
    let planned = plan_of(tx, &p, guard).map_err(rec_to_store)?;
    let sum = write(tx, &p, planned, Some((guard, filer))).map_err(rec_to_store)?;
    tx.set_command_result(id, &sum)
}

fn rec_to_store(e: RecErr) -> herd_store::Error {
    match e {
        RecErr::Store(e) => e,
        RecErr::Body(b) => herd_store::Error::Precondition {
            reason: "state",
            message: b.message,
        },
        RecErr::DryRun(_) => herd_store::Error::Precondition {
            reason: "state",
            message: "dry run".into(),
        },
    }
}

/// The reason of a waiting overwrite: the per-item diff, at most about 3000 characters. A
/// new repository is named, with the lane it lands the item in: approving the import leaves
/// that item forced Lit.
fn overwrite_reason(p: &PlanImport, planned: &Planned) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (n, o) in &planned.overwrite {
        let fields: Vec<String> = o
            .old
            .iter()
            .map(|(f, old)| match (f.as_str(), &o.patch.repo) {
                ("repo", Some(new)) => {
                    let lane = match &o.lane {
                        Some(lane) => format!(": in lane {lane}, kept forced Lit"),
                        None => String::new(),
                    };
                    format!("{f} (was {old}, now {}{lane})", json!(new))
                }
                _ => format!("{f} (was {old})"),
            })
            .collect();
        parts.push(format!("{}: {}", p.items[*n].key, fields.join(", ")));
    }
    if !planned.plan_old.is_empty() {
        let fields: Vec<&String> = planned.plan_old.keys().collect();
        parts.insert(0, format!("plan: {fields:?}"));
    }
    let mut text = format!(
        "owner-confirmed: import --overwrite of plan {}: {} item(s) change, {} new",
        p.plan.id,
        planned.overwrite.len(),
        planned.create.len()
    );
    if !parts.is_empty() {
        text.push_str("; ");
        text.push_str(&parts.join("; "));
    }
    if text.len() > 3000 {
        let mut cut = 3000;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// A plan source's import (`plan_source`): what a `plan.import` would bring for one plan
/// folder, never overwriting. Runs in the caller's transaction, as herdd, with no command row
/// (a plan source is herdd's own observation, data.md R1b). Writes nothing and returns None
/// when the plan exists and nothing is new; otherwise the summary `plan.imported` carries.
pub(crate) fn import_new(tx: &mut Tx<'_>, p: &PlanImport) -> Result<Option<Value>, RecErr> {
    debug_assert!(!p.overwrite, "a plan source never overwrites");
    // Nothing is overwritten, so no item moves.
    let planned = plan_of(tx, p, &MoveGuard::default())?;
    if planned.plan_exists
        && planned.create.is_empty()
        && planned.sessions.is_empty()
        && planned.reports.is_empty()
    {
        return Ok(None);
    }
    write(tx, p, planned, None).map(Some)
}

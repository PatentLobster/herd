//! Writes. A [`Tx`] is the inside of one write transaction on the writer
//! thread, and the only place a row or an event can be written.
//!
//! The rule of data.md R1, "the rows that changed and the events that
//! describe them are written in ONE transaction", is carried by the shape of
//! this type:
//!
//! - an event can only be appended through a `Tx`, so never outside a
//!   transaction;
//! - every operation that changes a row either appends its event itself
//!   (the event is fixed by the contract: `item.state`, `cmd.started`, …) or
//!   takes the event as an argument;
//! - the few changes with no event of their own (a counter) make the commit
//!   fail unless the transaction appended an event;
//! - a command row never commits without an event that names it;
//! - an operation that fails after it has written makes the commit
//!   impossible, whatever the closure does with the error (`Tx::op`).
//!
//! The last point is what makes the others hold. An operation is several
//! statements. If one in the middle fails, the earlier ones are in the
//! transaction; a closure that handles the error and returns `Ok` would
//! commit a row without its event, or an event without its row. So every
//! operation runs under `op`, which notices a failure that left rows behind
//! and remembers it; `seal` then refuses the commit. An operation that
//! fails before its first write leaves the transaction as it was, and the
//! closure may go on (an import reports such errors per item). To keep that
//! the normal case, every operation checks what it can before it writes.
//!
//! No method here takes SQL, and none returns an engine type.

use std::collections::HashMap;
use std::ops::Deref;

use serde_json::{json, Map, Value};

use crate::error::{Error, Result};
use crate::inject::Entropy;
use crate::model::*;
use crate::schema::{self, StatusChange};
use crate::store::StatusEvents;
use crate::view::View;

/// Sources of a `session_start` report that may replace a stored harness
/// session id (data.md section 5).
const ID_CHANGING_SOURCES: &[&str] = &["clear", "resume", "compact", "fork", "new"];

/// The result note of an act herd parked when the owner took its session over.
const PARKED_NOTE: &str = "the owner took the session over: herd parked this, and after the \
                           hand back looks again at what it filed itself";

/// What a milestone carries besides its name.
#[derive(Clone, Debug, Default)]
pub struct MilestoneOpts {
    pub text: Option<String>,
    /// The ready gate was skipped (`--force`); an owner-confirmed record.
    pub forced: bool,
    pub reason: Option<String>,
}

pub struct Tx<'a> {
    view: View<'a>,
    origin: Origin,
    now: Ms,
    next_seq: i64,
    entropy: &'a dyn Entropy,
    /// The cause new events get: the origin's, then the command this
    /// transaction stored or approved.
    cause: Option<String>,
    /// Fields added to the payload of every event appended from here on.
    notes: Map<String, Value>,
    events: u32,
    /// A change was made that has no event of its own.
    bare_change: Option<&'static str>,
    /// Commands whose row this transaction wrote.
    commands_written: Vec<String>,
    events_by_cause: HashMap<String, u32>,
    /// Set when an operation failed after it had written. The transaction
    /// then holds half an operation and must not commit.
    failed: Option<String>,
    /// Which status changes append `session.status`.
    status_events: StatusEvents,
}

impl<'a> Deref for Tx<'a> {
    type Target = View<'a>;

    fn deref(&self) -> &View<'a> {
        &self.view
    }
}

impl<'a> Tx<'a> {
    pub(crate) fn new(
        view: View<'a>,
        origin: Origin,
        now: Ms,
        entropy: &'a dyn Entropy,
        status_events: StatusEvents,
    ) -> Result<Tx<'a>> {
        origin.validate()?;
        let next_seq = schema::event_max_seq(view.conn)? + 1;
        let cause = origin.cause.clone();
        Ok(Tx {
            view,
            origin,
            now,
            next_seq,
            entropy,
            cause,
            notes: Map::new(),
            events: 0,
            bare_change: None,
            commands_written: Vec::new(),
            events_by_cause: HashMap::new(),
            failed: None,
            status_events,
        })
    }

    /// Runs one operation so that it is in the transaction whole or not at
    /// all.
    ///
    /// The engine counts the rows a connection changes. If the operation
    /// fails and that count moved, part of it is written: the transaction
    /// is marked failed, every later operation is refused, and `seal`
    /// refuses the commit even when the closure swallows the error. If the
    /// count did not move, nothing of the operation is in the transaction
    /// and the caller may handle the error and go on.
    pub(crate) fn op<T>(&mut self, f: impl FnOnce(&mut Tx<'a>) -> Result<T>) -> Result<T> {
        if let Some(first) = &self.failed {
            return Err(Error::rule(format!(
                "this transaction can only be rolled back: {first}"
            )));
        }
        let rows_before = self.view.conn.changes();
        let cause_before = self.cause.clone();
        let out = f(self);
        if let Err(e) = &out {
            if self.view.conn.changes() != rows_before {
                if self.failed.is_none() {
                    self.failed = Some(format!("an operation failed after it had written ({e})"));
                }
            } else {
                self.cause = cause_before;
            }
        }
        out
    }

    /// Runs the checks that make the transaction rule hold, just before
    /// COMMIT. Returns the number of events appended.
    pub(crate) fn seal(&mut self) -> Result<u32> {
        if let Some(first) = &self.failed {
            // The closure handled the error and returned Ok. Half an
            // operation is in the transaction: a row without its event, or
            // an event without its row.
            return Err(Error::rule(format!(
                "{first}; the closure went on, and a transaction that holds half an operation \
                 is not committed"
            )));
        }
        // A command row that no event names gets the fallback event: the
        // row itself is a state change (data.md R1).
        let unnamed: Vec<String> = self
            .commands_written
            .iter()
            .filter(|id| !self.events_by_cause.contains_key(*id))
            .cloned()
            .collect();
        for id in unnamed {
            let cmd = self.view.need_command(&id)?;
            self.emit_cmd(EventKind::CmdFinished, &cmd)?;
        }
        if let Some(what) = self.bare_change {
            if self.events == 0 {
                return Err(Error::rule(format!(
                    "{what} was written in a transaction that appended no event"
                )));
            }
        }
        Ok(self.events)
    }

    // ------------------------------------------------------------- the basics

    /// The time of this transaction: every row and event it writes carries
    /// it. Never earlier than the newest event.
    pub fn now(&self) -> Ms {
        self.now
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Adds a field to the payload of every event appended from here on in
    /// this transaction (`unattributed`, `ctx_mismatch`, `spooled_at`,
    /// `imported`).
    pub fn annotate(&mut self, key: &str, value: impl Into<Value>) {
        self.notes.insert(key.to_string(), value.into());
    }

    /// A new session id: `s_` + ULID.
    pub fn new_session_id(&self) -> String {
        let mut r = [0u8; 10];
        self.entropy.fill(&mut r);
        format!("s_{}", ids::ulid(self.now, r))
    }

    /// Appends an event that stands for itself (`herdd.started`,
    /// `notice.raised`, `message.posted`, …).
    ///
    /// Only kinds with `EventKind::stands_alone`. Every other kind is the
    /// event of a row change and is appended by the operation that makes
    /// that change: a `cmd.started` or an `item.state` written here would
    /// claim a change that did not happen, and nothing could take it out
    /// of the log again.
    pub fn append_event(&mut self, draft: EventDraft) -> Result<Event> {
        self.op(|this| {
            if !draft.kind.stands_alone() {
                return Err(Error::rule(format!(
                    "{} is the event of a row change; the operation that makes the change \
                     appends it, not append_event",
                    draft.kind
                )));
            }
            this.emit(draft)
        })
    }

    fn emit(&mut self, mut draft: EventDraft) -> Result<Event> {
        for (k, v) in &self.notes {
            draft.payload.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let e = Event {
            seq: self.next_seq,
            machine_id: self.view.ident.machine_id.clone(),
            epoch: self.view.ident.epoch.clone(),
            ts: self.now,
            kind: draft.kind.as_str().to_string(),
            actor_kind: self.origin.actor.kind.as_str().to_string(),
            actor_id: self.origin.actor.id.clone(),
            channel: self.origin.channel.as_str().to_string(),
            cause: draft.cause.or_else(|| self.cause.clone()),
            plan_id: draft.subject.plan,
            item_id: draft.subject.item,
            session_id: draft.subject.session,
            payload: Json::object(draft.payload),
        };
        schema::event_insert(self.view.conn, &e)?;
        self.next_seq += 1;
        self.events += 1;
        if let Some(c) = &e.cause {
            *self.events_by_cause.entry(c.clone()).or_default() += 1;
        }
        Ok(e)
    }

    fn actor_session(&self) -> Option<String> {
        (self.origin.actor.kind == ActorKind::Session).then(|| self.origin.actor.id.clone())
    }

    fn item_subject(&self, item: &Item) -> Subject {
        Subject {
            plan: Some(item.plan_id.clone()),
            item: Some(item.id.clone()),
            session: None,
        }
    }

    // ------------------------------------------------------------------ plans

    /// Stores a plan. `event` is the event that describes it:
    /// `plan.registered` or `plan.imported`.
    pub fn create_plan(&mut self, new: NewPlan, event: EventDraft) -> Result<Plan> {
        self.op(|this| {
            expect_kind(&event, PLAN_EVENTS, "a plan")?;
            ids::plan_id(&new.id)?;
            if this.view.plan(&new.id)?.is_some() {
                return Err(Error::precondition(
                    "state",
                    format!("plan {} exists", new.id),
                ));
            }
            let plan = Plan {
                id: new.id,
                title: new.title,
                state: PlanState::Active,
                source_kind: new.source_kind.as_str().to_string(),
                source_ref: new.source_ref,
                planner_session_id: new.planner_session_id,
                created_at: this.now,
                updated_at: this.now,
            };
            schema::plan_insert(this.view.conn, &plan)?;
            this.emit(with_plan(event, &plan.id))?;
            Ok(plan)
        })
    }

    /// Changes a plan. `event` describes the change: `plan.registered` or
    /// `plan.imported`. A patch that changes nothing writes nothing and
    /// appends nothing.
    pub fn update_plan(&mut self, id: &str, patch: PlanPatch, event: EventDraft) -> Result<Plan> {
        self.op(|this| {
            expect_kind(&event, PLAN_EVENTS, "a plan")?;
            let before = this
                .view
                .plan(id)?
                .ok_or_else(|| Error::not_found("plan", id))?;
            let mut plan = before.clone();
            if let Some(v) = patch.title {
                plan.title = v;
            }
            if let Some(v) = patch.state {
                plan.state = v;
            }
            if let Some(v) = patch.source_kind {
                plan.source_kind = v.as_str().to_string();
            }
            if let Some(v) = patch.source_ref {
                plan.source_ref = v;
            }
            if let Some(v) = patch.planner_session_id {
                plan.planner_session_id = v;
            }
            if plan == before {
                return Ok(before);
            }
            plan.updated_at = this.now;
            schema::plan_update(this.view.conn, &plan)?;
            this.emit(with_plan(event, &plan.id))?;
            Ok(plan)
        })
    }

    /// A later `plan.import` into a plan that exists (data.md section 10: a re-run, or the
    /// next command of a plan split at the line limit): applies `patch` (only with
    /// `--overwrite`), moves `updated_at` and appends `event`, which must be `plan.imported`
    /// and carries the import summary. Unlike [`Tx::update_plan`] it always writes, because
    /// the import itself is the change the event records.
    pub fn import_into_plan(
        &mut self,
        id: &str,
        patch: PlanPatch,
        event: EventDraft,
    ) -> Result<Plan> {
        self.op(|this| {
            expect_kind(&event, &[EventKind::PlanImported], "an import into a plan")?;
            let mut plan = this
                .view
                .plan(id)?
                .ok_or_else(|| Error::not_found("plan", id))?;
            if let Some(v) = patch.title {
                plan.title = v;
            }
            if let Some(v) = patch.state {
                plan.state = v;
            }
            if let Some(v) = patch.source_kind {
                plan.source_kind = v.as_str().to_string();
            }
            if let Some(v) = patch.source_ref {
                plan.source_ref = v;
            }
            if let Some(v) = patch.planner_session_id {
                plan.planner_session_id = v;
            }
            plan.updated_at = this.now;
            schema::plan_update(this.view.conn, &plan)?;
            this.emit(with_plan(event, &plan.id))?;
            Ok(plan)
        })
    }

    /// Sets or clears the planner of a plan and appends `plan.registered`
    /// with `planner` (the session id, or null). A session named must exist. The planner it
    /// already has writes nothing.
    pub fn set_planner(&mut self, plan: &str, session: Option<&str>) -> Result<Plan> {
        self.op(|this| {
            if let Some(sid) = session {
                this.view.need_session(sid)?;
            }
            let mut p = this
                .view
                .plan(plan)?
                .ok_or_else(|| Error::not_found("plan", plan))?;
            if p.planner_session_id.as_deref() == session {
                return Ok(p);
            }
            p.planner_session_id = session.map(str::to_string);
            p.updated_at = this.now;
            schema::plan_update(this.view.conn, &p)?;
            this.emit(
                EventDraft::new(EventKind::PlanRegistered)
                    .subject(Subject::plan(p.id.as_str()))
                    .field("planner", json!(session)),
            )?;
            Ok(p)
        })
    }

    // ------------------------------------------------------------------ items

    /// Stores an item in state `todo` and appends `item.created`.
    pub fn create_item(&mut self, new: NewItem) -> Result<Item> {
        self.op(|this| this.store_item(ImportedItem::new(new, ItemState::Todo), false))
    }

    /// Stores an item carried over by an import (data.md section 10) in
    /// the state and with the times it had, and appends `item.created`
    /// with `"imported": true` and the state. No `item.state` event is
    /// written: nothing went from one state to another here.
    pub fn import_item(&mut self, imported: ImportedItem) -> Result<Item> {
        self.op(|this| this.store_item(imported, true))
    }

    /// `plan.import` with `overwrite` (data.md section 10) for an item that has no event
    /// after its import: the item goes to the state the notes give now, with `blocked_from`
    /// for a `blocked` one, and `item.state` is appended with `why` `import overwrite`. This
    /// is no transition of the state machine: it corrects what an import wrote. Times are
    /// never rewritten; `done_at` follows the state (the item's `updated_at` for a new
    /// `done`). The same state writes nothing and returns None.
    pub fn overwrite_imported_state(
        &mut self,
        id: &str,
        state: ItemState,
        blocked_from: Option<ItemState>,
    ) -> Result<Option<Item>> {
        self.op(|this| {
            let mut item = this.view.need_item(id)?;
            match (state, blocked_from) {
                (ItemState::Blocked, Some(ItemState::Running | ItemState::Draft)) => {}
                (ItemState::Blocked, _) => {
                    return Err(Error::invalid(
                        "blocked_from",
                        "a blocked item returns to running or draft",
                    ))
                }
                (_, Some(_)) => {
                    return Err(Error::invalid(
                        "blocked_from",
                        format!("given for an item that is {state}, not blocked"),
                    ))
                }
                (_, None) => {}
            }
            if item.state == state && item.blocked_from == blocked_from {
                return Ok(None);
            }
            let from = item.state;
            item.state = state;
            item.blocked_from = blocked_from;
            item.done_at =
                (state == ItemState::Done).then(|| item.done_at.unwrap_or(item.updated_at));
            if state != ItemState::Done {
                item.done_ref = None;
            }
            schema::item_update(this.view.conn, &item)?;
            let mut draft = EventDraft::new(EventKind::ItemState)
                .subject(this.item_subject(&item))
                .field("from", from.as_str())
                .field("to", state.as_str())
                .field("why", "import overwrite");
            if let Some(b) = blocked_from {
                draft = draft.field("blocked_from", b.as_str());
            }
            this.emit(draft)?;
            Ok(Some(item))
        })
    }

    fn store_item(&mut self, imported: ImportedItem, is_import: bool) -> Result<Item> {
        let ImportedItem {
            item: new,
            state,
            blocked_from,
            created_at,
            started_at,
            updated_at,
            done_at,
        } = imported;
        // Everything is checked before the first row is written.
        ids::item_key(&new.key)?;
        if self.view.plan(&new.plan_id)?.is_none() {
            return Err(Error::not_found("plan", &new.plan_id));
        }
        let id = format!("{}/{}", new.plan_id, new.key);
        if self.view.item(&id)?.is_some() {
            return Err(Error::precondition("state", format!("item {id} exists")));
        }
        // A new item has nothing that depends on it, so its edges cannot
        // close a cycle; they only have to lead somewhere.
        let mut deps: Vec<&String> = Vec::new();
        for dep in &new.depends_on {
            if *dep == id {
                return Err(Error::invalid(
                    "dependency",
                    format!("{id} cannot depend on itself"),
                ));
            }
            if self.view.item(dep)?.is_none() {
                return Err(Error::not_found("item", dep));
            }
            if !deps.contains(&dep) {
                deps.push(dep);
            }
        }
        match (state, blocked_from) {
            (ItemState::Blocked, Some(ItemState::Running | ItemState::Draft)) => {}
            (ItemState::Blocked, other) => {
                return Err(Error::invalid(
                    "blocked_from",
                    format!(
                        "a blocked item returns to running or draft, not {}",
                        other.map(ItemState::as_str).unwrap_or("nothing")
                    ),
                ))
            }
            (_, Some(from)) => {
                return Err(Error::invalid(
                    "blocked_from",
                    format!("{from} given for an item that is {state}, not blocked"),
                ))
            }
            (_, None) => {}
        }
        if done_at.is_some() && state != ItemState::Done {
            return Err(Error::invalid(
                "done_at",
                format!("given for an item that is {state}, not done"),
            ));
        }
        let updated_at = updated_at.unwrap_or(self.now);
        let done_at = (state == ItemState::Done).then(|| done_at.unwrap_or(updated_at));
        let created_at = created_at.unwrap_or_else(|| {
            [started_at, done_at, Some(updated_at), Some(self.now)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(self.now)
        });
        let item = Item {
            id,
            plan_id: new.plan_id,
            key: new.key,
            title: new.title,
            done_rule: new.done_rule,
            state,
            blocked_from,
            repo: new.repo,
            ticket: new.ticket,
            branch: new.branch,
            pr_number: new.pr_number,
            base_sha: None,
            land_sha: None,
            done_ref: None,
            verdict: None,
            verdict_sha: None,
            note_path: new.note_path,
            extra: Json::object(new.extra),
            created_at,
            updated_at,
            started_at,
            done_at,
        };
        schema::item_insert(self.view.conn, &item)?;
        for dep in &deps {
            schema::dep_insert(
                self.view.conn,
                &ItemDep {
                    item_id: item.id.clone(),
                    depends_on: (*dep).clone(),
                    note: None,
                },
            )?;
        }
        let mut draft = EventDraft::new(EventKind::ItemCreated)
            .subject(self.item_subject(&item))
            .field("done_rule", item.done_rule.as_str());
        if !deps.is_empty() {
            draft = draft.field("depends_on", json!(deps));
        }
        if is_import {
            draft = draft
                .field("imported", true)
                .field("state", item.state.as_str());
            if let Some(from) = item.blocked_from {
                draft = draft.field("blocked_from", from.as_str());
            }
        }
        self.emit(draft)?;
        Ok(item)
    }

    /// `item.set`: changes the fields given and appends `item.changed` with
    /// the fields that really changed. Nothing changed: nothing is written.
    pub fn set_item(&mut self, id: &str, patch: ItemPatch) -> Result<Item> {
        self.op(|this| {
            let mut item = this.view.need_item(id)?;
            let mut set = Map::new();
            fn put<T: PartialEq + Clone + Into<Value>>(
                set: &mut Map<String, Value>,
                name: &str,
                slot: &mut Option<T>,
                new: Option<Option<T>>,
            ) {
                if let Some(new) = new {
                    if *slot != new {
                        set.insert(
                            name.to_string(),
                            new.clone().map(Into::into).unwrap_or(Value::Null),
                        );
                        *slot = new;
                    }
                }
            }
            if let Some(title) = patch.title {
                if item.title != title {
                    set.insert("title".into(), json!(title));
                    item.title = title;
                }
            }
            if patch.land_sha.is_some() && matches!(item.state, ItemState::Done | ItemState::Closed)
            {
                return Err(Error::precondition(
                    "state",
                    format!("item {id} is {}: its commit cannot be set", item.state),
                ));
            }
            put(&mut set, "repo", &mut item.repo, patch.repo);
            put(&mut set, "ticket", &mut item.ticket, patch.ticket);
            put(&mut set, "branch", &mut item.branch, patch.branch);
            put(&mut set, "pr", &mut item.pr_number, patch.pr_number);
            put(&mut set, "commit", &mut item.land_sha, patch.land_sha);
            put(&mut set, "note_path", &mut item.note_path, patch.note_path);
            if !patch.extra.is_empty() {
                let mut extra = match item.extra.to_value() {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                for (k, v) in patch.extra {
                    let old = extra.get(&k);
                    if v.is_null() {
                        if old.is_some() {
                            extra.remove(&k);
                            set.insert(k, Value::Null);
                        }
                    } else if old != Some(&v) {
                        extra.insert(k.clone(), v.clone());
                        set.insert(k, v);
                    }
                }
                item.extra = Json::object(extra);
            }
            if set.is_empty() {
                return Ok(item);
            }
            item.updated_at = this.now;
            schema::item_update(this.view.conn, &item)?;
            let draft = EventDraft::new(EventKind::ItemChanged)
                .subject(this.item_subject(&item))
                .field("set", Value::Object(set));
            this.emit(draft)?;
            Ok(item)
        })
    }

    /// Moves an item along the state machine of data.md section 4 and
    /// appends `item.state` with `from`, `to` and `why`. A transition that
    /// is not in the table is refused with `precondition`.
    pub fn transition_item(
        &mut self,
        id: &str,
        to: ItemState,
        why: &str,
        data: TransitionData,
    ) -> Result<Item> {
        self.op(|this| {
            let item = this.view.need_item(id)?;
            this.transition(item, to, why, data)
        })
    }

    /// A worker's start is done: when the session has role
    /// `worker` and its item is `todo`, the item goes to `running` with `item.state` (why
    /// `worker live`) and `base_sha` recorded, and comes back. Otherwise nothing is written
    /// and `None` comes back. The executor calls it inside `Store::finish_with` of the
    /// `session.start` command, so the item move and `cmd.finished` are one transaction and a
    /// failed start never moves the item. `bind_session` does not move items.
    pub fn start_item_run(
        &mut self,
        session_id: &str,
        base_sha: Option<&str>,
    ) -> Result<Option<Item>> {
        self.op(|this| {
            let s = this.view.need_session(session_id)?;
            if s.role.as_deref() != Some(Role::Worker.as_str()) {
                return Ok(None);
            }
            let Some(item_id) = &s.item_id else {
                return Ok(None);
            };
            let item = this.view.need_item(item_id)?;
            if item.state != ItemState::Todo {
                return Ok(None);
            }
            let data = TransitionData {
                base_sha: base_sha.map(str::to_string),
                done_ref: None,
            };
            this.transition(item, ItemState::Running, "worker live", data)
                .map(Some)
        })
    }

    fn transition(
        &mut self,
        mut item: Item,
        to: ItemState,
        why: &str,
        data: TransitionData,
    ) -> Result<Item> {
        let from = item.state;
        if !from.may_go(to, item.blocked_from) {
            return Err(Error::precondition(
                "state",
                format!("item {} cannot go from {from} to {to}", item.id),
            ));
        }
        item.blocked_from = None;
        match to {
            ItemState::Running if from == ItemState::Todo => {
                item.started_at = Some(self.now);
                item.base_sha = data.base_sha;
            }
            ItemState::Blocked => item.blocked_from = Some(from),
            ItemState::Done => {
                item.done_at = Some(self.now);
                item.done_ref = data.done_ref;
            }
            ItemState::Todo => {
                // Reopened: what made it done no longer holds.
                item.done_at = None;
                item.done_ref = None;
            }
            _ => {}
        }
        item.state = to;
        item.updated_at = self.now;
        schema::item_update(self.view.conn, &item)?;
        let draft = EventDraft::new(EventKind::ItemState)
            .subject(self.item_subject(&item))
            .field("from", from.as_str())
            .field("to", to.as_str())
            .field("why", why);
        self.emit(draft)?;
        Ok(item)
    }

    /// A worker's milestone: appends `item.milestone`, then makes the
    /// transition it stands for. The ready gate is the caller's check; pass
    /// `forced` when it was skipped.
    pub fn item_milestone(
        &mut self,
        id: &str,
        milestone: Milestone,
        opts: MilestoneOpts,
    ) -> Result<Item> {
        self.op(|this| {
            let item = this.view.need_item(id)?;
            use ItemState::*;
            // Work out the path first, so a refusal writes nothing.
            let unblocked = match (item.state, item.blocked_from) {
                (Blocked, Some(back)) => Some(back),
                (Blocked, None) => {
                    return Err(Error::precondition(
                        "state",
                        format!("item {id} is blocked with no state to return to"),
                    ))
                }
                _ => None,
            };
            let at = unblocked.unwrap_or(item.state);
            let target = match milestone {
                Milestone::Unblocked => {
                    if unblocked.is_none() {
                        return Err(Error::precondition(
                            "state",
                            format!("item {id} is {}, not blocked", item.state),
                        ));
                    }
                    None
                }
                // "blocked → blocked_from on unblocked, or any later milestone":
                // a later milestone first returns, then applies. A second
                // `blocked` while blocked is not a transition of the table.
                Milestone::Blocked if unblocked.is_some() => {
                    return Err(Error::precondition(
                        "state",
                        format!("item {id} is already blocked"),
                    ))
                }
                Milestone::Blocked => Some(Blocked),
                Milestone::Draft => (at != Draft || unblocked.is_none()).then_some(Draft),
                Milestone::Ready => Some(Ready),
            };
            if let Some(t) = target {
                if !at.may_go(t, None) {
                    return Err(Error::precondition(
                        "state",
                        format!("item {id} cannot go from {at} to {t}"),
                    ));
                }
            }

            let mut draft = EventDraft::new(EventKind::ItemMilestone)
                .subject(Subject {
                    session: this.actor_session(),
                    ..this.item_subject(&item)
                })
                .field("milestone", milestone.as_str());
            if let Some(text) = &opts.text {
                draft = draft.field("text", text.as_str());
            }
            if opts.forced {
                draft = draft.field("forced", true);
            }
            if let Some(reason) = &opts.reason {
                draft = draft.field("reason", reason.as_str());
            }
            this.emit(draft)?;

            let why = format!("milestone {milestone}");
            let mut item = item;
            if let Some(back) = unblocked {
                item = this.transition(item, back, &why, TransitionData::default())?;
            }
            if let Some(t) = target {
                item = this.transition(item, t, &why, TransitionData::default())?;
            }
            if let Some(sid) = this.actor_session() {
                if let Some(mut s) = this.view.session(&sid)? {
                    s.last_milestone_at = Some(this.now);
                    schema::session_update(this.view.conn, &s)?;
                }
            }
            Ok(item)
        })
    }

    /// Records a review verdict and appends `item.verdict`. A `fix` that
    /// counts (its commit is the head the facts hold) moves a `ready` item
    /// back to `draft`.
    ///
    /// The item row holds the latest counted verdict only (data.md section
    /// 3). A verdict that does not count, because it was given for a commit
    /// that is not the head or because no fact holds a head yet, is in the
    /// event with `"counted": false` and leaves the item row as it was. So a
    /// late verdict for an old commit cannot wipe out the one that holds for
    /// the head, and a verdict given before herd has facts changes nothing.
    ///
    /// `sha` is taken in lower case and counts by `herd_protocol::kinds::verdict_counts`:
    /// the head, or a prefix of it of at least 7 characters. A counted verdict stores the
    /// whole head as `verdict_sha`; the event holds `sha` in lower case.
    pub fn item_verdict(
        &mut self,
        id: &str,
        verdict: Verdict,
        sha: &str,
        note: Option<&str>,
    ) -> Result<Item> {
        self.item_verdict_with(id, verdict, sha, note, serde_json::Map::new())
    }

    /// [`Tx::item_verdict`] with more fields for the `item.verdict` event: the evidence
    /// table, and for a `merge` herd counted as `fix`, the verdict given and why
    /// (agents.md, "An independent review").
    pub fn item_verdict_with(
        &mut self,
        id: &str,
        verdict: Verdict,
        sha: &str,
        note: Option<&str>,
        more: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Item> {
        self.op(|this| {
            let mut item = this.view.need_item(id)?;
            if matches!(item.state, ItemState::Done | ItemState::Closed) {
                return Err(Error::precondition(
                    "state",
                    format!("item {id} is {}", item.state),
                ));
            }
            let sha = sha.to_ascii_lowercase();
            let head = this.view.item_head(&item)?;
            let counted = herd_protocol::kinds::verdict_counts(&sha, head.as_deref());
            if counted {
                item.verdict = Some(verdict);
                item.verdict_sha = head;
                item.updated_at = this.now;
                schema::item_update(this.view.conn, &item)?;
            }
            let mut draft = EventDraft::new(EventKind::ItemVerdict)
                .subject(Subject {
                    session: this.actor_session(),
                    ..this.item_subject(&item)
                })
                .field("verdict", verdict.as_str())
                .field("sha", sha.as_str())
                .field("counted", counted);
            if let Some(note) = note {
                draft = draft.field("note", note);
            }
            draft = draft.fields(serde_json::Value::Object(more.clone()));
            this.emit(draft)?;
            if counted && verdict == Verdict::Fix && item.state == ItemState::Ready {
                item = this.transition(
                    item,
                    ItemState::Draft,
                    "verdict fix",
                    TransitionData::default(),
                )?;
            }
            Ok(item)
        })
    }

    /// Files a report for an item and appends `item.report`.
    pub fn file_report(&mut self, item_id: &str, body: &str) -> Result<Report> {
        self.op(|this| this.store_report(item_id, body, None))
    }

    /// Stores a report carried over by an import (data.md section 10)
    /// with the time it was written, and appends `item.report` with
    /// `"imported": true`.
    pub fn import_report(&mut self, item_id: &str, body: &str, created_at: Ms) -> Result<Report> {
        self.op(|this| this.store_report(item_id, body, Some(created_at)))
    }

    fn store_report(
        &mut self,
        item_id: &str,
        body: &str,
        imported_at: Option<Ms>,
    ) -> Result<Report> {
        let item = self.view.need_item(item_id)?;
        let session = self.actor_session();
        let created_at = imported_at.unwrap_or(self.now);
        let id = schema::report_insert(
            self.view.conn,
            Some(item_id),
            session.as_deref(),
            body,
            created_at,
        )?;
        let mut draft = EventDraft::new(EventKind::ItemReport)
            .subject(Subject {
                session: session.clone(),
                ..self.item_subject(&item)
            })
            .field("report", id)
            .field("bytes", body.len() as i64);
        if imported_at.is_some() {
            draft = draft
                .field("imported", true)
                .field("created_at", created_at);
        }
        self.emit(draft)?;
        Ok(Report {
            id,
            item_id: Some(item_id.to_string()),
            session_id: session,
            body: body.to_string(),
            created_at,
        })
    }

    fn insert_dep(&mut self, item: &str, depends_on: &str, note: Option<&str>) -> Result<bool> {
        if item == depends_on {
            return Err(Error::invalid(
                "dependency",
                format!("{item} cannot depend on itself"),
            ));
        }
        if self.view.item(depends_on)?.is_none() {
            return Err(Error::not_found("item", depends_on));
        }
        if self
            .view
            .deps(item)?
            .iter()
            .any(|d| d.depends_on == depends_on)
        {
            return Ok(false);
        }
        // Walk the edges in code (no recursive SQL, data.md R3): the new
        // edge closes a cycle when `item` is reachable from `depends_on`.
        let mut stack = vec![depends_on.to_string()];
        let mut seen = std::collections::HashSet::new();
        while let Some(at) = stack.pop() {
            if at == item {
                return Err(Error::invalid(
                    "dependency",
                    format!("{item} -> {depends_on} would close a cycle"),
                ));
            }
            if seen.insert(at.clone()) {
                for d in self.view.deps(&at)? {
                    stack.push(d.depends_on);
                }
            }
        }
        schema::dep_insert(
            self.view.conn,
            &ItemDep {
                item_id: item.to_string(),
                depends_on: depends_on.to_string(),
                note: note.map(str::to_string),
            },
        )?;
        Ok(true)
    }

    /// Adds a direct dependency edge; a cycle is refused. Appends
    /// `item.changed`. An edge that exists is left alone.
    pub fn add_dep(&mut self, item_id: &str, depends_on: &str, note: Option<&str>) -> Result<bool> {
        self.op(|this| {
            let item = this.view.need_item(item_id)?;
            if !this.insert_dep(item_id, depends_on, note)? {
                return Ok(false);
            }
            let draft = EventDraft::new(EventKind::ItemChanged)
                .subject(this.item_subject(&item))
                .field("set", json!({ "deps_add": [depends_on] }));
            this.emit(draft)?;
            Ok(true)
        })
    }

    /// Removes a dependency edge and appends `item.changed`.
    pub fn remove_dep(&mut self, item_id: &str, depends_on: &str) -> Result<bool> {
        self.op(|this| {
            let item = this.view.need_item(item_id)?;
            if !schema::dep_delete(this.view.conn, item_id, depends_on)? {
                return Ok(false);
            }
            let draft = EventDraft::new(EventKind::ItemChanged)
                .subject(this.item_subject(&item))
                .field("set", json!({ "deps_remove": [depends_on] }));
            this.emit(draft)?;
            Ok(true)
        })
    }

    // --------------------------------------------------------------- sessions

    /// Stores a session row and appends `session.started`.
    ///
    /// A worker session that is `starting` is refused with `worker_exists`
    /// while another worker session of the same item is `starting` or
    /// `live` (data.md section 4).
    pub fn create_session(&mut self, new: NewSession) -> Result<Session> {
        self.op(|this| {
            let id = match new.id {
                Some(id) => id,
                None => this.new_session_id(),
            };
            ids::session_id(&id)?;
            if !matches!(new.state, SessionState::Starting | SessionState::Lost) {
                return Err(Error::rule(
                    "a session row is created `starting`, or `lost` by an import",
                ));
            }
            // What the engine's constraints would refuse is checked here
            // first, so the caller gets an error it can act on.
            if this.view.session(&id)?.is_some() {
                return Err(Error::precondition("state", format!("session {id} exists")));
            }
            this.check_session_refs(new.plan_id.as_deref(), new.item_id.as_deref())?;
            if let Some(h) = &new.harness_session_id {
                this.check_harness_id_free(&new.harness, h, &id)?;
            }
            let s = Session {
                id,
                harness: new.harness,
                harness_session_id: new.harness_session_id,
                harness_session_path: new.harness_session_path,
                role: new.role.map(|r| r.as_str().to_string()),
                name: new.name,
                plan_id: new.plan_id,
                item_id: new.item_id,
                cwd: new.cwd,
                worktree: new.worktree,
                perm: new.perm.map(|p| p.as_str().to_string()),
                model: new.model,
                state: new.state,
                status: SessionStatus::Unknown,
                blocked_kind: None,
                blocked_text: None,
                status_at: None,
                last_milestone_at: None,
                terminal_id: None,
                pane_id: None,
                bound_at: None,
                contract_via: new.contract_via.map(|v| v.as_str().to_string()),
                composer_dirty: false,
                created_at: this.now,
                ended_at: None,
                harness_version: new.harness_version,
                completion_seq: None,
                last_turn_done_at: None,
            };
            this.check_one_worker(&s)?;
            schema::session_insert(this.view.conn, &s)?;
            let mut draft = EventDraft::new(EventKind::SessionStarted)
                .subject(session_subject(&s))
                .field("harness", s.harness.as_str());
            if let Some(role) = &s.role {
                draft = draft.field("role", role.as_str());
            }
            // The mode herd starts it in, which a restart after a restore starts it in again
            // ([`View::start_perm`]).
            if let Some(perm) = &s.perm {
                draft = draft.field("perm", perm.as_str());
            }
            // data.md section 10: only an import creates a row `lost`, and its
            // `session.started` says so.
            if s.state == SessionState::Lost {
                draft = draft.field("imported", true);
            }
            let started = this.emit(draft)?;
            // wire.md section 6: the session's consumer, named by its id, starts at its
            // `session.started`, so news posted before its first read is delivered by that
            // read. A cursor is saved without an event (data.md R1).
            schema::consumer_save(
                this.view.conn,
                &s.id,
                &this.view.ident.epoch,
                started.seq,
                this.now,
            )?;
            Ok(s)
        })
    }

    fn check_session_refs(&self, plan: Option<&str>, item: Option<&str>) -> Result<()> {
        if let Some(p) = plan {
            if self.view.plan(p)?.is_none() {
                return Err(Error::not_found("plan", p));
            }
        }
        if let Some(i) = item {
            self.view.need_item(i)?;
        }
        Ok(())
    }

    fn check_harness_id_free(&self, harness: &str, harness_id: &str, owner: &str) -> Result<()> {
        match self.view.session_by_harness_id(harness, harness_id)? {
            Some(other) if other.id != owner => Err(Error::precondition(
                "in_use",
                format!(
                    "{harness} session {harness_id} belongs to session {}",
                    other.id
                ),
            )),
            _ => Ok(()),
        }
    }

    /// data.md section 4, `worker_exists`: one worker session per item is
    /// `starting` or `live`. Checked when a row would become a second one
    /// by a start herd issues. A session that herdd finds again in a pane
    /// (`bind_session` of a `lost` one) is not refused: that is what is
    /// there, and the store records it.
    fn check_one_worker(&self, s: &Session) -> Result<()> {
        let active = |x: &Session| matches!(x.state, SessionState::Starting | SessionState::Live);
        let worker = |x: &Session| x.role.as_deref() == Some(Role::Worker.as_str());
        let Some(item) = &s.item_id else {
            return Ok(());
        };
        if !worker(s) || !active(s) {
            return Ok(());
        }
        let filter = SessionFilter {
            item: Some(item.clone()),
            ..SessionFilter::default()
        };
        match self
            .view
            .sessions(&filter)?
            .into_iter()
            .find(|x| x.id != s.id && worker(x) && active(x))
        {
            Some(other) => Err(Error::precondition(
                "worker_exists",
                format!(
                    "item {item} has worker session {} ({})",
                    other.id, other.state
                ),
            )),
            None => Ok(()),
        }
    }

    /// Binds a session to a terminal and pane, makes it `live` and appends
    /// `session.bound`. `restored` marks a re-bind herd did not start: the
    /// permission mode is then unknown (data.md section 5). The same
    /// binding again writes nothing. `completion_seq` starts again for a new agent and
    /// stays for a live row that keeps its terminal (a pane that only moved).
    pub fn bind_session(
        &mut self,
        id: &str,
        terminal_id: &str,
        pane_id: &str,
        restored: bool,
    ) -> Result<Session> {
        self.op(|this| {
            let s = this.view.need_session(id)?;
            if s.state == SessionState::Exited {
                return Err(Error::precondition(
                    "state",
                    format!("session {id} has exited"),
                ));
            }
            if s.state == SessionState::Live
                && s.terminal_id.as_deref() == Some(terminal_id)
                && s.pane_id.as_deref() == Some(pane_id)
            {
                return Ok(s);
            }
            if let Some(other) = this.view.session_by_terminal(terminal_id)? {
                if other.id != id {
                    return Err(Error::precondition(
                        "in_use",
                        format!("terminal {terminal_id} is bound to session {}", other.id),
                    ));
                }
            }
            // A live row that keeps its terminal only moved to another pane: the agent is
            // the one herd has been reading.
            let same_agent =
                s.state == SessionState::Live && s.terminal_id.as_deref() == Some(terminal_id);
            if !schema::session_bind(this.view.conn, id, terminal_id, pane_id, this.now)? {
                return Err(Error::not_found("session", id));
            }
            let mut s = this.view.need_session(id)?;
            s.ended_at = None;
            if restored {
                s.perm = None;
            }
            // The same agent keeps what herd last read of it. An agent herd just started has
            // finished no turn yet: 0, until the executor stores what it read when it bound
            // the agent at rest ([`Tx::note_completion`]). Any other agent has a past herd
            // did not watch, so its first reading is taken as it is (None); for a restored
            // one that is its first reading at rest (herd-observe, `apply_status`).
            if !same_agent {
                s.completion_seq = (!restored && s.role.is_some()).then_some(0);
            }
            schema::session_update(this.view.conn, &s)?;
            let mut draft = EventDraft::new(EventKind::SessionBound)
                .subject(session_subject(&s))
                .field("pane", pane_id)
                .field("terminal", terminal_id);
            if restored {
                draft = draft.field("restored", true);
            }
            this.emit(draft)?;
            Ok(s)
        })
    }

    /// Records the pane herd created for a `starting` row, before it starts the agent in it:
    /// `pane_id` is that pane and `bound_at` the time, with no terminal on the row. The
    /// terminal herdr gave the new pane goes into the event (`terminal`), read back with
    /// [`View::placed_terminal`]. Observation order 3 binds the row only to an agent in this
    /// pane and this terminal, and only when this was written in the herdr lifetime that
    /// lists the agent (data.md section 5): herdr reuses pane ids, and a pane closed and
    /// opened again under the same id has another terminal. Appends `session.changed`. Any
    /// row but a `starting` one without a terminal is `precondition` (`state`).
    ///
    /// [`View::placed_terminal`]: crate::View::placed_terminal
    pub fn place_session(
        &mut self,
        id: &str,
        pane_id: &str,
        terminal_id: &str,
        why: &str,
    ) -> Result<Session> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            if s.state != SessionState::Starting || s.terminal_id.is_some() {
                return Err(Error::precondition(
                    "state",
                    format!("session {id} is {} and cannot take a new pane", s.state),
                ));
            }
            s.pane_id = Some(pane_id.to_string());
            s.bound_at = Some(this.now);
            schema::session_update(this.view.conn, &s)?;
            let mut set = Map::new();
            set.insert("pane_id".into(), Value::from(pane_id));
            set.insert("bound_at".into(), Value::from(this.now));
            this.emit(
                EventDraft::new(EventKind::SessionChanged)
                    .subject(session_subject(&s))
                    .field("set", Value::Object(set))
                    .field("terminal", terminal_id)
                    .field("why", why),
            )?;
            Ok(s)
        })
    }

    /// Ends a session with `session.ended`. `Exited` (also from `starting`) clears the
    /// binding: terminal, pane and the time it was bound. `Lost` clears only the terminal:
    /// the pane and `bound_at` stay as the last known location for order 2c (data.md
    /// sections 3 and 5).
    pub fn end_session(&mut self, id: &str, how: SessionEnd, why: &str) -> Result<Session> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            let to = match how {
                SessionEnd::Exited => SessionState::Exited,
                SessionEnd::Lost => SessionState::Lost,
            };
            if s.state == SessionState::Exited || s.state == to {
                return Err(Error::precondition(
                    "state",
                    format!("session {id} is already {}", s.state),
                ));
            }
            s.state = to;
            s.ended_at = Some(this.now);
            s.terminal_id = None;
            if how == SessionEnd::Exited {
                s.pane_id = None;
                s.bound_at = None;
            }
            schema::session_update(this.view.conn, &s)?;
            let draft = EventDraft::new(EventKind::SessionEnded)
                .subject(session_subject(&s))
                .field("state", to.as_str())
                .field("why", why);
            this.emit(draft)?;
            Ok(s)
        })
    }

    /// Starts a session row again in place (data.md section 5): `Resume` takes
    /// a `lost` row, `Restart` a `live` one. The row goes back to `starting`, unbound (no
    /// terminal; the last pane stays), with status `unknown`, a clean composer, no confirmed contract, and `perm` and `model` as
    /// given; plan, item, role, name and harness id stay. It never passes through `exited`.
    /// Appends `session.started` with `"resumed": true` or `"restarted": true`.
    pub fn restart_session(
        &mut self,
        id: &str,
        how: Restart,
        perm: Option<PermMode>,
        model: Option<String>,
    ) -> Result<Session> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            let (ok, flag) = match how {
                Restart::Resume => (s.state == SessionState::Lost, "resumed"),
                Restart::Restart => (s.state == SessionState::Live, "restarted"),
            };
            if !ok {
                let want = match how {
                    Restart::Resume => "lost",
                    Restart::Restart => "live",
                };
                return Err(Error::precondition(
                    "state",
                    format!(
                        "session {id} is {}; only a {want} session is {flag}",
                        s.state
                    ),
                ));
            }
            s.state = SessionState::Starting;
            // Unbound: no terminal. The pane (and when it was bound) stay as the last known
            // location, as for a lost row, so `session.close --force` can still reach a
            // pane left behind.
            s.terminal_id = None;
            s.ended_at = None;
            s.status = SessionStatus::Unknown;
            s.blocked_kind = None;
            s.blocked_text = None;
            s.status_at = None;
            s.composer_dirty = false;
            s.contract_via = None;
            s.perm = perm.map(|p| p.as_str().to_string());
            s.model = model;
            // A new start: its version is probed again, and its agent is a new one.
            s.harness_version = None;
            s.completion_seq = None;
            this.check_one_worker(&s)?;
            schema::session_update(this.view.conn, &s)?;
            let mut draft = EventDraft::new(EventKind::SessionStarted)
                .subject(session_subject(&s))
                .field("harness", s.harness.as_str())
                .field(flag, true);
            if let Some(role) = &s.role {
                draft = draft.field("role", role.as_str());
            }
            if let Some(perm) = &s.perm {
                draft = draft.field("perm", perm.as_str());
            }
            if let Some(model) = &s.model {
                draft = draft.field("model", model.as_str());
            }
            this.emit(draft)?;
            Ok(s)
        })
    }

    /// An `exited` session gives its harness id up, so a new row can take it (data.md
    /// section 5, "Resume uses the row that holds the id"). Appends `session.id_changed`
    /// with `new: null`. A row with no harness id is returned unchanged and nothing is
    /// written; any state but `exited` is `precondition` (`state`).
    pub fn release_harness_id(&mut self, id: &str) -> Result<Session> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            if s.state != SessionState::Exited {
                return Err(Error::precondition(
                    "state",
                    format!(
                        "session {id} is {}: only an exited session gives its id up",
                        s.state
                    ),
                ));
            }
            let Some(old) = s.harness_session_id.take() else {
                return Ok(s);
            };
            schema::session_update(this.view.conn, &s)?;
            this.emit(
                EventDraft::new(EventKind::SessionIdChanged)
                    .subject(session_subject(&s))
                    .field("old", old.as_str())
                    .field("new", Value::Null)
                    .field("why", "released"),
            )?;
            Ok(s)
        })
    }

    /// Stores the status herdr reported (or the executor saw at a turn start). The row is
    /// written whenever status, blocked kind or text changed; the same status written twice
    /// writes nothing (the executor and the observer may both write `working`).
    /// `session.status` is appended only for the changes the store's [`StatusEvents`] names.
    /// Returns the seq of the event appended, if any.
    pub fn set_session_status(
        &mut self,
        id: &str,
        status: SessionStatus,
        blocked_kind: Option<BlockedKind>,
        blocked_text: Option<&str>,
    ) -> Result<Option<i64>> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            let (kind, text) = if status == SessionStatus::Blocked {
                (
                    Some(blocked_kind.unwrap_or(BlockedKind::Unknown)),
                    blocked_text.map(str::to_string),
                )
            } else {
                (None, None)
            };
            if s.status == status && s.blocked_kind == kind && s.blocked_text == text {
                return Ok(None);
            }
            let with_event = this.status_events.emits(s.status, status);
            s.status = status;
            s.blocked_kind = kind;
            s.blocked_text = text;
            s.status_at = Some(this.now);
            schema::session_update(this.view.conn, &s)?;
            if !with_event {
                return Ok(None);
            }
            let mut draft = EventDraft::new(EventKind::SessionStatus)
                .subject(session_subject(&s))
                .field("status", status.as_str());
            if let Some(k) = s.blocked_kind {
                draft = draft.field("blocked_kind", k.as_str());
            }
            if let Some(t) = &s.blocked_text {
                draft = draft.field("text", t.as_str());
            }
            Ok(Some(this.emit(draft)?.seq))
        })
    }

    /// Stores herdr's `completion_seq` for the session as herd just read it (0 when
    /// herdr reported none) and, with `turn_done`, the time of a finished turn. The observer
    /// decides what a reading means (herd-observe, `apply_status`); the store only keeps
    /// it, so the next reading, also after a herdd restart, has something to compare with.
    /// A binding to a new agent resets it ([`Tx::bind_session`]): to 0 for an agent herd
    /// just started, to None for any other. The executor then stores what it read when it
    /// bound its agent at rest, so a rest the agent reached while it started (it loaded a
    /// conversation) is not taken for a turn. No event: like an observed status, a reading
    /// is not a state change of its own (data.md R1); the finished turn it may show opens
    /// `session.turn_done`.
    pub fn note_completion(
        &mut self,
        id: &str,
        completion_seq: i64,
        turn_done: bool,
    ) -> Result<Session> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            if s.completion_seq == Some(completion_seq) && !turn_done {
                return Ok(s);
            }
            s.completion_seq = Some(completion_seq);
            if turn_done {
                s.last_turn_done_at = Some(this.now);
            }
            schema::session_update(this.view.conn, &s)?;
            Ok(s)
        })
    }

    /// Changes other fields of a session and appends `session.changed` with `set` (the
    /// fields that really changed, by column name, with their new values) and `why`
    /// (data.md section 5; wire.md section 6). A patch that changes nothing writes nothing
    /// and appends nothing. Returns the row and whether it changed.
    pub fn update_session(
        &mut self,
        id: &str,
        patch: SessionPatch,
        why: &str,
    ) -> Result<(Session, bool)> {
        self.op(|this| {
            let before = this.view.need_session(id)?;
            let mut s = before.clone();
            let mut set = Map::new();
            fn put<T: PartialEq + Clone + Into<Value>>(
                set: &mut Map<String, Value>,
                name: &str,
                slot: &mut T,
                new: Option<T>,
            ) {
                if let Some(new) = new {
                    if *slot != new {
                        set.insert(name.to_string(), new.clone().into());
                        *slot = new;
                    }
                }
            }
            let text = |v: Option<Option<&'static str>>| v.map(|o| o.map(str::to_string));
            put(
                &mut set,
                "harness_session_path",
                &mut s.harness_session_path,
                patch.harness_session_path,
            );
            put(&mut set, "name", &mut s.name, patch.name);
            put(&mut set, "plan_id", &mut s.plan_id, patch.plan_id);
            put(&mut set, "item_id", &mut s.item_id, patch.item_id);
            put(&mut set, "cwd", &mut s.cwd, patch.cwd);
            put(&mut set, "worktree", &mut s.worktree, patch.worktree);
            put(
                &mut set,
                "perm",
                &mut s.perm,
                text(patch.perm.map(|o| o.map(PermMode::as_str))),
            );
            put(&mut set, "model", &mut s.model, patch.model);
            put(
                &mut set,
                "contract_via",
                &mut s.contract_via,
                text(patch.contract_via.map(|o| o.map(ContractVia::as_str))),
            );
            put(
                &mut set,
                "composer_dirty",
                &mut s.composer_dirty,
                patch.composer_dirty,
            );
            put(
                &mut set,
                "last_milestone_at",
                &mut s.last_milestone_at,
                patch.last_milestone_at,
            );
            put(
                &mut set,
                "harness_version",
                &mut s.harness_version,
                patch.harness_version,
            );
            if set.is_empty() {
                return Ok((before, false));
            }
            if s.plan_id != before.plan_id || s.item_id != before.item_id {
                this.check_session_refs(s.plan_id.as_deref(), s.item_id.as_deref())?;
            }
            if s.item_id != before.item_id {
                this.check_one_worker(&s)?;
            }
            schema::session_update(this.view.conn, &s)?;
            this.emit(
                EventDraft::new(EventKind::SessionChanged)
                    .subject(session_subject(&s))
                    .field("set", Value::Object(set))
                    .field("why", why),
            )?;
            Ok((s, true))
        })
    }

    /// `session.adopt` (wire.md section 8): the `live`, bound row of an agent herd did not
    /// start (no role) becomes herd's in place, after [`View::adoption_check`]. It gets the
    /// role, its plan and item, herdr's name of the agent, `contract_via = first_prompt` and
    /// the harness's own session reference when one is given and free; its permission mode
    /// stays unknown. Appends `session.adopted`, and moves the session's consumer to it, so
    /// its news starts there as a started session's starts at its `session.started`. A
    /// binding herd took for restored (data.md section 5) is herd's from here: a new
    /// `session.bound` without `restored`, for the same pane and terminal. A planner becomes
    /// its plan's planner (`plan.registered`); a worker's `todo` item goes to `running`.
    pub fn adopt_session(&mut self, id: &str, a: Adoption) -> Result<Session> {
        self.op(|this| {
            let (mut s, plan_id) = this.view.adoption_check(id, &a)?;
            s.role = Some(a.role.as_str().to_string());
            if a.name.is_some() {
                s.name = a.name.clone();
            }
            s.plan_id = plan_id;
            s.item_id = a.item.clone().filter(|_| a.role == Role::Worker);
            s.contract_via = Some(ContractVia::FirstPrompt.as_str().to_string());
            s.perm = None;
            if s.harness_session_path.is_none() {
                s.harness_session_path = a.harness_session_path.clone();
            }
            this.check_session_refs(s.plan_id.as_deref(), s.item_id.as_deref())?;
            schema::session_update(this.view.conn, &s)?;
            if !this.view.bound_by_herd(id)? {
                this.emit(
                    EventDraft::new(EventKind::SessionBound)
                        .subject(session_subject(&s))
                        .field("pane", json!(s.pane_id))
                        .field("terminal", json!(s.terminal_id)),
                )?;
            }
            let mut draft = EventDraft::new(EventKind::SessionAdopted)
                .subject(session_subject(&s))
                .field("role", a.role.as_str())
                .field("name", json!(s.name))
                .field("pane", json!(s.pane_id));
            if let Some(p) = &s.plan_id {
                draft = draft.field("plan", p.as_str());
            }
            if let Some(i) = &s.item_id {
                draft = draft.field("item", i.as_str());
            }
            let adopted = this.emit(draft)?;
            schema::consumer_save(
                this.view.conn,
                &s.id,
                &this.view.ident.epoch,
                adopted.seq,
                this.now,
            )?;
            if s.harness_session_id.is_none() {
                if let Some(hs) = &a.harness_session_id {
                    if this.view.session_by_harness_id(&s.harness, hs)?.is_none() {
                        this.report_harness_session(id, hs, Some("herdr"))?;
                    }
                }
            }
            match a.role {
                Role::Planner => {
                    if let Some(p) = &s.plan_id {
                        this.set_planner(p, Some(id))?;
                    }
                }
                Role::Worker => {
                    this.start_item_run(id, None)?;
                }
                _ => {}
            }
            this.view.need_session(id)
        })
    }

    /// Applies the harness session id of a `session_start` report by the
    /// rules of data.md section 5.
    pub fn report_harness_session(
        &mut self,
        id: &str,
        harness_session_id: &str,
        source: Option<&str>,
    ) -> Result<HarnessIdReport> {
        self.op(|this| {
            let mut s = this.view.need_session(id)?;
            let old = s.harness_session_id.clone();
            match old {
                Some(ref cur) if cur == harness_session_id => Ok(HarnessIdReport::Same),
                Some(cur) if !source.is_some_and(|src| ID_CHANGING_SOURCES.contains(&src)) => {
                    let mut draft = EventDraft::new(EventKind::SessionNested)
                        .subject(session_subject(&s))
                        .field("old", cur.as_str())
                        .field("new", harness_session_id);
                    if let Some(src) = source {
                        draft = draft.field("why", src);
                    }
                    this.emit(draft)?;
                    Ok(HarnessIdReport::Nested)
                }
                other => {
                    this.check_harness_id_free(&s.harness, harness_session_id, &s.id)?;
                    s.harness_session_id = Some(harness_session_id.to_string());
                    schema::session_update(this.view.conn, &s)?;
                    let mut draft = EventDraft::new(EventKind::SessionIdChanged)
                        .subject(session_subject(&s))
                        .field("old", json!(other))
                        .field("new", harness_session_id);
                    if let Some(src) = source {
                        draft = draft.field("why", src);
                    }
                    this.emit(draft)?;
                    Ok(match other {
                        Some(old) => HarnessIdReport::Changed { old },
                        None => HarnessIdReport::Set,
                    })
                }
            }
        })
    }

    /// `session.finish`: the closing word of a session without an item.
    /// `body` is stored as a report of the session. Appends
    /// `session.finished`.
    pub fn finish_session(
        &mut self,
        id: &str,
        text: Option<&str>,
        body: Option<&str>,
    ) -> Result<Option<i64>> {
        self.op(|this| {
            let s = this.view.need_session(id)?;
            let report = match body {
                Some(body) => Some(schema::report_insert(
                    this.view.conn,
                    None,
                    Some(id),
                    body,
                    this.now,
                )?),
                None => None,
            };
            let mut draft =
                EventDraft::new(EventKind::SessionFinished).subject(session_subject(&s));
            if let Some(text) = text {
                draft = draft.field("text", text);
            }
            if let Some(r) = report {
                draft = draft.field("report", r);
            }
            this.emit(draft)?;
            Ok(report)
        })
    }

    // --------------------------------------------------------------- commands

    fn emit_cmd(&mut self, kind: EventKind, cmd: &Command) -> Result<Event> {
        let mut draft = EventDraft::new(kind)
            .subject(Subject {
                plan: cmd.plan_id.clone(),
                item: cmd.item_id.clone(),
                session: cmd.session_id.clone(),
            })
            .cause(cmd.id.as_str())
            .field("command", cmd.id.as_str())
            .field("kind", cmd.kind.as_str())
            .field("status", cmd.status.as_str());
        if let Some(level) = &cmd.level {
            draft = draft.field("level", level.as_str());
        }
        if let Some(reason) = &cmd.reason {
            draft = draft.field("reason", reason.as_str());
        }
        // wire.md section 6: `by`, the session that submitted the command, if any. The inbox
        // rule "cmd.finished of an act command it submitted" reads it.
        if cmd.actor_kind == ActorKind::Session.as_str() {
            draft = draft.field("by", cmd.actor_id.as_str());
        }
        self.emit(draft)
    }

    /// Stores a command with the status `decide()` gave it (S4).
    ///
    /// While herd is paused an act command given as `Decided::Approved` is
    /// stored `suggested` with reason `paused`: look at the status of the
    /// command that comes back.
    ///
    /// The id is made by the client. The same id with the same kind and
    /// params is a repeat: the stored command comes back and nothing is
    /// written. The same id with anything else is `id_conflict`.
    ///
    /// From here on, events of this transaction name the command as their
    /// cause. An act command, and any command stored `refused`, `observed`
    /// or `suggested`, gets `cmd.decided` now; a command stored `done` gets
    /// the domain events the caller appends next (or, if there are none,
    /// one `cmd.finished` at commit).
    pub fn submit_command(&mut self, new: NewCommand) -> Result<Submitted> {
        self.op(|this| {
            ids::command_id(&new.id)?;
            let class = new.kind.class();
            match (class, new.decided) {
                (CommandClass::Act, Decided::Done) => {
                    return Err(Error::rule(
                        "an act command is never stored `done`: intent comes first",
                    ))
                }
                (CommandClass::Act, _) if new.expires_at.is_none() => {
                    return Err(Error::invalid(
                        "expires_at",
                        "an act command needs an expiry",
                    ))
                }
                // data.md section 3 (`commands.expires_at`): an `ack` waits
                // until the owner approves or dismisses it; every other loosening that
                // waits for the owner needs an expiry.
                (CommandClass::Loosen, Decided::Suggested)
                    if new.expires_at.is_none() && new.kind != CommandKind::Ack =>
                {
                    return Err(Error::invalid(
                        "expires_at",
                        "a loosening that waits for the owner needs an expiry",
                    ))
                }
                (
                    CommandClass::Record | CommandClass::Tighten | CommandClass::Loosen,
                    Decided::Approved,
                ) => {
                    return Err(Error::rule(
                        "only act commands wait `approved`; the others are applied when approved",
                    ))
                }
                _ => {}
            }
            // data.md section 7: while paused, a new act command is stored
            // `suggested` with reason `paused`, whoever sent it. The store
            // decides this, in the transaction that stores the command:
            // an act stored `approved` during a pause would start as soon
            // as herd is resumed, and resuming approves nothing.
            let held_by_pause = class == CommandClass::Act
                && new.decided == Decided::Approved
                && this.view.paused()?;
            let (status, reason) = if held_by_pause {
                (CommandStatus::Suggested, Some("paused".to_string()))
            } else {
                (new.decided.status(), new.reason)
            };
            let row = Command {
                id: new.id.clone(),
                kind: new.kind.as_str().to_string(),
                params: Json::object(new.params),
                actor_kind: this.origin.actor.kind.as_str().to_string(),
                actor_id: this.origin.actor.id.clone(),
                channel: this.origin.channel.as_str().to_string(),
                cause: this.origin.cause.clone(),
                plan_id: new.subject.plan,
                item_id: new.subject.item,
                session_id: new.subject.session,
                created_at: this.now,
                expires_at: new.expires_at,
                level: new.level.map(|l| l.as_str().to_string()),
                trace: new.trace.as_ref().map(Json::from_value),
                status,
                reason,
                rendered: new.rendered,
                started_at: None,
                finished_at: None,
                result: None,
                approved_by: None,
            };
            if !schema::command_insert(this.view.conn, &row)? {
                let stored = this.view.need_command(&row.id)?;
                return if stored.kind == row.kind && stored.params == row.params {
                    Ok(Submitted::Repeat(stored))
                } else {
                    Err(Error::IdConflict { id: row.id })
                };
            }
            if status == CommandStatus::Approved {
                // Who let it run is stored with it: the owner's own request on the board,
                // or herd by itself at level `auto`.
                schema::command_set_approved_by(this.view.conn, &row.id, this.approver().as_str())?;
            }
            if status.is_terminal() {
                let result = new.result.as_ref().map(Json::from_value);
                schema::command_set_finished(
                    this.view.conn,
                    &row.id,
                    this.now,
                    result.as_ref().map(Json::as_str),
                )?;
            }
            let cmd = this.view.need_command(&row.id)?;
            this.commands_written.push(cmd.id.clone());
            this.cause = Some(cmd.id.clone());
            if class == CommandClass::Act || status != CommandStatus::Done {
                this.emit_cmd(EventKind::CmdDecided, &cmd)?;
            }
            Ok(Submitted::New(cmd))
        })
    }

    /// Who approves a command in this transaction: the owner, when the owner acts on the
    /// board (a click on a card, or the owner's own request, which is the click); herd
    /// itself for every other origin, which lets a command run only because its level is
    /// `auto`. Stored as `commands.approved_by`.
    fn approver(&self) -> ApprovedBy {
        let owner_on_board =
            self.origin.actor.kind == ActorKind::Owner && self.origin.channel == Channel::Web;
        if owner_on_board {
            ApprovedBy::Owner
        } else {
            ApprovedBy::Herd
        }
    }

    fn move_command(
        &mut self,
        cmd: &Command,
        to: CommandStatus,
        reason: Option<&str>,
        result: Option<&Value>,
        event: EventKind,
    ) -> Result<Command> {
        self.move_command_as(cmd, to, reason, result, event, &Redecision::keep())
    }

    fn move_command_as(
        &mut self,
        cmd: &Command,
        to: CommandStatus,
        reason: Option<&str>,
        result: Option<&Value>,
        event: EventKind,
        again: &Redecision,
    ) -> Result<Command> {
        let result = result.map(Json::from_value);
        let trace = again.trace.as_ref().map(Json::from_value);
        let change = StatusChange {
            from: cmd.status,
            to,
            reason,
            finished_at: to.is_terminal().then_some(self.now),
            result: result.as_ref().map(Json::as_str),
            level: again.level.map(Level::as_str),
            trace: trace.as_ref().map(Json::as_str),
            approved_by: (to == CommandStatus::Approved).then(|| self.approver().as_str()),
        };
        if !schema::command_set_status(self.view.conn, &cmd.id, &change)? {
            return Err(Error::precondition(
                "state",
                format!("command {} is no longer {}", cmd.id, cmd.status),
            ));
        }
        let after = self.view.need_command(&cmd.id)?;
        self.commands_written.push(after.id.clone());
        self.emit_cmd(event, &after)?;
        Ok(after)
    }

    /// The owner approves a `suggested` command.
    ///
    /// An act command becomes `approved` and waits for the executor
    /// (`Store::record_intent`). A record, tighten or loosen command is
    /// applied in this transaction: it becomes `done` here, and the caller
    /// makes its changes next, in the same closure. While herd is paused an
    /// act command stays `suggested` and comes back unchanged.
    ///
    /// `again` is what `decide()` said when it ran for this approval
    /// (data.md section 7: approval runs the full `decide()`); the row and
    /// `cmd.approved` then carry that level and trace. An act command that
    /// becomes `approved` also stores who approved it (`approved_by`): the
    /// owner, when this transaction is the owner's on the board.
    pub fn approve_command(&mut self, id: &str, again: Redecision) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if cmd.status != CommandStatus::Suggested {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}, not suggested", cmd.status),
                ));
            }
            if cmd.expires_at.is_some_and(|at| at <= this.now) {
                return Err(Error::precondition(
                    "expired",
                    format!("command {id} has expired"),
                ));
            }
            if cmd.class() == Some(CommandClass::Act) {
                if this.view.paused()? {
                    return Ok(cmd);
                }
                let after = this.move_command_as(
                    &cmd,
                    CommandStatus::Approved,
                    None,
                    None,
                    EventKind::CmdApproved,
                    &again,
                )?;
                return Ok(after);
            }
            let after = this.move_command_as(
                &cmd,
                CommandStatus::Done,
                None,
                None,
                EventKind::CmdApproved,
                &again,
            )?;
            this.emit_cmd(EventKind::CmdFinished, &after)?;
            this.cause = Some(after.id.clone());
            Ok(after)
        })
    }

    /// Sets the `result` of a `done` command: an owner-confirmed record whose outcome is
    /// known only once the approval applies it (a verdict's `counted` and `head`). The
    /// finish time stays as it was.
    pub fn set_command_result(&mut self, id: &str, result: &Value) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if cmd.status != CommandStatus::Done {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}, not done", cmd.status),
                ));
            }
            let result = Json::from_value(result);
            schema::command_set_finished(
                this.view.conn,
                id,
                cmd.finished_at.unwrap_or(this.now),
                Some(result.as_str()),
            )?;
            this.commands_written.push(cmd.id.clone());
            this.view.need_command(id)
        })
    }

    /// Puts an `approved` command back to `suggested`: `decide()` now gives
    /// less than the command was approved for, or herd is paused. `again`
    /// is that decision; the row and `cmd.decided` then carry its level and
    /// trace. The stored approver is cleared: whoever approves it next is
    /// stored then.
    pub fn return_to_suggested(
        &mut self,
        id: &str,
        reason: &str,
        again: Redecision,
    ) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if cmd.status != CommandStatus::Approved {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}, not approved", cmd.status),
                ));
            }
            this.move_command_as(
                &cmd,
                CommandStatus::Suggested,
                Some(reason),
                None,
                EventKind::CmdDecided,
                &again,
            )
        })
    }

    /// Ends a waiting command `refused` (a failed intent check).
    pub fn refuse_command(&mut self, id: &str, reason: &str) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if !matches!(
                cmd.status,
                CommandStatus::Suggested | CommandStatus::Approved
            ) {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}", cmd.status),
                ));
            }
            this.move_command(
                &cmd,
                CommandStatus::Refused,
                Some(reason),
                None,
                EventKind::CmdFinished,
            )
        })
    }

    /// Withdraws a `suggested` command.
    pub fn dismiss_command(&mut self, id: &str) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if cmd.status != CommandStatus::Suggested {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}, not suggested", cmd.status),
                ));
            }
            this.move_command(
                &cmd,
                CommandStatus::Dismissed,
                None,
                None,
                EventKind::CmdFinished,
            )
        })
    }

    /// herdd withdraws a waiting command that has nothing left to do: a `suggested` or
    /// `approved` act moves to `dismissed` with `reason` and `{"note": note}` as its result.
    /// Used for a wake whose news was read and a reply whose question was answered in the
    /// pane (data.md section 7). A command already running or finished is left alone (false).
    pub fn withdraw_command(&mut self, id: &str, reason: &str, note: &str) -> Result<bool> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if !matches!(
                cmd.status,
                CommandStatus::Suggested | CommandStatus::Approved
            ) {
                return Ok(false);
            }
            this.move_command(
                &cmd,
                CommandStatus::Dismissed,
                Some(reason),
                Some(&serde_json::json!({ "note": note })),
                EventKind::CmdFinished,
            )?;
            Ok(true)
        })
    }

    /// Ends every waiting command whose expiry has passed (S7), one
    /// `cmd.finished` each. An expired command never runs.
    pub fn expire_commands(&mut self) -> Result<Vec<Command>> {
        self.op(|this| {
            let ids = schema::commands_expire(this.view.conn, this.now)?;
            this.after_bulk(ids, EventKind::CmdFinished)
        })
    }

    fn after_bulk(&mut self, ids: Vec<String>, event: EventKind) -> Result<Vec<Command>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let cmd = self.view.need_command(&id)?;
            self.commands_written.push(id);
            self.emit_cmd(event, &cmd)?;
            out.push(cmd);
        }
        out.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(out)
    }

    /// After a restart: every `running` command becomes `unknown` (S6), one
    /// `cmd.finished` each. Its outcome cannot be known, and it is never
    /// retried.
    pub(crate) fn running_to_unknown(&mut self) -> Result<Vec<Command>> {
        self.op(|this| {
            let ids = schema::commands_running_to_unknown(this.view.conn, this.now)?;
            this.after_bulk(ids, EventKind::CmdFinished)
        })
    }

    /// Records intent (S5): `approved` becomes `running`, in a statement
    /// that also checks expiry and pause. Only `Store::record_intent` calls
    /// this, so that the caller learns of it after the commit.
    pub(crate) fn start_command(&mut self, cmd: &Command) -> Result<Command> {
        self.op(|this| {
            if !schema::command_record_intent(this.view.conn, &cmd.id, this.now)? {
                return Err(Error::precondition(
                    "state",
                    format!("command {} could not be started", cmd.id),
                ));
            }
            let after = this.view.need_command(&cmd.id)?;
            this.commands_written.push(after.id.clone());
            this.emit_cmd(EventKind::CmdStarted, &after)?;
            Ok(after)
        })
    }

    /// Ends a `running` command. Only `Store::finish` calls this.
    pub(crate) fn finish_command(&mut self, id: &str, outcome: &Outcome) -> Result<Command> {
        self.op(|this| {
            let cmd = this.view.need_command(id)?;
            if cmd.status != CommandStatus::Running {
                return Err(Error::precondition(
                    "state",
                    format!("command {id} is {}, not running", cmd.status),
                ));
            }
            let (to, reason, result) = match outcome {
                Outcome::Done { result } => (CommandStatus::Done, None, result.as_ref()),
                Outcome::Failed { reason, result } => (
                    CommandStatus::Failed,
                    Some(reason.as_str()),
                    result.as_ref(),
                ),
                Outcome::Unknown { reason } => {
                    (CommandStatus::Unknown, Some(reason.as_str()), None)
                }
            };
            this.cause = Some(cmd.id.clone());
            this.move_command(&cmd, to, reason, result, EventKind::CmdFinished)
        })
    }

    /// Marks an expired waiting command `expired` (one row of S7).
    pub(crate) fn expire_one(&mut self, cmd: &Command) -> Result<Command> {
        self.op(|this| {
            this.move_command(
                cmd,
                CommandStatus::Expired,
                None,
                None,
                EventKind::CmdFinished,
            )
        })
    }

    // ----------------------------------------------------------------- policy

    /// Pauses or resumes. Pausing appends `policy.tightened` and moves
    /// every `approved` command back to `suggested` (S8) in the same
    /// transaction, so nothing approved survives it. Resuming appends
    /// `policy.loosened` and approves nothing. Returns the commands moved.
    pub fn set_pause(&mut self, paused: bool, reason: Option<&str>) -> Result<Vec<Command>> {
        self.op(|this| {
            if this.view.paused()? == paused && this.view.policy(schema::POLICY_PAUSE)?.is_some() {
                return Ok(Vec::new());
            }
            let mut draft = if paused {
                EventDraft::new(EventKind::PolicyTightened).field("what", "pause")
            } else {
                EventDraft::new(EventKind::PolicyLoosened).field("what", "resume")
            };
            if let Some(reason) = reason {
                draft = draft.field("detail", reason);
            }
            let e = this.emit(draft)?;
            schema::policy_set(
                this.view.conn,
                schema::POLICY_PAUSE,
                if paused { "1" } else { "0" },
                this.now,
                e.seq,
            )?;
            if !paused {
                return Ok(Vec::new());
            }
            let ids = schema::commands_approved_to_suggested(this.view.conn)?;
            this.after_bulk(ids, EventKind::CmdDecided)
        })
    }

    /// Sets a policy value the owner confirmed (S15), for example
    /// `ack:<profile file>`. `event` is the event that records it
    /// (`policy.loosened` or `policy.tightened`); the row points at it.
    /// The pause has its own method.
    pub fn set_policy(&mut self, key: &str, value: &str, event: EventDraft) -> Result<PolicyValue> {
        self.op(|this| {
            if key == schema::POLICY_PAUSE {
                return Err(Error::rule("the pause is set with set_pause"));
            }
            expect_kind(&event, POLICY_EVENTS, "a policy value")?;
            let e = this.emit(event)?;
            schema::policy_set(this.view.conn, key, value, this.now, e.seq)?;
            Ok(PolicyValue {
                key: key.to_string(),
                value: value.to_string(),
                set_at: this.now,
                cause_seq: e.seq,
            })
        })
    }

    /// Stores a lane's later start (`policy_state` row `start:<lane>`), replacing the lane's
    /// earlier one, and appends `policy.loosened` with `what: "start"`, the lane as `detail`,
    /// its `light`, `starts_at`, `until` and `command`.
    pub fn put_lane_start(&mut self, start: &LaneStart) -> Result<LaneStart> {
        self.op(|this| {
            ids::lane_name(&start.lane).map_err(|_| Error::invalid("lane name", &start.lane))?;
            let e = this.emit(
                EventDraft::new(EventKind::PolicyLoosened)
                    .field("what", "start")
                    .field("detail", start.lane.as_str())
                    .field("light", start.light.as_str())
                    .field("starts_at", herd_protocol::format_ms(start.starts_at))
                    .field("until", start.until.map(herd_protocol::format_ms))
                    .field("command", start.command.as_str()),
            )?;
            schema::policy_set(
                this.view.conn,
                &LaneStart::key(&start.lane),
                &start.value(),
                this.now,
                e.seq,
            )?;
            Ok(LaneStart {
                cause_seq: e.seq,
                ..start.clone()
            })
        })
    }

    /// Takes a lane's later start away when it opens: the transaction appends the event that
    /// says so (`lane.opened` or `lane.skipped`). `None` when the lane had none.
    pub fn take_lane_start(&mut self, lane: &str) -> Result<Option<LaneStart>> {
        self.op(|this| {
            let Some(row) = this.view.policy(&LaneStart::key(lane))? else {
                return Ok(None);
            };
            schema::policy_delete(this.view.conn, &row.key)?;
            this.bare_change.get_or_insert("a later start");
            Ok(LaneStart::from_row(&row))
        })
    }

    /// Cancels a lane's later start and appends `policy.tightened` with `what: "start"`, the
    /// lane as `detail` and `why` (`lit`: the lane was turned Lit). `None` when the lane had
    /// none.
    pub fn cancel_lane_start(&mut self, lane: &str, why: &str) -> Result<Option<LaneStart>> {
        self.op(|this| {
            let Some(start) = this.take_lane_start(lane)? else {
                return Ok(None);
            };
            this.emit(
                EventDraft::new(EventKind::PolicyTightened)
                    .field("what", "start")
                    .field("detail", lane)
                    .field("why", why)
                    .field("command", start.command.as_str()),
            )?;
            Ok(Some(start))
        })
    }

    /// Stores a grant and appends `grant.created` and `policy.loosened`.
    pub fn create_grant(&mut self, new: NewGrant) -> Result<Grant> {
        self.store_grant(new, None)
    }

    /// Stores the switch of a lane: a grant of origin `lane` that names the lane and the
    /// light (`dim` or `dark`) it switches the lane to. It has no plan or repository of its
    /// own: the lane's match is its scope. Appends what [`Tx::create_grant`] appends, with
    /// `lane` and `light` on `grant.created`.
    pub fn create_lane_grant(
        &mut self,
        new: NewGrant,
        lane: &str,
        light: herd_protocol::Light,
    ) -> Result<Grant> {
        if new.origin != herd_protocol::GrantOrigin::Lane {
            return Err(Error::invalid("grant origin", new.origin.as_str()));
        }
        if new.plan_id.is_some() || new.repo.is_some() {
            return Err(Error::invalid(
                "grant scope",
                "a lane grant has no plan or repository",
            ));
        }
        ids::lane_name(lane).map_err(|_| Error::invalid("lane name", lane))?;
        self.store_grant(new, Some((lane, light)))
    }

    fn store_grant(
        &mut self,
        new: NewGrant,
        switch: Option<(&str, herd_protocol::Light)>,
    ) -> Result<Grant> {
        self.op(|this| {
            if switch.is_none() && new.origin == herd_protocol::GrantOrigin::Lane {
                return Err(Error::invalid(
                    "grant origin",
                    "a lane grant names its lane",
                ));
            }
            if !matches!(new.level, Level::Click | Level::Auto) {
                return Err(Error::invalid("grant level", new.level.as_str()));
            }
            if let Some(k) = new.kinds.iter().find(|k| k.class() != CommandClass::Act) {
                return Err(Error::invalid("grant kind", k.as_str()));
            }
            if new.expires_at <= this.now {
                return Err(Error::invalid(
                    "expires_at",
                    "a grant must end later than now",
                ));
            }
            ids::command_id(&new.id).map_err(|_| Error::invalid("grant id", &new.id))?;
            if this.view.grant(&new.id)?.is_some() {
                return Err(Error::precondition(
                    "state",
                    format!("grant {} exists", new.id),
                ));
            }
            let kinds: Vec<&str> = new.kinds.iter().map(|k| k.as_str()).collect();
            let subject = Subject {
                plan: new.plan_id.clone(),
                ..Subject::default()
            };
            // The row first, then its event: the row names the event by
            // the seq it is about to get.
            let seq = this.next_seq;
            let grant = Grant {
                id: new.id,
                origin: new.origin.as_str().to_string(),
                plan_id: new.plan_id,
                repo: new.repo,
                kinds: Json::from_value(&json!(kinds)),
                level: new.level.as_str().to_string(),
                created_at: this.now,
                expires_at: new.expires_at,
                revoked_at: None,
                cause_seq: seq,
                lane: switch.map(|(lane, _)| lane.to_string()),
                light: switch.map(|(_, light)| light.as_str().to_string()),
            };
            schema::grant_insert(this.view.conn, &grant)?;
            let mut created = EventDraft::new(EventKind::GrantCreated)
                .subject(subject.clone())
                .field("grant", grant.id.as_str())
                .field("kinds", json!(kinds))
                .field("level", grant.level.as_str())
                .field("expires_at", grant.expires_at);
            if let Some((lane, light)) = switch {
                created = created.field("lane", lane).field("light", light.as_str());
            }
            let e = this.emit(created)?;
            if e.seq != seq {
                return Err(Error::rule(format!(
                    "grant {} names event {seq} and its event is {}",
                    grant.id, e.seq
                )));
            }
            this.emit(
                EventDraft::new(EventKind::PolicyLoosened)
                    .subject(subject)
                    .field("what", "grant")
                    .field("detail", grant.id.as_str()),
            )?;
            Ok(grant)
        })
    }

    /// Adds a hold to an item (profile.md section 3, "Lanes"): the item is forced Lit while
    /// it has one, and no lane grant applies to it. The one way a hold is made, for every
    /// source: `lit.force` calls it with [`HoldSource::Force`], herd's own guards with theirs.
    /// `by` says who made it: the caller of a `lit.force`, or the caller whose change herd
    /// answered with the hold.
    ///
    /// An item has one hold per source, and one per source and caller where the source says
    /// so ([`HoldSource::per_caller`]). A hold made again in that place replaces the one
    /// there and no other, so no caller changes a hold of another caller or one herd made.
    /// A tightening: appends `policy.tightened` (`what: "lit"`) with the hold. Returns the
    /// hold in force and whether it is new: false when it was there already with this
    /// reason, from this actor. A `takeover` hold is made only by [`Tx::take_over`].
    pub fn hold_lit(
        &mut self,
        item_id: &str,
        source: HoldSource,
        by: &Actor,
        reason: &str,
    ) -> Result<(LitHold, bool)> {
        let holder = holder_of(source, by)?;
        self.hold_lit_inner(item_id, source, holder, by, reason, None)
    }

    /// As [`Tx::hold_lit`], once for each head of the item's pull request: herd's own hold
    /// for something it read at `head` (a hard stop). `None` when a hold of `source` on the
    /// item already named `head`, whether or not it is still there: a hold the owner lifted
    /// is not made again for the same head. The `policy.tightened` event carries `head`.
    pub fn hold_lit_at_head(
        &mut self,
        item_id: &str,
        source: HoldSource,
        by: &Actor,
        reason: &str,
        head: &str,
    ) -> Result<Option<(LitHold, bool)>> {
        if head.is_empty() {
            return Err(Error::invalid("head", "a hold for a head names the head"));
        }
        if schema::lit_held_at_head(self.view.conn, item_id, source.as_str(), head)? {
            return Ok(None);
        }
        let holder = holder_of(source, by)?;
        self.hold_lit_inner(item_id, source, holder, by, reason, Some(head))
            .map(Some)
    }

    /// Makes or replaces the hold of `source` and `holder` on an item: empty `holder` for a
    /// source with one hold per item, the caller for `force`, the session for `takeover`.
    fn hold_lit_inner(
        &mut self,
        item_id: &str,
        source: HoldSource,
        holder: String,
        by: &Actor,
        reason: &str,
        head: Option<&str>,
    ) -> Result<(LitHold, bool)> {
        self.op(|this| {
            let item = this
                .view
                .item(item_id)?
                .ok_or_else(|| Error::not_found("item", item_id))?;
            if reason.trim().is_empty() {
                return Err(Error::invalid("reason", "say why the item is forced Lit"));
            }
            let there = schema::lit_holds(this.view.conn, item_id)?
                .into_iter()
                .find(|h| h.source == source.as_str() && h.holder == holder);
            if let Some(h) = there {
                if h.reason == reason && h.by_kind == by.kind.as_str() && h.by_id == by.id {
                    return Ok((h, false));
                }
            }
            let mut hold = LitHold {
                item_id: item.id.clone(),
                source: source.as_str().to_string(),
                holder,
                reason: reason.to_string(),
                by_kind: by.kind.as_str().to_string(),
                by_id: by.id.clone(),
                made_at: this.now,
                cause_seq: 0,
            };
            let mut draft = EventDraft::new(EventKind::PolicyTightened)
                .subject(this.item_subject(&item))
                .field("what", "lit")
                .field("detail", item_id)
                .field("reason", reason)
                .field("hold", hold.id())
                .field("source", source.as_str())
                .field("by", json!({"kind": hold.by_kind, "id": hold.by_id}));
            if let Some(head) = head {
                draft = draft.field("head", head);
            }
            let e = this.emit(draft)?;
            hold.cause_seq = e.seq;
            schema::lit_hold_put(this.view.conn, &hold)?;
            Ok((hold, true))
        })
    }

    /// Lifts the holds of an item that `ids` names ([`LitHold::id`]), and no other. Lane
    /// grants apply to the item again once it has no hold left. Every named hold must be
    /// there, or nothing is lifted (`precondition`, reason `changed`). A loosening (I4):
    /// appends one `policy.loosened` (`what: "lit"`) that lists the holds lifted and says how
    /// many are left. Returns the holds lifted; with no id, nothing happens.
    pub fn clear_lit(&mut self, item_id: &str, ids: &[String]) -> Result<Vec<LitHold>> {
        self.op(|this| {
            let item = this
                .view
                .item(item_id)?
                .ok_or_else(|| Error::not_found("item", item_id))?;
            let holds = schema::lit_holds(this.view.conn, item_id)?;
            let mut lifted: Vec<LitHold> = Vec::new();
            for id in ids {
                if lifted.iter().any(|h| &h.id() == id) {
                    continue;
                }
                match holds.iter().find(|h| &h.id() == id) {
                    Some(h) => lifted.push(h.clone()),
                    None => {
                        return Err(Error::Precondition {
                            reason: "changed",
                            message: format!("item {item_id} has no hold {id} now"),
                        })
                    }
                }
            }
            if lifted.is_empty() {
                return Ok(lifted);
            }
            let wire: Vec<_> = lifted.iter().map(LitHold::wire).collect();
            this.emit(
                EventDraft::new(EventKind::PolicyLoosened)
                    .subject(this.item_subject(&item))
                    .field("what", "lit")
                    .field("detail", item_id)
                    .field("holds", json!(wire))
                    .field("left", (holds.len() - lifted.len()) as i64),
            )?;
            for h in &lifted {
                schema::lit_hold_delete(this.view.conn, h)?;
            }
            Ok(lifted)
        })
    }

    // ------------------------------------------------------------------ guards

    /// Takes a session over for `by` (wire.md section 8, "Take over and hand back"): the
    /// session is `held` until [`Tx::hand_back`], and herd types nothing into it and parks
    /// every act on it that is not the owner's own. Each act on the session that waits now (a
    /// card, or approved and waiting for the pane) is parked at once: `dismissed`, reason
    /// `held`. A tightening: appends `session.taken_over` with who holds it, the mode it had
    /// and what was parked. A session held already stays as it is ([`TakeOver::Already`]).
    ///
    /// The session's item, when it has one, is forced Lit as well (profile.md section 3,
    /// "Lanes"): a hold of source `takeover` whose holder is the session, so no lane's switch
    /// reaches the item's other commands while the owner works in the session. Its hand back
    /// lifts that hold and no other.
    pub fn take_over(
        &mut self,
        session_id: &str,
        by: &Actor,
        reason: Option<&str>,
    ) -> Result<TakeOver> {
        self.op(|this| {
            let t = this.take_over_inner(session_id, by, reason, None)?;
            if !matches!(t, TakeOver::Taken { .. }) {
                return Ok(t);
            }
            let s = this.view.need_session(session_id)?;
            let Some(item) = s.item_id.as_deref() else {
                return Ok(t);
            };
            let name = s.name.as_deref().unwrap_or(&s.id);
            let why = match reason {
                Some(r) => format!("{name} is taken over ({r})"),
                None => format!("{name} is taken over"),
            };
            this.hold_lit_inner(item, HoldSource::Takeover, s.id.clone(), by, &why, None)?;
            Ok(t)
        })
    }

    /// herd's own hold of a session herdr restored outside herd's flags (profile.md section
    /// 5, "Sandbox"): as [`Tx::take_over`] by herdd, whose `session.taken_over` names the
    /// `terminal` of the agent it holds, so herd holds each such agent once
    /// ([`View::held_agent`]). It forces no item Lit: the restart that ends it runs at the
    /// level the item's lane gives it. It lasts until `session.restart` starts the session
    /// again, or the owner hands it back.
    pub fn hold_restored(
        &mut self,
        session_id: &str,
        terminal: &str,
        reason: &str,
    ) -> Result<TakeOver> {
        let by = Actor {
            kind: ActorKind::Herdd,
            id: String::new(),
        };
        self.take_over_inner(session_id, &by, Some(reason), Some(terminal))
    }

    fn take_over_inner(
        &mut self,
        session_id: &str,
        by: &Actor,
        reason: Option<&str>,
        terminal: Option<&str>,
    ) -> Result<TakeOver> {
        self.op(|this| {
            let s = this.view.need_session(session_id)?;
            let before = this.view.guard(session_id)?;
            if let Some(g) = before.as_ref().filter(|g| g.mode == GuardMode::Held) {
                return Ok(TakeOver::Already(g.clone()));
            }
            let from = before.map(|g| g.mode).unwrap_or(GuardMode::Free);
            let waiting: Vec<Command> =
                schema::commands_of_session(this.view.conn, session_id, None)?
                    .into_iter()
                    .filter(|c| {
                        matches!(c.status, CommandStatus::Suggested | CommandStatus::Approved)
                            && CommandKind::parse(&c.kind)
                                .is_ok_and(|k| k.class() == CommandClass::Act)
                    })
                    .collect();
            let mut parked = Vec::new();
            for c in &waiting {
                this.move_command(
                    c,
                    CommandStatus::Dismissed,
                    Some("held"),
                    Some(&json!({ "note": PARKED_NOTE })),
                    EventKind::CmdFinished,
                )?;
                parked.push(c.id.clone());
            }
            let mut guard = Guard {
                session: s.id.clone(),
                mode: GuardMode::Held,
                by: by.clone(),
                since: this.now,
                reason: reason.map(str::to_string),
                back_to: from,
                cause_seq: 0,
            };
            let mut draft = EventDraft::new(EventKind::SessionTakenOver)
                .subject(session_subject(&s))
                .field("by", json!({"kind": by.kind.as_str(), "id": by.id}))
                .field("from", from.as_str())
                .field("parked", json!(parked));
            if let Some(r) = reason {
                draft = draft.field("reason", r);
            }
            if let Some(t) = terminal {
                draft = draft.field("terminal", t);
            }
            let e = this.emit(draft)?;
            guard.cause_seq = e.seq;
            schema::policy_set(
                this.view.conn,
                &Guard::key(session_id),
                &guard.value(),
                this.now,
                e.seq,
            )?;
            Ok(TakeOver::Taken { guard, parked })
        })
    }

    /// Ends the hold of a session (wire.md section 8): it goes back to the mode it had when
    /// it was taken over. What herd parked meanwhile stays as it ended, and the result names
    /// it (`dropped`): herdd looks again at herd's own afterwards. `reply` names the
    /// `pane.reply` that carries the owner's note, when there is one. A loosening (I4):
    /// appends `session.handed_back`, and lifts the session's `takeover` hold, when it is
    /// still there, with [`Tx::clear_lit`]; every other hold of its item stays. A session
    /// that is not held is `precondition` (`state`).
    pub fn hand_back(&mut self, session_id: &str, reply: Option<&str>) -> Result<HandBack> {
        self.op(|this| {
            let s = this.view.need_session(session_id)?;
            let Some(held) = this
                .view
                .guard(session_id)?
                .filter(|g| g.mode == GuardMode::Held)
            else {
                return Err(Error::Precondition {
                    reason: "state",
                    message: format!(
                        "session {session_id} is not held: there is nothing to hand back"
                    ),
                });
            };
            let dropped: Vec<String> = this
                .view
                .parked(session_id, held.since)?
                .into_iter()
                .map(|c| c.id)
                .collect();
            let mode = held.back_to;
            let e = this.emit(
                EventDraft::new(EventKind::SessionHandedBack)
                    .subject(session_subject(&s))
                    .field(
                        "held_by",
                        json!({"kind": held.by.kind.as_str(), "id": held.by.id}),
                    )
                    .field("since", herd_protocol::format_ms(held.since))
                    .field("mode", mode.as_str())
                    .field("dropped", json!(dropped))
                    .field("reply", json!(reply)),
            )?;
            let after = Guard {
                session: s.id.clone(),
                mode,
                by: held.by.clone(),
                since: this.now,
                reason: None,
                back_to: GuardMode::Free,
                cause_seq: e.seq,
            };
            schema::policy_set(
                this.view.conn,
                &Guard::key(session_id),
                &after.value(),
                this.now,
                e.seq,
            )?;
            let taken = schema::lit_holds_all(this.view.conn)?
                .into_iter()
                .find(|h| h.source == HoldSource::Takeover.as_str() && h.holder == s.id);
            if let Some(h) = taken {
                this.clear_lit(&h.item_id, &[h.id()])?;
            }
            Ok(HandBack {
                held,
                mode,
                dropped,
            })
        })
    }

    /// Sets the guard mode of a session that is not held: `free` or `guarded` (wire.md
    /// section 8, `session.guard`). To `guarded` is a tightening and appends
    /// `policy.tightened`, to `free` a loosening and appends `policy.loosened`, each with
    /// `what: "guard"`. A held session is `precondition` (`held`). Returns the mode it had,
    /// and nothing changes (no event) when it had this mode already.
    pub fn set_guard(
        &mut self,
        session_id: &str,
        mode: GuardMode,
        by: &Actor,
    ) -> Result<GuardMode> {
        self.op(|this| {
            if mode == GuardMode::Held {
                return Err(Error::invalid(
                    "guard mode",
                    "a session is held by take_over",
                ));
            }
            let s = this.view.need_session(session_id)?;
            let before = this.view.guard(session_id)?;
            let from = before.as_ref().map(|g| g.mode).unwrap_or(GuardMode::Free);
            if from == GuardMode::Held {
                return Err(Error::Precondition {
                    reason: "held",
                    message: format!(
                        "session {session_id} is held: hand it back first, and it goes back \
                         to its mode then"
                    ),
                });
            }
            if from == mode {
                return Ok(from);
            }
            let kind = match mode {
                GuardMode::Guarded => EventKind::PolicyTightened,
                _ => EventKind::PolicyLoosened,
            };
            let e = this.emit(
                EventDraft::new(kind)
                    .subject(session_subject(&s))
                    .field("what", "guard")
                    .field("detail", session_id)
                    .field("mode", mode.as_str())
                    .field("from", from.as_str())
                    .field("by", json!({"kind": by.kind.as_str(), "id": by.id})),
            )?;
            let g = Guard {
                session: s.id.clone(),
                mode,
                by: by.clone(),
                since: this.now,
                reason: None,
                back_to: GuardMode::Free,
                cause_seq: e.seq,
            };
            schema::policy_set(
                this.view.conn,
                &Guard::key(session_id),
                &g.value(),
                this.now,
                e.seq,
            )?;
            Ok(from)
        })
    }

    /// Clamps a live grant to a tightened `[away]` (or, for a switch, to its lane's tightened
    /// tables): keeps only `kinds` and ends
    /// it no later than `expires_at`. With no kind left, or an end not later than now, the
    /// grant ends (`grant.ended`, `why: "clamped"`); otherwise it is narrowed in place
    /// (`policy.tightened`, `what: "grant"`, with the kinds and end it keeps). False when there
    /// was nothing to change.
    pub fn clamp_grant(
        &mut self,
        id: &str,
        kinds: &[herd_protocol::CommandKind],
        expires_at: Ms,
    ) -> Result<bool> {
        self.op(|this| {
            let grant = this
                .view
                .grant(id)?
                .ok_or_else(|| Error::not_found("grant", id))?;
            if grant.revoked_at.is_some() {
                return Ok(false);
            }
            let subject = Subject {
                plan: grant.plan_id.clone(),
                ..Subject::default()
            };
            let names: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
            if names.is_empty() || expires_at <= this.now {
                if !schema::grant_revoke(this.view.conn, id, this.now)? {
                    return Ok(false);
                }
                this.emit(
                    EventDraft::new(EventKind::GrantEnded)
                        .subject(subject.clone())
                        .field("grant", id)
                        .field("why", "clamped"),
                )?;
                this.emit(
                    EventDraft::new(EventKind::PolicyTightened)
                        .subject(subject)
                        .field("what", "grant")
                        .field("detail", id),
                )?;
                return Ok(true);
            }
            let text = serde_json::to_string(&names).unwrap_or_else(|_| "[]".into());
            if grant.kinds.to_value() == json!(names) && grant.expires_at <= expires_at {
                return Ok(false);
            }
            let ends = expires_at.min(grant.expires_at);
            if !schema::grant_narrow(this.view.conn, id, &text, ends)? {
                return Ok(false);
            }
            this.emit(
                EventDraft::new(EventKind::PolicyTightened)
                    .subject(subject)
                    .field("what", "grant")
                    .field("detail", id)
                    .field("kinds", json!(names))
                    .field("expires_at", ends),
            )?;
            Ok(true)
        })
    }

    /// Revokes a grant and appends `grant.ended` and `policy.tightened`.
    /// False when it was already revoked.
    pub fn revoke_grant(&mut self, id: &str) -> Result<bool> {
        self.end_grant(id, "revoked")
    }

    /// Ends a grant as [`Tx::revoke_grant`] does, with `why` on `grant.ended`: `revoked`, or
    /// `demoted` when herd sets a lane Lit for its grades. False when it had ended already.
    pub fn end_grant(&mut self, id: &str, why: &str) -> Result<bool> {
        self.op(|this| {
            let grant = this
                .view
                .grant(id)?
                .ok_or_else(|| Error::not_found("grant", id))?;
            if !schema::grant_revoke(this.view.conn, id, this.now)? {
                return Ok(false);
            }
            let subject = Subject {
                plan: grant.plan_id,
                ..Subject::default()
            };
            this.emit(
                EventDraft::new(EventKind::GrantEnded)
                    .subject(subject.clone())
                    .field("grant", id)
                    .field("why", why),
            )?;
            this.emit(
                EventDraft::new(EventKind::PolicyTightened)
                    .subject(subject)
                    .field("what", "grant")
                    .field("detail", id),
            )?;
            Ok(true)
        })
    }

    /// Counts against a cap (S11) and returns the new count. A counter has
    /// no event of its own, so the transaction must append one (the event
    /// of whatever is being counted).
    pub fn count(&mut self, name: &str, window_start: Ms) -> Result<i64> {
        self.count_by(name, window_start, 1)
    }

    /// Adds `by` to a counter's window and returns its new count: an amount rather than one
    /// more, such as the supervisor's cost in millionths of a dollar.
    pub fn count_by(&mut self, name: &str, window_start: Ms, by: i64) -> Result<i64> {
        self.op(|this| {
            let n = schema::counter_bump(this.view.conn, name, window_start, by)?;
            this.bare_change.get_or_insert("a counter");
            Ok(n)
        })
    }

    // ------------------------------------------------------------- the ledger

    /// Stores how a read of a session's transcript went and, when `rows` is given, replaces
    /// the session's rows of the cost ledger with them. The ledger is observed, as a fact's
    /// refresh is, so it has no event (data.md R1).
    pub fn put_ledger(&mut self, read: &LedgerRead, rows: Option<&[LedgerRow]>) -> Result<()> {
        self.op(|this| {
            if let Some(rows) = rows {
                schema::ledger_put(this.view.conn, &read.session_id, rows)?;
            }
            schema::ledger_read_put(this.view.conn, read)
        })
    }

    /// Replaces what every lane with a budget spent today (no event, as for the ledger).
    pub fn put_lane_spend(&mut self, rows: &[LaneSpend]) -> Result<()> {
        self.op(|this| schema::lane_spend_put(this.view.conn, rows))
    }

    // ---------------------------------------------------- facts and incidents

    /// Stores the whole current state of one subject (S9).
    ///
    /// A snapshot equal to the stored one moves only `fetched_at` and
    /// appends nothing (the exception of data.md R1). A new or different
    /// snapshot is stored and `on_change` (a `fact.changed`) is appended; the previous
    /// snapshot comes back so the caller can open and close incidents in
    /// this same transaction.
    pub fn put_fact(
        &mut self,
        source: FactSource,
        subject: &str,
        head: &str,
        snapshot: &Value,
        on_change: EventDraft,
    ) -> Result<FactOutcome> {
        self.op(|this| {
            expect_kind(&on_change, &[EventKind::FactChanged], "a changed fact")?;
            let fact = Fact {
                source: source.as_str().to_string(),
                subject: subject.to_string(),
                head: head.to_string(),
                snapshot: Json::from_value(snapshot),
                fetched_at: this.now,
            };
            let previous = this.view.fact(source, subject)?;
            if let Some(prev) = &previous {
                if prev.head == fact.head && prev.snapshot == fact.snapshot {
                    schema::fact_touch(this.view.conn, &fact.source, &fact.subject, this.now)?;
                    return Ok(FactOutcome::Unchanged);
                }
            }
            schema::fact_store(this.view.conn, &fact)?;
            let e = this.emit(
                on_change
                    .field("source", source.as_str())
                    .field("subject", subject)
                    .field("head", head),
            )?;
            Ok(FactOutcome::Changed {
                previous,
                seq: e.seq,
            })
        })
    }

    /// Opens an incident (S10). An incident is (`kind`, `subject`, `head`)
    /// and opens at most once ever: `signal.<kind>` is appended only when
    /// the row was inserted. None means nothing was opened.
    ///
    /// `source` records who opened it; the signal's payload
    /// carries it. Two sources look at what is open for the same (`kind`, `subject`) first:
    /// - `Herdr`: while any such incident is open, nothing is written (None).
    /// - `Report`: an open `herdr` or `ask` one is taken over: its source becomes `report`,
    ///   no event is appended, and it comes back. While a `report` one is open, nothing is
    ///   written.
    /// - `Ask` (`herd ask`): while any such incident is open, nothing is written, so a
    ///   question never turns an open permission request into one a reply may pass.
    /// - `Herd` follows S10 alone (a `pr.threads` incident per new comment, for example).
    ///
    /// Every `session.*` signal has subject `session:<id>` (data.md section 6); `about`
    /// gets that session, and its plan and item from the session row, so the signal event
    /// carries them.
    pub fn open_incident(
        &mut self,
        kind: IncidentKind,
        subject: &str,
        head: &str,
        about: Subject,
        source: IncidentSource,
    ) -> Result<Option<Incident>> {
        self.op(|this| {
            let mut about = about;
            if kind.as_str().starts_with("session.") {
                let sid = subject.strip_prefix("session:").ok_or_else(|| {
                    Error::invalid(
                        "incident subject",
                        format!("{kind} needs session:<id>, not {subject}"),
                    )
                })?;
                if about.session.as_deref().is_some_and(|s| s != sid) {
                    return Err(Error::invalid(
                        "incident subject",
                        format!(
                            "{subject} is about another session than {:?}",
                            about.session
                        ),
                    ));
                }
                about.session = Some(sid.to_string());
                if let Some(s) = this.view.session(sid)? {
                    if about.plan.is_none() {
                        about.plan = s.plan_id;
                    }
                    if about.item.is_none() {
                        about.item = s.item_id;
                    }
                }
            }
            if source != IncidentSource::Herd {
                let open = schema::incidents_open_for(this.view.conn, kind.as_str(), subject)?;
                if source == IncidentSource::Report {
                    // The report takes over what herdr opened. A report also takes
                    // over an open `herd ask` question, so a permission request never hides
                    // behind a question that a reply may pass. The episode is the same, so no
                    // second signal (an exception to data.md R1).
                    if let Some(h) = open.iter().find(|i| {
                        i.source_is(IncidentSource::Herdr) || i.source_is(IncidentSource::Ask)
                    }) {
                        schema::incident_set_source(
                            this.view.conn,
                            h.id,
                            IncidentSource::Report.as_str(),
                        )?;
                        return this.view.incident(h.id);
                    }
                }
                if !open.is_empty() {
                    return Ok(None);
                }
            }
            let seq = this.next_seq;
            let Some(id) = schema::incident_open(
                this.view.conn,
                kind.as_str(),
                subject,
                head,
                about.item.as_deref(),
                about.session.as_deref(),
                this.now,
                seq,
            )?
            else {
                return Ok(None);
            };
            schema::incident_set_source(this.view.conn, id, source.as_str())?;
            let e = this.emit(
                EventDraft::new(EventKind::Signal(kind))
                    .subject(about)
                    .field("incident", id)
                    .field("subject", subject)
                    .field("head", head)
                    .field("source", source.as_str()),
            )?;
            debug_assert_eq!(e.seq, seq);
            this.view.incident(id)
        })
    }

    /// Closes an incident and appends `signal.closed`. False when it was
    /// closed already. The event carries the incident's session and item, and the plan of
    /// the session (or of the item).
    pub fn close_incident(&mut self, id: i64) -> Result<bool> {
        self.op(|this| {
            let inc = this
                .view
                .incident(id)?
                .ok_or_else(|| Error::not_found("incident", id.to_string()))?;
            let mut plan = None;
            if let Some(sid) = &inc.session_id {
                plan = this.view.session(sid)?.and_then(|s| s.plan_id);
            }
            if plan.is_none() {
                if let Some(iid) = &inc.item_id {
                    plan = this.view.item(iid)?.map(|i| i.plan_id);
                }
            }
            if !schema::incident_close(this.view.conn, id, this.now, this.next_seq)? {
                return Ok(false);
            }
            this.drop_answered_replies(&inc)?;
            this.emit(
                EventDraft::new(EventKind::SignalClosed)
                    .subject(Subject {
                        plan,
                        item: inc.item_id,
                        session: inc.session_id,
                    })
                    .field("incident", id)
                    .field("kind", inc.kind.as_str())
                    .field("subject", inc.subject.as_str())
                    .field("head", inc.head.as_str()),
            )?;
            Ok(true)
        })
    }

    /// A `herd ask` question (an `ask` incident) closed before a reply the owner sent for it
    /// was typed: the owner answered in the pane. Every `pane.reply` of that session made
    /// while the question was open and not yet typed (`suggested` or `approved`) is
    /// withdrawn with a note, and one notice says so, so it is never typed later as a stray
    /// prompt. A reply that is `running` is the one that answered it and is left alone.
    fn drop_answered_replies(&mut self, inc: &Incident) -> Result<()> {
        let Some(sid) = inc.session_id.as_deref() else {
            return Ok(());
        };
        if inc.kind != IncidentKind::SessionBlocked.as_str() || !inc.source_is(IncidentSource::Ask)
        {
            return Ok(());
        }
        let held: Vec<Command> = schema::commands_of_session(
            self.view.conn,
            sid,
            Some(CommandKind::PaneReply.as_str()),
        )?
        .into_iter()
        .filter(|c| {
            matches!(c.status, CommandStatus::Suggested | CommandStatus::Approved)
                && c.created_at >= inc.opened_at
        })
        .collect();
        let note = "the question was answered in the pane before this reply was typed";
        let mut dropped = Vec::new();
        for c in held {
            if self.withdraw_command(&c.id, "answered", note)? {
                dropped.push(c.id);
            }
        }
        if !dropped.is_empty() {
            self.emit(
                EventDraft::new(EventKind::NoticeRaised)
                    .subject(Subject::session(sid))
                    .field("kind", "reply_dropped")
                    .field(
                        "text",
                        format!(
                            "session {sid}: the question was answered in the pane, so herd did \
                             not type your reply ({})",
                            dropped.join(", ")
                        ),
                    ),
            )?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ cursor

    /// Removes every event before `keep_from` from the oldest end of the
    /// log. The newest event is never removed (data.md R1a). A reader whose
    /// cursor now points before the oldest event kept gets `gap` with
    /// reason `pruned`.
    pub(crate) fn prune_events(&mut self, keep_from: &Cursor) -> Result<usize> {
        self.op(|this| {
            if keep_from.epoch != this.view.ident.epoch {
                return Err(Error::invalid("cursor", keep_from.to_string()));
            }
            schema::events_delete_before(this.view.conn, keep_from.seq)
        })
    }

    /// Saves a reader's cursor (S13). No event (data.md R1). The cursor
    /// must be a valid position of the current log.
    pub fn save_cursor(&mut self, name: &str, cursor: &Cursor) -> Result<()> {
        self.op(|this| {
            if name.is_empty() {
                return Err(Error::invalid("consumer", name));
            }
            // A cursor behind the oldest event kept may still be saved: the
            // reader gets `gap` when it reads, which is the truth.
            match this.view.check_cursor(cursor) {
                Ok(_) => {}
                Err(Error::Gap(g)) if g.reason == crate::error::GapReason::Pruned => {}
                Err(e) => return Err(e),
            }
            schema::consumer_save(this.view.conn, name, &cursor.epoch, cursor.seq, this.now)
        })
    }
}

const PLAN_EVENTS: &[EventKind] = &[EventKind::PlanRegistered, EventKind::PlanImported];
const POLICY_EVENTS: &[EventKind] = &[EventKind::PolicyLoosened, EventKind::PolicyTightened];

/// An operation that takes "the event of this change" from the caller
/// accepts only the kinds that describe such a change.
fn expect_kind(event: &EventDraft, allowed: &[EventKind], of: &str) -> Result<()> {
    if allowed.contains(&event.kind) {
        return Ok(());
    }
    let names: Vec<&str> = allowed.iter().map(|k| k.as_str()).collect();
    Err(Error::rule(format!(
        "{} is not the event of {of}; expected {}",
        event.kind,
        names.join(" or ")
    )))
}

fn with_plan(mut event: EventDraft, plan: &str) -> EventDraft {
    if event.subject.plan.is_none() {
        event.subject.plan = Some(plan.to_string());
    }
    event
}

fn session_subject(s: &Session) -> Subject {
    Subject {
        plan: s.plan_id.clone(),
        item: s.item_id.clone(),
        session: Some(s.id.clone()),
    }
}

/// The holder of a hold of `source` made for `by` ([`LitHold::holder`]): the caller for a
/// source with one hold per caller, empty for one with one hold per item. A `takeover`
/// hold's holder is its session, so only [`Tx::take_over`] makes one.
fn holder_of(source: HoldSource, by: &Actor) -> Result<String> {
    match source {
        HoldSource::Takeover => Err(Error::invalid(
            "source",
            "a takeover hold is made by take_over",
        )),
        s if s.per_caller() => Ok(by.key()),
        _ => Ok(String::new()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::inject::{CountingEntropy, ManualClock};
    use crate::store::{OpenOptions, Store};

    fn open(dir: &std::path::Path) -> Store {
        let options = OpenOptions::new(dir.join("herd.db"), "7f3a9c21", "example")
            .clock(Arc::new(ManualClock::new(1_795_000_000_000)))
            .entropy(Arc::new(CountingEntropy::default()));
        Store::open(options).unwrap().0
    }

    fn notice() -> EventDraft {
        EventDraft::new(EventKind::NoticeRaised)
    }

    #[test]
    fn an_operation_that_fails_after_writing_makes_the_commit_impossible() {
        // Every operation of the public API checks before it writes, so
        // this builds the case by hand: an operation that writes a row and
        // then fails. The closure swallows the error and returns Ok.
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let head = store.head();
        let out = store
            .write(Origin::herdd(), |tx| {
                let half: Result<()> = tx.op(|t| {
                    t.emit(notice())?;
                    Err(Error::invalid("test", "fails after its first write"))
                });
                assert!(half.is_err());
                // Every later operation is refused …
                let later = tx.append_event(notice());
                assert!(matches!(later, Err(Error::Rule(_))), "{later:?}");
                Ok::<_, Error>("the closure went on")
            })
            .wait();
        // … and so is the commit.
        match out {
            Err(Error::Rule(m)) => {
                assert!(m.contains("fails after its first write"), "{m}");
                assert!(m.contains("is not committed"), "{m}");
            }
            other => panic!("the transaction must not commit: {other:?}"),
        }
        assert_eq!(store.head(), head);
        assert_eq!(store.read(|v| v.head()).wait().unwrap(), head);
        // The store works on.
        store
            .write(Origin::herdd(), |tx| tx.append_event(notice()))
            .wait()
            .unwrap();
        assert_eq!(store.head().seq, head.seq + 1);
    }

    #[test]
    fn an_operation_that_fails_before_writing_leaves_the_transaction_usable() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let head = store.head();
        let event = store
            .write(Origin::herdd(), |tx| {
                let nothing: Result<()> = tx.op(|t| {
                    t.cause = Some("c_never_stored".into());
                    Err(Error::invalid("test", "fails before it writes"))
                });
                assert!(nothing.is_err());
                // Not even the cause it had set is left.
                assert_eq!(tx.cause, None);
                tx.append_event(notice())
            })
            .wait()
            .unwrap();
        assert_eq!(event.cause, None);
        assert_eq!(store.head().seq, head.seq + 1);
    }

    #[test]
    fn a_failure_inside_an_operation_that_had_written_is_noticed_at_the_outer_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let out = store
            .write(Origin::herdd(), |tx| {
                let _ = tx.op(|t| {
                    t.emit(notice())?;
                    // The inner one fails cleanly; the outer one has a row.
                    t.op(|_| Err::<(), _>(Error::invalid("test", "inner")))
                });
                Ok::<_, Error>(())
            })
            .wait();
        assert!(matches!(out, Err(Error::Rule(_))), "{out:?}");
    }
}

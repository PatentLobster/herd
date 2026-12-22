//! The `cmd.submit` pipeline, `cmd.approve`, `cmd.dismiss`, the record kinds
//! and the expiry sweep.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use herd_profile::policy::DecidedAs;
use herd_profile::{ack, rights};
use herd_protocol::act::CheckCaller;
use herd_protocol::kinds::{
    verdict_counts, Ack, FactsRefresh, GrantCreate, GrantRevoke, ItemClose, ItemCreate,
    ItemMilestone, ItemReport, ItemSet, ItemVerdict, LaneSkip, LaneSwitch, LitClear, LitForce,
    MessagePost, PlanRegister, PolicyPause, SessionFinish, SessionGuard, SessionHandBack,
    SessionTakeOver, SupervisorSwitch, CLEAR_HOLDS_MAX,
};
use herd_protocol::types::{CmdApproveParams, CmdIdParams, CmdResult, CmdSubmitParams};
use herd_protocol::{
    parse_ms, ActorKind, CommandClass, CommandKind, CommandStatus, DoneRule, ErrorBody, ErrorCode,
    EventKind, GuardMode, ItemState, Level, Milestone, Role, SessionState, SupervisorMode, Verdict,
};
use herd_store::model::{
    Command, CommandFilter, Decided, EventDraft, Item, ItemPatch, NewCommand, NewItem, NewPlan,
    Origin, Redecision, SessionFilter, Subject, Submitted, TakeOver, TransitionData,
};
use herd_store::{MilestoneOpts, Tx};
use serde_json::{json, Map, Value};

use crate::dispatch::in_skeleton;
use crate::profile_watch;
use crate::resolve;
use crate::state::Shared;
use crate::wire::{self, store_error, to_value, Caller};

pub(crate) const ACT_TTL_MS: i64 = 10 * 60 * 1000;

tokio::task_local! {
    /// Set by a hand back under `[hand_back] parked = "cards"` ([`crate::revisit`]) while it
    /// files herd's parked acts again: an act `decide()` would run by itself waits at `click`
    /// for the owner instead. A level below `click` stays as it is.
    pub(crate) static AT_CLICK: bool;
}

/// The reason an act waits under [`AT_CLICK`].
const AT_CLICK_REASON: &str =
    "handed back: herd filed it again after your hold, and [hand_back] parked = \"cards\" has \
     it wait for your click";

pub(crate) fn result(c: &Command, spooled: bool) -> Value {
    to_value(&CmdResult {
        command: wire::command(c),
        dry_run: false,
        spooled,
    })
}

fn check_caller(c: &Caller) -> CheckCaller {
    CheckCaller {
        actor: c.actor,
        session: c.session_id().map(str::to_string),
        role: c.role(),
        owner_web: c.owner_web(),
        rule: c.rule.clone(),
    }
}

/// `cmd.submit`.
pub(crate) async fn submit(
    shared: &Arc<Shared>,
    caller: &Caller,
    mut p: CmdSubmitParams,
    spooled_at: Option<String>,
) -> Result<Value, ErrorBody> {
    herd_protocol::ids::command_id(&p.id).map_err(|e| ErrorBody::bad_param("id", e.to_string()))?;
    let kind =
        CommandKind::parse(&p.kind).map_err(|e| ErrorBody::bad_param("kind", e.to_string()))?;
    if !in_skeleton(kind) {
        // A forge nudge says what it needs (`detail.needs = "forge"`).
        return Err(herd_protocol::kinds::unsupported(kind));
    }
    herd_protocol::kinds::check_params(kind, &p.params)?;
    // profile.md section 6: herd's supervisor files its few kinds and nothing else.
    if caller.actor == ActorKind::Supervisor && !rights::SUPERVISOR_KINDS.contains(&kind) {
        return Err(ErrorBody::new(
            ErrorCode::Refused,
            format!("herd's supervisor may not file {kind}"),
        )
        .detail("reason", "not_allowed"));
    }
    if kind == CommandKind::SupervisorMode {
        let s = SupervisorSwitch::from_map(p.params.clone())?;
        supervisor_switchable(shared, &s)?;
        supervisor_until(shared, &s).await?;
    }
    // cli.md section 1: an act names its session by id, agent name or pane; the one
    // resolver turns it into the id the kind checks.
    if kind.class() == CommandClass::Act || guard_kind(kind) {
        if let Some(r) = p.params.get("session").and_then(Value::as_str) {
            let (r, herdr) = (r.to_string(), lifetime(shared));
            let id = shared
                .store
                .read(move |v| Ok::<_, herd_store::Error>(resolve::session_ref(v, &r, &herdr)))
                .await
                .map_err(store_error)??;
            p.params.insert("session".into(), json!(id));
        }
    }
    let expires_at = match &p.expires_at {
        Some(t) => {
            Some(parse_ms(t).map_err(|e| ErrorBody::bad_param("expires_at", e.to_string()))?)
        }
        None => None,
    };
    let stored = match kind.class() {
        CommandClass::Record => record(shared, caller, kind, &p, spooled_at).await?,
        CommandClass::Act => {
            if shared.stopping.load(Ordering::SeqCst) {
                return Err(ErrorBody::new(ErrorCode::Unavailable, "herdd is stopping")
                    .detail("what", "herdd"));
            }
            act(shared, caller, kind, &p, expires_at).await?
        }
        CommandClass::Tighten => {
            if p.dry_run {
                if guard_kind(kind) {
                    guard_caller(caller, kind)?;
                }
                return Ok(dry_run_of(
                    shared,
                    caller,
                    kind,
                    &p,
                    expires_at,
                    CommandStatus::Done,
                ));
            }
            Stored::Cmd(Box::new(tighten(shared, caller, kind, &p).await?))
        }
        CommandClass::Loosen => {
            if p.dry_run {
                let only_lit = kind == CommandKind::LaneSwitch
                    && LaneSwitch::from_map(p.params.clone()).is_ok_and(|s| s.only_lit());
                let guards = kind == CommandKind::SessionGuard
                    && SessionGuard::from_map(p.params.clone())
                        .is_ok_and(|g| g.parsed_mode() == GuardMode::Guarded);
                if guard_kind(kind) {
                    guard_caller(caller, kind)?;
                }
                // A supervisor mode below the one it has only tightens.
                let lower = match SupervisorSwitch::from_map(p.params.clone()) {
                    Ok(s) if kind == CommandKind::SupervisorMode => {
                        let now = shared
                            .store
                            .read(|v| crate::supervisor::mode_of(v).map(|m| m.0))
                            .await
                            .map_err(store_error)?;
                        s.mode <= now
                    }
                    _ => false,
                };
                let status = if kind == CommandKind::SessionAdopt {
                    crate::adopt::dry_run(shared, caller, &mut p.params).await?
                } else if caller.owner_web() || only_lit || guards || lower {
                    CommandStatus::Done
                } else {
                    CommandStatus::Suggested
                };
                return Ok(dry_run_of(shared, caller, kind, &p, expires_at, status));
            }
            Stored::Cmd(Box::new(
                loosen(shared, caller, kind, &p, expires_at).await?,
            ))
        }
    };
    let cmd = match stored {
        Stored::DryRun(v) => return Ok(v),
        Stored::Cmd(c) => *c,
    };
    // `herd register` from the pane of an agent herd did not start adopts it as well.
    let cmd = match kind {
        CommandKind::PlanRegister => match PlanRegister::from_map(p.params.clone()) {
            Ok(r) => crate::adopt::after_register(shared, caller, &r.plan, cmd).await,
            Err(_) => cmd,
        },
        _ => cmd,
    };
    let cmd = match p.wait_ms {
        Some(ms) if ms > 0 && !cmd.status.is_terminal() => wait_terminal(shared, &cmd.id, ms).await,
        _ => cmd,
    };
    Ok(result(&cmd, false))
}

/// What a submit stored: the command, or (dry run) what would have been stored.
pub(crate) enum Stored {
    Cmd(Box<Command>),
    DryRun(Value),
}

fn dry_run_value(c: &Command) -> Value {
    to_value(&CmdResult {
        command: wire::command(c),
        dry_run: true,
        spooled: false,
    })
}

/// A dry run of a tighten or loosen: what the status would be, nothing written.
fn dry_run_of(
    shared: &Shared,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
    expires_at: Option<i64>,
    status: CommandStatus,
) -> Value {
    dry_run_value(&Command {
        id: p.id.clone(),
        kind: kind.as_str().to_string(),
        params: herd_store::model::Json::object(p.params.clone()),
        actor_kind: caller.actor.as_str().to_string(),
        actor_id: caller.session_id().unwrap_or("").to_string(),
        channel: caller.channel.as_str().to_string(),
        cause: None,
        plan_id: None,
        item_id: None,
        session_id: None,
        created_at: shared.now(),
        expires_at,
        level: None,
        trace: None,
        status,
        reason: None,
        rendered: None,
        started_at: None,
        finished_at: None,
        result: None,
        approved_by: None,
    })
}

async fn wait_terminal(shared: &Shared, id: &str, ms: u64) -> Command {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let cid = id.to_string();
        let c = shared
            .store
            .read(move |v| v.command(&cid))
            .await
            .ok()
            .flatten();
        let Some(c) = c else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let now = tokio::time::Instant::now();
        if c.status.is_terminal() || now >= deadline {
            return c;
        }
        let head = shared.store.head();
        let _ = tokio::time::timeout(
            (deadline - now).min(Duration::from_millis(500)),
            shared.store.wait_for_events(&head),
        )
        .await;
    }
}

/// Stores a command `refused` with a reason (rights, act-check refusals).
async fn store_refused(
    shared: &Shared,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
    reason: &str,
    expires_at: Option<i64>,
) -> Result<Command, ErrorBody> {
    let mut new = NewCommand::new(p.id.clone(), kind, Decided::Refused)
        .params(Value::Object(p.params.clone()))
        .reason(reason);
    if kind.class() == CommandClass::Act {
        new = new.expires_at(expires_at.unwrap_or(shared.now() + ACT_TTL_MS));
    }
    let origin = caller.origin();
    let mismatch = caller.ctx_mismatch;
    // An act names its session by id once the reference is resolved: a refused act on a row
    // herd started keeps that session (and its plan and item) as its subject, so the rules
    // that look for the commands of one session or item find it and do not file it again.
    // A row herd did not start (no role) is never made a command's subject.
    let named = match kind.class() {
        CommandClass::Act => p
            .params
            .get("session")
            .and_then(Value::as_str)
            .filter(|s| herd_protocol::ids::session_id(s).is_ok())
            .map(str::to_string),
        _ => None,
    };
    // A refused `dispatch.next` or `review.start` keeps its item as its subject for the same
    // reason: the dispatch and review rules read the commands of one item.
    let item = matches!(kind, CommandKind::DispatchNext | CommandKind::ReviewStart)
        .then(|| p.params.get("item").and_then(Value::as_str))
        .flatten()
        .map(str::to_string);
    shared
        .store
        .write(origin, move |tx| {
            if mismatch {
                tx.annotate("ctx_mismatch", true);
            }
            if let Some(sid) = &named {
                if let Some(row) = tx.session(sid)?.filter(|r| r.role.is_some()) {
                    new = new.subject(Subject {
                        plan: row.plan_id,
                        item: row.item_id,
                        session: Some(row.id),
                    });
                }
            }
            if let Some(row) = item.as_deref().map(|i| tx.item(i)).transpose()?.flatten() {
                new = new.subject(Subject {
                    plan: Some(row.plan_id),
                    item: Some(row.id),
                    session: None,
                });
            }
            tx.submit_command(new).map(|s| s.command().clone())
        })
        .await
        .map_err(store_error)
}

async fn act(
    shared: &Arc<Shared>,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
    expires_at: Option<i64>,
) -> Result<Stored, ErrorBody> {
    let Some(exec) = shared.executor().cloned() else {
        return Err(ErrorBody::new(ErrorCode::Unavailable, "no executor").detail("what", "herdd"));
    };
    // A repeat answers the stored command, whatever changed since.
    let cid = p.id.clone();
    if let Ok(Some(existing)) = shared.store.read(move |v| v.command(&cid)).await {
        if existing.kind == kind.as_str() && same_request(&existing, &p.params) {
            return Ok(Stored::Cmd(Box::new(existing)));
        }
        return Err(ErrorBody::new(
            ErrorCode::IdConflict,
            format!("command {} exists with other params", p.id),
        ));
    }
    // A PR session starts from the PR as the forge last read it: read it first when its fact
    // is missing or stale (the act check refuses when there is still none).
    if kind == CommandKind::PrSessionStart {
        if let Ok(q) = herd_protocol::kinds::PrSessionStart::from_map(p.params.clone()) {
            if let Some(pr) = herd_forge::PrRef::new(&q.repo, q.pr) {
                let _ = crate::forge::ensure_fresh(shared, vec![pr]).await;
            }
        }
    }
    // So does a review, on the PR its item records.
    if kind == CommandKind::ReviewStart {
        if let Ok(q) = herd_protocol::kinds::ReviewStart::from_map(p.params.clone()) {
            let row = shared
                .store
                .read(move |v| v.item(&q.item))
                .await
                .ok()
                .flatten();
            if let Some(pr) =
                row.and_then(|r| herd_forge::PrRef::new(r.repo.as_deref()?, r.pr_number?))
            {
                let _ = crate::forge::ensure_fresh(shared, vec![pr]).await;
            }
        }
    }
    // A merge is checked on the PR as GitHub has it now (the run reads it once more).
    if kind == CommandKind::PrMerge {
        if let Ok(q) = herd_protocol::kinds::PrMerge::from_map(p.params.clone()) {
            let row = shared
                .store
                .read(move |v| v.item(&q.item))
                .await
                .ok()
                .flatten();
            if let Some(pr) =
                row.and_then(|r| herd_forge::PrRef::new(r.repo.as_deref()?, r.pr_number?))
            {
                let _ = crate::forge::read_now(shared, vec![pr]).await;
            }
        }
    }
    let check = exec
        .check(kind, p.params.clone(), check_caller(caller), None)
        .await;
    let ac = match check {
        Ok(ac) => ac,
        Err(r) if r.stored => {
            return store_refused(shared, caller, kind, p, &r.reason, expires_at)
                .await
                .map(|c| Stored::Cmd(Box::new(c)))
        }
        Err(r) => return Err(r.to_error()),
    };
    // wire.md section 7: a session.start shows harness, perm and model in its params, so the
    // owner sees them before approving, and intent starts exactly those (a profile that no
    // longer allows them ends the command refused at intent).
    let params = shown_params(kind, &p.params, &ac.facts);
    let d = &ac.decision;
    // A parked act filed again under `parked = "cards"` waits for the click it would skip.
    let capped = d.as_ == DecidedAs::Approved && AT_CLICK.try_with(|on| *on).unwrap_or(false);
    let (decided, reason) = match d.as_ {
        DecidedAs::Approved if capped => (Decided::Suggested, Some(AT_CLICK_REASON.to_string())),
        DecidedAs::Refused(r) => (Decided::Refused, Some(r.to_string())),
        DecidedAs::Observed => (Decided::Observed, d.reason.clone()),
        DecidedAs::Suggested => (
            Decided::Suggested,
            Some(d.reason.clone().unwrap_or_else(|| {
                format!(
                    "level {}: waiting for the owner",
                    d.level.map(|l| l.as_str()).unwrap_or("suggest")
                )
            })),
        ),
        DecidedAs::Approved => (Decided::Approved, None),
    };
    if p.dry_run {
        let c = Command {
            id: p.id.clone(),
            kind: kind.as_str().to_string(),
            params: herd_store::model::Json::object(params.clone()),
            actor_kind: caller.actor.as_str().to_string(),
            actor_id: caller.session_id().unwrap_or("").to_string(),
            channel: caller.channel.as_str().to_string(),
            cause: None,
            plan_id: ac.facts.plan.clone(),
            item_id: ac.facts.item.clone(),
            session_id: ac.facts.session.clone(),
            created_at: shared.now(),
            expires_at,
            level: if capped { Some(Level::Click) } else { d.level }
                .map(|l| l.as_str().to_string()),
            trace: None,
            status: decided.status(),
            reason,
            rendered: ac.facts.rendered.clone(),
            started_at: None,
            finished_at: None,
            result: None,
            approved_by: None,
        };
        return Ok(Stored::DryRun(dry_run_value(&c)));
    }
    let mut new = NewCommand::new(p.id.clone(), kind, decided)
        .params(Value::Object(params))
        .subject(Subject {
            plan: ac.facts.plan.clone(),
            item: ac.facts.item.clone(),
            session: ac.facts.session.clone(),
        })
        .expires_at(expires_at.unwrap_or(shared.now() + ACT_TTL_MS));
    new.level = if capped { Some(Level::Click) } else { d.level };
    new.trace = Some(d.trace.clone());
    new.reason = reason;
    new.rendered = ac.facts.rendered.clone();
    let origin = caller.origin();
    let mismatch = caller.ctx_mismatch;
    let stored = shared
        .store
        .write(origin, move |tx| {
            if mismatch {
                tx.annotate("ctx_mismatch", true);
            }
            tx.submit_command(new).map(|s| s.command().clone())
        })
        .await
        .map_err(store_error)?;
    if stored.status == CommandStatus::Approved {
        exec.run(&stored.id);
    }
    Ok(Stored::Cmd(Box::new(stored)))
}

/// The params stored for an act: what the client sent, plus for `session.start` and
/// `dispatch.next` the harness, permission mode and model the act check resolved.
fn shown_params(
    kind: CommandKind,
    sent: &Map<String, Value>,
    facts: &herd_protocol::act::ActFacts,
) -> Map<String, Value> {
    let mut params = sent.clone();
    if matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext) {
        if let Some(h) = &facts.harness {
            params.insert("harness".into(), json!(h));
        }
        if let Some(pm) = facts.perm {
            params.insert("perm".into(), json!(pm.as_str()));
        }
        if let Some(m) = &facts.model {
            params.insert("model".into(), json!(m));
        }
    }
    // `pr.merge` names the whole head the gate passed, so the owner sees what is merged.
    if kind == CommandKind::PrMerge {
        if let Some(sha) = &facts.sha {
            params.insert("sha".into(), json!(sha));
        }
    }
    params
}

/// A repeat of an act submit: every key the client sent has the stored value, and the
/// stored params add only what [`shown_params`] adds.
fn same_request(existing: &Command, sent: &Map<String, Value>) -> bool {
    let Value::Object(stored) = existing.params.to_value() else {
        return false;
    };
    let shown = |k: &str| match existing.kind.as_str() {
        "pr.merge" => k == "sha",
        _ => matches!(k, "harness" | "perm" | "model"),
    };
    // A `sha` a repeat sends may be the prefix of the one stored.
    let same = |k: &String, v: &Value| match (existing.kind.as_str(), k.as_str(), v, stored.get(k))
    {
        ("pr.merge", "sha", Value::String(sent), Some(Value::String(full))) => {
            herd_protocol::kinds::verdict_counts(sent, Some(full))
        }
        _ => stored.get(k) == Some(v),
    };
    sent.iter().all(|(k, v)| same(k, v)) && stored.keys().all(|k| sent.contains_key(k) || shown(k))
}

/// When the current herdr connection began; None while herdr is not connected.
pub(crate) fn connected_since(shared: &Shared) -> Option<herd_protocol::Ms> {
    shared.observer().and_then(|o| o.connected_since())
}

/// The herdr connection as the session resolver reads it: when it began, whether herdr
/// is outside its reconnect grace (`ObserverPort::settled`), and the terminals herdr has
/// listed since (`ObserverPort::terminals`).
pub(crate) fn lifetime(shared: &Shared) -> resolve::Lifetime {
    resolve::Lifetime {
        since: connected_since(shared),
        settled: shared.observer().is_some_and(|o| o.settled()),
        terminals: shared.observer().map(|o| o.terminals()).unwrap_or_default(),
    }
}

fn not_allowed() -> &'static str {
    "not_allowed"
}

/// The reason a message from a session to a reviewer is refused.
const REVIEWER_HEARS: &str =
    "not_allowed: a reviewer gets messages only from its plan's planner and the owner";

/// The item a record is about: given, or the caller's item. A spooled record carries its
/// item explicitly (wire.md section 9: nothing is resolved at replay, because the pane may
/// belong to another session by then).
fn item_of(caller: &Caller, given: &Option<String>, spooled: bool) -> Result<String, ErrorBody> {
    if let Some(i) = given {
        return Ok(i.clone());
    }
    if spooled {
        return Err(ErrorBody::bad_param(
            "item",
            "a spooled record names its item; nothing is resolved at replay",
        ));
    }
    caller
        .session
        .as_ref()
        .filter(|_| caller.actor == ActorKind::Session)
        .and_then(|s| s.item_id.clone())
        .ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::NotFound,
                "no item: the caller is not a session with an item; name the item",
            )
            .detail("item", Value::Null)
        })
}

/// data.md section 4 "who may write an item", through the one rights table.
fn may_write_item(
    tx: &Tx<'_>,
    caller: &Caller,
    kind: CommandKind,
    item: &str,
) -> herd_store::Result<bool> {
    let session = caller
        .session
        .as_ref()
        .filter(|_| caller.actor == ActorKind::Session);
    let own_item = session.is_some_and(|s| s.item_id.as_deref() == Some(item));
    let plans_it = match (session, rights::plan_of_item(item)) {
        (Some(s), Some(plan)) => tx.plans_of_planner(&s.id)?.iter().any(|p| p.id == plan),
        _ => false,
    };
    Ok(rights::may(
        kind,
        &rights::Who {
            actor: caller.actor,
            role: caller.role(),
            own_item,
            plans_it,
        },
    ))
}

async fn record(
    shared: &Arc<Shared>,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
    spooled_at: Option<String>,
) -> Result<Stored, ErrorBody> {
    let params = p.params.clone();
    let spooled = spooled_at.is_some();
    // Resolve what needs the caller before the transaction.
    let item_ref = match kind {
        CommandKind::ItemMilestone => {
            let m = ItemMilestone::from_map(params.clone())?;
            Some(item_of(caller, &m.item, spooled)?)
        }
        CommandKind::ItemReport => {
            let r = ItemReport::from_map(params.clone())?;
            Some(item_of(caller, &r.item, spooled)?)
        }
        _ => None,
    };
    let mut pre = pre_record(shared, caller, kind, &params, item_ref.as_deref()).await?;
    pre.item = item_ref;
    if matches!(kind, CommandKind::ItemSet | CommandKind::PlanImport) {
        pre.lanes = crate::lanes::MoveGuard::of(&shared.profile());
    }
    if kind == CommandKind::SessionFinish && caller.session_id().is_none() {
        return Err(
            ErrorBody::new(ErrorCode::NotFound, "session.finish needs a session caller")
                .detail("session", Value::Null),
        );
    }
    let id = p.id.clone();
    let caller2 = caller.clone();
    let origin = caller.origin();
    let dry = p.dry_run;
    let since = lifetime(shared);
    let res = shared
        .store
        .write(origin, move |tx| {
            if caller2.ctx_mismatch {
                tx.annotate("ctx_mismatch", true);
            }
            if caller2.actor == ActorKind::Local {
                tx.annotate("unattributed", true);
            }
            if let Some(at) = &spooled_at {
                tx.annotate("spooled_at", at.as_str());
            }
            let c = apply_record(tx, &caller2, kind, &id, params, &since, &pre)?;
            if dry {
                // wire.md section 8: a dry run decides and shows; the transaction is rolled
                // back, so nothing of it is kept.
                return Err(RecErr::DryRun(Box::new(c)));
            }
            Ok(c)
        })
        .await;
    match res {
        Ok(c) => Ok(Stored::Cmd(Box::new(c))),
        Err(RecErr::DryRun(c)) => Ok(Stored::DryRun(dry_run_value(&c))),
        Err(RecErr::Body(b)) => Err(b),
        Err(RecErr::Store(e)) => Err(store_error(e)),
    }
}

/// What a record needs from outside its transaction: the forge read of the ready gate of a
/// `pr_merged` item (data.md section 4: facts older than `facts_max_age_s` are read once) and
/// the outcome of `facts.refresh`.
#[derive(Default)]
pub(crate) struct Pre {
    /// The item a milestone or a report names, resolved for the caller.
    item: Option<String>,
    /// The gate's read failed, or the forge is off: why.
    forge_stale: Option<String>,
    /// The result of `facts.refresh`.
    refresh: Option<Value>,
    /// For `item.set` and `plan.import`: the lanes the change may move an item between.
    lanes: crate::lanes::MoveGuard,
    /// For a `merge` verdict: the item's acceptance criteria, read from its note now.
    criteria: Option<crate::review::Criteria>,
    /// For a verdict: the profile, whose breaker on fix rounds a reviewer's `fix` counts
    /// towards.
    profile: Option<Arc<herd_profile::ActiveProfile>>,
    /// For a reviewer's `merge` verdict: why what its table cites isn't in the tree at the
    /// verdict's head, or None when it is (or it cites nothing herd can check).
    cited: Option<String>,
}

async fn pre_record(
    shared: &Arc<Shared>,
    caller: &Caller,
    kind: CommandKind,
    params: &Map<String, Value>,
    item: Option<&str>,
) -> Result<Pre, ErrorBody> {
    let mut pre = Pre::default();
    match kind {
        CommandKind::ItemMilestone => {
            let Ok(m) = ItemMilestone::from_map(params.clone()) else {
                return Ok(pre);
            };
            let Some(item) = item.map(str::to_string) else {
                return Ok(pre);
            };
            if m.milestone != Milestone::Ready || m.force {
                return Ok(pre);
            }
            let row = shared
                .store
                .read(move |v| v.item(&item))
                .await
                .ok()
                .flatten();
            let Some(row) = row.filter(|r| r.done_rule == DoneRule::PrMerged) else {
                return Ok(pre);
            };
            let Some(pr) = row
                .repo
                .as_deref()
                .and_then(|r| herd_forge::PrRef::new(r, row.pr_number?))
            else {
                return Ok(pre);
            };
            // The gate decides on the head GitHub has now, not on the one a recent poll saw.
            if let Err(why) = crate::forge::read_now(shared, vec![pr]).await {
                pre.forge_stale = Some(why);
            }
        }
        CommandKind::FactsRefresh => {
            let p = FactsRefresh::from_map(params.clone())?;
            pre.refresh = Some(refresh_now(shared, &p).await?);
        }
        // The criteria a `merge` needs evidence for, from the note as it is now.
        CommandKind::ItemVerdict => {
            let Ok(v) = ItemVerdict::from_map(params.clone()) else {
                return Ok(pre);
            };
            pre.profile = Some(shared.profile());
            if v.verdict == Verdict::Merge {
                let id = v.item.clone();
                let row = shared.store.read(move |r| r.item(&id)).await.ok().flatten();
                let note = row.as_ref().and_then(|i| i.note_path.clone());
                pre.criteria = Some(crate::review::criteria(note).await);
                // What a reviewer's table cites must be in the tree at the head it names.
                let reviewer =
                    caller.actor == ActorKind::Session && caller.role() == Some(Role::Reviewer);
                if let (true, Some(row)) = (reviewer, row) {
                    let (dirs, sha) = cite_dirs(shared, &row, &v.sha).await;
                    pre.cited = crate::review::check_cited(dirs, sha, v.evidence.clone()).await;
                }
            }
        }
        _ => {}
    }
    Ok(pre)
}

/// Where herd looks for the commit a verdict names, and that commit: the worktrees and
/// folders of the item's sessions, newest first, then the clone of its repository under
/// `repos_root`. The commit is the item's head when `sha` names it (a verdict may give a
/// prefix), else `sha` as given.
async fn cite_dirs(
    shared: &Arc<Shared>,
    row: &herd_store::model::Item,
    sha: &str,
) -> (Vec<std::path::PathBuf>, String) {
    let r = row.clone();
    let (sessions, head) = shared
        .store
        .read(move |v| {
            let sessions = v.sessions(&SessionFilter {
                plan: None,
                item: Some(r.id.clone()),
                states: Vec::new(),
            })?;
            Ok::<_, herd_store::Error>((sessions, v.item_head(&r)?))
        })
        .await
        .unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut sessions = sessions;
    sessions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    for s in &sessions {
        for d in [&s.worktree, &s.cwd].into_iter().flatten() {
            let d = std::path::PathBuf::from(d);
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    let root = shared
        .profile()
        .profile
        .as_ref()
        .map(|p| p.paths.repos_root.clone());
    if let (Some(root), Some(repo)) = (root, row.repo.as_deref()) {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        dirs.push(std::path::Path::new(&root).join(name));
    }
    let sha = match head {
        Some(h) if verdict_counts(sha, Some(&h)) => h,
        _ => sha.to_string(),
    };
    (dirs, sha)
}

/// `facts.refresh` (wire.md section 8): reads the subject's facts again now, at most once per
/// subject per `facts_max_age_s`. A plan, or an item with no PR yet, is a whole poll (the
/// search finds a PR its worker opened by the branch); an item with a PR reads that PR.
async fn refresh_now(shared: &Arc<Shared>, p: &FactsRefresh) -> Result<Value, ErrorBody> {
    let (subject, item) = match (&p.plan, &p.item) {
        (Some(plan), _) => {
            let pl = plan.clone();
            if shared
                .store
                .read(move |v| v.plan(&pl))
                .await
                .ok()
                .flatten()
                .is_none()
            {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no plan {plan}"))
                        .detail("plan", plan.clone()),
                );
            }
            (format!("plan:{plan}"), None)
        }
        (None, Some(item)) => {
            let it = item.clone();
            let Some(row) = shared.store.read(move |v| v.item(&it)).await.ok().flatten() else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item.clone()),
                );
            };
            (format!("item:{item}"), Some(row))
        }
        _ => return Err(ErrorBody::bad_param("plan", "give plan or item")),
    };
    let cfg = match crate::forge::config(shared) {
        Ok(c) => c,
        Err(why) => return Ok(json!({"refreshed": false, "forge": "off", "why": why})),
    };
    let now = shared.now();
    {
        let mut seen = crate::state::lock(&shared.forge.refreshed);
        if let Some(at) = seen.get(&subject) {
            if now - at < cfg.max_age_ms {
                return Ok(json!({
                    "refreshed": false,
                    "forge": "ok",
                    "why": "read less than watch.facts_max_age_s ago",
                    "next_at": herd_protocol::format_ms(at + cfg.max_age_ms),
                }));
            }
        }
        seen.insert(subject, now);
    }
    let only = item
        .as_ref()
        .and_then(|i| herd_forge::PrRef::new(i.repo.as_deref()?, i.pr_number?))
        .map(|pr| vec![pr]);
    Ok(match crate::forge::read(shared, &cfg, only).await {
        Ok(()) => json!({"refreshed": true, "forge": "ok"}),
        Err(why) => json!({"refreshed": false, "forge": "failed", "why": why}),
    })
}

/// The forge part of the ready gate of a `pr_merged` item (data.md section 4): a PR is
/// recorded and open, the checks on its head are green (or there are none), and no review
/// thread that counts is open (every thread resolved or answered after
/// the reviewer's last comment). Err: the facts are stale (`facts_stale`).
fn forge_gate(
    tx: &Tx<'_>,
    row: &herd_store::model::Item,
    pre: &Pre,
) -> Result<(Vec<String>, Option<String>), ErrorBody> {
    let mut failed = Vec::new();
    if row.repo.is_none() || row.pr_number.is_none() {
        failed.push("pr: none recorded (herd item set REF pr=OWNER/REPO#N)".to_string());
        return Ok((failed, None));
    }
    let fact = crate::forge::pr_fact(tx, row).map_err(store_error)?;
    let (pr, snap) = match (fact, &pre.forge_stale) {
        (Some((pr, snap, _)), None) => (pr, snap),
        (_, Some(_)) | (None, None) => {
            let why = pre
                .forge_stale
                .clone()
                .unwrap_or_else(|| "herd has not read this PR yet".into());
            return Err(ErrorBody::new(
                ErrorCode::Precondition,
                format!("not ready: the forge facts are stale ({why})"),
            )
            .detail("reason", "facts_stale")
            .detail("needs", "forge")
            .detail("why", why));
        }
    };
    let state = snap["state"].as_str().unwrap_or("open");
    if state != "open" {
        failed.push(format!("pr: {} is {state}", pr.short()));
    }
    let full = snap["head"].as_str().unwrap_or_default();
    let head: String = full.chars().take(7).collect();
    let names = |key: &str| -> Vec<&str> {
        snap["checks"][key]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    // The checks count only when GitHub reported them on the head itself: a rollup of an
    // older commit says nothing of this one.
    let ran_on = snap["checks"]["sha"].as_str();
    let state = snap["checks"]["state"].as_str().unwrap_or("none");
    if state != "none" && ran_on != Some(full) {
        failed.push(match ran_on {
            Some(sha) => format!(
                "checks: GitHub has not reported checks on the head {head} yet (the ones it \
                 reported ran on {})",
                &sha[..7.min(sha.len())]
            ),
            None => format!("checks: herd can't tell which commit the checks ran on, not {head}"),
        });
    } else {
        match state {
            "failure" => {
                let names = names("failed");
                let names = if names.is_empty() {
                    "some checks".to_string()
                } else {
                    names.join(", ")
                };
                failed.push(format!("checks: {names} failing on {head}"));
            }
            "pending" => {
                let names = names("pending");
                failed.push(if names.is_empty() {
                    format!("checks: still running on {head}")
                } else {
                    format!("checks: {} still running on {head}", names.join(", "))
                });
            }
            _ => {}
        }
    }
    let open = snap["threads"]["counted"].as_array().map_or(0, Vec::len);
    if open > 0 {
        failed.push(format!(
            "threads: {open} open that count (herd item threads {})",
            row.id
        ));
    }
    let passed = (failed.is_empty() && !full.is_empty()).then(|| full.to_string());
    Ok((failed, passed))
}

pub(crate) enum RecErr {
    Store(herd_store::Error),
    Body(ErrorBody),
    /// A dry run's result; returned as an error so the transaction rolls back.
    DryRun(Box<Command>),
}

impl From<herd_store::Error> for RecErr {
    fn from(e: herd_store::Error) -> RecErr {
        RecErr::Store(e)
    }
}

impl From<ErrorBody> for RecErr {
    fn from(e: ErrorBody) -> RecErr {
        RecErr::Body(e)
    }
}

/// A milestone with its `commit` (wire.md section 8: recorded as `land_sha`).
fn apply_milestone(tx: &mut Tx<'_>, item: &str, m: &ItemMilestone) -> herd_store::Result<()> {
    if let Some(sha) = &m.commit {
        tx.set_item(
            item,
            ItemPatch {
                land_sha: Some(Some(sha.clone())),
                ..ItemPatch::default()
            },
        )?;
    }
    tx.item_milestone(
        item,
        m.milestone,
        MilestoneOpts {
            text: m.text.clone(),
            forced: m.force,
            reason: m.reason.clone(),
        },
    )?;
    Ok(())
}

fn submit_new(tx: &mut Tx<'_>, new: NewCommand) -> Result<Submitted, RecErr> {
    Ok(tx.submit_command(new)?)
}

fn apply_record(
    tx: &mut Tx<'_>,
    caller: &Caller,
    kind: CommandKind,
    id: &str,
    params: Map<String, Value>,
    since: &resolve::Lifetime,
    pre: &Pre,
) -> Result<Command, RecErr> {
    let pv = Value::Object(params.clone());
    let refused = |tx: &mut Tx<'_>, reason: &str| -> Result<Command, RecErr> {
        let s = submit_new(
            tx,
            NewCommand::new(id, kind, Decided::Refused)
                .params(pv.clone())
                .reason(reason),
        )?;
        Ok(s.command().clone())
    };
    match kind {
        CommandKind::PlanImport => crate::import::apply(tx, caller, id, params, &pre.lanes),
        CommandKind::PlanRegister => {
            let p = PlanRegister::from_map(params)?;
            let me = caller.session_id().map(str::to_string);
            let existing = tx.plan(&p.plan)?;
            // data.md section 4: plan.register over a live planner is owner-confirmed.
            let live_other = match existing
                .as_ref()
                .and_then(|pl| pl.planner_session_id.clone())
            {
                Some(planner) if Some(&planner) != me.as_ref() => {
                    tx.session(&planner)?.is_some_and(|s| {
                        matches!(s.state, SessionState::Live | SessionState::Starting)
                    })
                }
                _ => false,
            };
            if live_other && me.is_some() && !caller.owner_web() {
                let s = submit_new(
                    tx,
                    NewCommand::new(id, kind, Decided::Suggested)
                        .params(pv.clone())
                        .subject(Subject {
                            plan: Some(p.plan.clone()),
                            item: None,
                            session: me.clone(),
                        })
                        .reason("owner-confirmed: the plan has a live planner"),
                )?;
                return Ok(s.command().clone());
            }
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done).params(pv.clone()),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            if existing.is_none() {
                if !p.create {
                    return Err(
                        ErrorBody::new(ErrorCode::NotFound, format!("no plan {}", p.plan))
                            .detail("plan", p.plan.clone())
                            .next(format!("herd register {} --create", p.plan))
                            .into(),
                    );
                }
                let mut new = NewPlan::new(p.plan.clone(), p.title.clone().unwrap_or_default());
                new.planner_session_id = me.clone();
                let mut ev = EventDraft::new(EventKind::PlanRegistered);
                if let Some(m) = &me {
                    ev = ev.field("planner", m.as_str());
                }
                tx.create_plan(new, ev)?;
            } else if let Some(m) = &me {
                tx.set_planner(&p.plan, Some(m))?;
            }
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemCreate => {
            let p = ItemCreate::from_map(params)?;
            let plans_it = match caller.session_id() {
                Some(me) => tx.plans_of_planner(me)?.iter().any(|x| x.id == p.plan),
                None => false,
            };
            let allowed = rights::may(
                kind,
                &rights::Who {
                    actor: caller.actor,
                    role: caller.role(),
                    own_item: false,
                    plans_it,
                },
            );
            if !allowed {
                return refused(tx, not_allowed());
            }
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done).params(pv.clone()),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            let mut new = NewItem::new(
                p.plan.clone(),
                p.key.clone(),
                p.resolved_done_rule().unwrap_or(DoneRule::Manual),
            );
            new.title = p.title.clone().unwrap_or_default();
            new.repo = p.repo.clone();
            new.note_path = p.note_path.clone();
            new.depends_on = p
                .depends_on
                .iter()
                .map(|d| {
                    if d.contains('/') {
                        d.clone()
                    } else {
                        format!("{}/{d}", p.plan)
                    }
                })
                .collect();
            if let Some(h) = &p.harness {
                new.extra.insert("harness".into(), json!(h));
            }
            if let Some(pm) = &p.perm {
                new.extra.insert("perm".into(), json!(pm.as_str()));
            }
            if let Some(m) = &p.model {
                new.extra.insert("model".into(), json!(m));
            }
            tx.create_item(new)?;
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemSet => {
            let p = ItemSet::from_map(params)?;
            let Some(item) = p.item.clone() else {
                return Err(ErrorBody::bad_param(
                    "note",
                    "note and key addressing is not in this build",
                )
                .into());
            };
            let Some(before) = tx.item(&item)? else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item)
                        .into(),
                );
            };
            if !may_write_item(tx, caller, kind, &item)? {
                return refused(tx, not_allowed());
            }
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done).params(pv.clone()),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            let mut patch = ItemPatch::default();
            for (k, v) in &p.set {
                match k.as_str() {
                    "title" => patch.title = Some(v.clone()),
                    "repo" => patch.repo = Some(Some(v.clone())),
                    "ticket" => patch.ticket = Some(Some(v.clone())),
                    "branch" => patch.branch = Some(Some(v.clone())),
                    "pr" => {
                        let n = v
                            .rsplit('#')
                            .next()
                            .and_then(|n| n.parse::<i64>().ok())
                            .ok_or_else(|| ErrorBody::bad_param("set.pr", "a PR number"))?;
                        patch.pr_number = Some(Some(n));
                    }
                    "commit" => patch.land_sha = Some(Some(v.clone())),
                    other => {
                        patch.extra.insert(other.to_string(), json!(v));
                    }
                }
            }
            let after = tx.set_item(&item, patch)?;
            // Only the owner turns a light down: a session or a shell that moves an item
            // into a lane does not put it under that lane's switch.
            if !caller.owner_web() {
                let by = caller.origin().actor;
                if let Some(reason) = pre.lanes.keep_lit(tx, &by, &before, &after)? {
                    tx.set_command_result(id, &json!({ "forced_lit": reason }))?;
                }
            }
            for d in &p.deps_add {
                let dep = if d.contains('/') {
                    d.clone()
                } else {
                    format!("{}/{d}", rights::plan_of_item(&item).unwrap_or(""))
                };
                tx.add_dep(&item, &dep, None)?;
            }
            for d in &p.deps_remove {
                let dep = if d.contains('/') {
                    d.clone()
                } else {
                    format!("{}/{d}", rights::plan_of_item(&item).unwrap_or(""))
                };
                tx.remove_dep(&item, &dep)?;
            }
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemMilestone => {
            let p = ItemMilestone::from_map(params)?;
            let item = pre.item.clone().unwrap_or_default();
            let Some(row) = tx.item(&item)? else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item)
                        .into(),
                );
            };
            if !may_write_item(tx, caller, kind, &item)? {
                return refused(tx, not_allowed());
            }
            if p.force && !caller.owner_web() {
                let s = submit_new(
                    tx,
                    NewCommand::new(id, kind, Decided::Suggested)
                        .params(pv.clone())
                        .subject(Subject::default().with_item(item.clone()))
                        .reason("owner-confirmed: milestone with --force"),
                )?;
                return Ok(s.command().clone());
            }
            // The head a ready gate passed: recorded with the milestone, so `pr.merge` names it.
            let mut gate_head: Option<String> = None;
            if p.milestone == Milestone::Ready && !p.force {
                let reports = tx.reports(&item)?.len();
                let mut failed = Vec::new();
                if reports == 0 && row.done_rule != DoneRule::Manual {
                    failed.push("report: none filed".to_string());
                }
                // A direct item's gate needs git facts, which no source writes yet.
                let forge = row.done_rule == DoneRule::CommitOnDefault;
                if forge {
                    failed.push("facts: forge and git facts are not in this build".to_string());
                }
                if row.done_rule == DoneRule::PrMerged {
                    let (lines, head) = forge_gate(tx, &row, pre)?;
                    failed.extend(lines);
                    gate_head = head;
                }
                if !failed.is_empty() {
                    let mut e = ErrorBody::new(
                        ErrorCode::Precondition,
                        format!("not ready: {} checks left", failed.len()),
                    )
                    .detail("reason", "gate")
                    .detail("failed", failed);
                    // A pr or direct item waits for forge data, as the other answers that
                    // need it say (`detail.needs`).
                    if forge {
                        e = e.detail("needs", "forge");
                    }
                    return Err(e.into());
                }
            }
            let mut new = NewCommand::new(id, kind, Decided::Done).params(pv.clone());
            if let Some(head) = gate_head {
                new = new.subject(Subject::default().with_item(item.clone()));
                new.result = Some(json!({"gate": {"head": head}}));
            }
            let s = submit_new(tx, new)?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            apply_milestone(tx, &item, &p)?;
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemReport => {
            let p = ItemReport::from_map(params)?;
            let item = pre.item.clone().unwrap_or_default();
            if tx.item(&item)?.is_none() {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item)
                        .into(),
                );
            }
            if !may_write_item(tx, caller, kind, &item)? {
                return refused(tx, not_allowed());
            }
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done).params(pv.clone()),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            tx.file_report(&item, &p.body)?;
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemVerdict => {
            let p = ItemVerdict::from_map(params)?;
            let item = p.item.clone();
            let Some(row) = tx.item(&item)? else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item)
                        .into(),
                );
            };
            // data.md section 4: a verdict on a done or closed item is refused.
            if matches!(row.state, ItemState::Done | ItemState::Closed) {
                return Err(ErrorBody::new(
                    ErrorCode::Precondition,
                    format!("item {item} is {}: it takes no verdict", row.state),
                )
                .detail("reason", "state")
                .into());
            }
            // A reviewer started for the item, the plan's planner, the owner, or a local
            // caller (owner-confirmed below); never the item's own worker.
            if !may_write_item(tx, caller, kind, &item)? {
                return refused(tx, not_allowed());
            }
            if caller.actor == ActorKind::Local {
                let s = submit_new(
                    tx,
                    NewCommand::new(id, kind, Decided::Suggested)
                        .params(pv.clone())
                        .subject(Subject::default().with_item(item.clone()))
                        .reason("owner-confirmed: a verdict from a shell"),
                )?;
                return Ok(s.command().clone());
            }
            // It counts only while `sha` is the head of the item's PR or branch fact, or a
            // prefix of it of at least 7 characters (any case).
            let head = tx.item_head(&row)?;
            let counted = verdict_counts(&p.sha, head.as_deref());
            // A reviewer's `merge` holds only with evidence for every criterion of the note;
            // otherwise it counts as `fix`, and herd records why (agents.md, "An independent
            // review"). The owner's and the planner's word need none.
            let downgraded = match (p.verdict, caller.actor, caller.role()) {
                (Verdict::Merge, ActorKind::Session, Some(Role::Reviewer)) => {
                    let unread = crate::review::Criteria::Unreadable("not read".into());
                    let why: Vec<String> = [
                        crate::review::gap(pre.criteria.as_ref().unwrap_or(&unread), &p.evidence),
                        pre.cited.clone(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    (!why.is_empty()).then(|| crate::notes::clip(&why.join("; "), 2000))
                }
                _ => None,
            };
            let verdict = if downgraded.is_some() {
                Verdict::Fix
            } else {
                p.verdict
            };
            let mut result = json!({"counted": counted, "head": head});
            if let Some(why) = &downgraded {
                result["verdict"] = json!(verdict);
                result["downgraded"] = json!(why);
            }
            let mut new = NewCommand::new(id, kind, Decided::Done).params(pv.clone());
            new.result = Some(result);
            let s = submit_new(tx, new)?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            let mut more = Map::new();
            if !p.evidence.is_empty() {
                more.insert("evidence".into(), json!(p.evidence));
            }
            if let Some(why) = downgraded {
                more.insert("given".into(), json!(p.verdict));
                more.insert("downgraded".into(), json!(why));
            }
            tx.item_verdict_with(&item, verdict, &p.sha, p.note.as_deref(), more)?;
            // A reviewer's counted `fix`, a downgraded `merge` too, counts towards the breaker
            // on fix rounds (breakers.rs).
            if let (true, Verdict::Fix, Some(Role::Reviewer), Some(head), Some(profile)) =
                (counted, verdict, caller.role(), &head, &pre.profile)
            {
                crate::breakers::on_fix(tx, &item, head, profile)?;
            }
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::ItemClose => {
            let p = ItemClose::from_map(params)?;
            let item = p.item.clone();
            let Some(row) = tx.item(&item)? else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item)
                        .into(),
                );
            };
            // The owner's alone: on the web or from a shell, never a session.
            if !may_write_item(tx, caller, kind, &item)? {
                return refused(tx, not_allowed());
            }
            close_item(tx, id, pv, &row, p.reason.as_deref())
        }
        CommandKind::FactsRefresh => {
            FactsRefresh::from_map(params)?;
            let mut new = NewCommand::new(id, kind, Decided::Done).params(pv.clone());
            new.result = pre.refresh.clone();
            Ok(submit_new(tx, new)?.command().clone())
        }
        CommandKind::SessionFinish => {
            let p = SessionFinish::from_map(params)?;
            let me = caller.session_id().unwrap_or("").to_string();
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done).params(pv.clone()),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            tx.finish_session(&me, p.text.as_deref(), p.body.as_deref())?;
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        CommandKind::MessagePost => {
            let p = MessagePost::from_map(params)?;
            let target = message_target(tx, &p.to, since)?;
            let Some(row) = tx.session(&target)? else {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no session {target}"))
                        .detail("session", target)
                        .into(),
                );
            };
            if row.state == SessionState::Exited {
                return Err(ErrorBody::new(
                    ErrorCode::Precondition,
                    format!("session {} has exited; nobody reads its news", row.id),
                )
                .detail("reason", "state")
                .into());
            }
            // herd posts only to sessions it started and bound itself: never to an unmanaged
            // row or one bound to an agent herd did not start (restored).
            let restored = row.state == SessionState::Live && !tx.bound_by_herd(&row.id)?;
            if row.role.is_none() || restored {
                return refused(tx, not_allowed());
            }
            // wire.md section 8: a session posts only inside its own plan; the owner and
            // herdd anywhere; `local` not at all (`herd tell` from a shell stays refused).
            let allowed = match caller.actor {
                ActorKind::Owner | ActorKind::Herdd => true,
                ActorKind::Session => {
                    let mine = caller.session.as_ref().and_then(|s| s.plan_id.clone());
                    rights::may(
                        kind,
                        &rights::Who {
                            actor: caller.actor,
                            role: caller.role(),
                            own_item: false,
                            plans_it: false,
                        },
                    ) && mine.is_some()
                        && mine == row.plan_id
                }
                _ => false,
            };
            if !allowed {
                return refused(tx, not_allowed());
            }
            // A reviewer judges the work without the worker's word: of the sessions, only its
            // plan's planner writes to it (agents.md, "An independent review").
            if caller.actor == ActorKind::Session
                && row.role.as_deref() == Some(Role::Reviewer.as_str())
            {
                let planner = match &row.plan_id {
                    Some(plan) => tx.plan(plan)?.and_then(|pl| pl.planner_session_id),
                    None => None,
                };
                if planner.is_none() || planner.as_deref() != caller.session_id() {
                    return refused(tx, REVIEWER_HEARS);
                }
            }
            let s = submit_new(
                tx,
                NewCommand::new(id, kind, Decided::Done)
                    .params(pv.clone())
                    .subject(Subject {
                        plan: row.plan_id.clone(),
                        item: row.item_id.clone(),
                        session: Some(row.id.clone()),
                    }),
            )?;
            if !s.is_new() {
                return Ok(s.command().clone());
            }
            let from = match caller.session_id() {
                Some(me) => me.to_string(),
                None => caller.actor.as_str().to_string(),
            };
            tx.append_event(
                EventDraft::new(EventKind::MessagePosted)
                    .subject(Subject {
                        plan: row.plan_id.clone(),
                        item: row.item_id.clone(),
                        session: Some(row.id.clone()),
                    })
                    .field("from", from)
                    .field("text", p.text.as_str()),
            )?;
            Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
        }
        _ => Err(ErrorBody::new(ErrorCode::Unsupported, format!("{kind} is not a record")).into()),
    }
}

/// The session a message goes to (wire.md section 8): a session id; an item id (its live
/// worker); a plan id (its planner); else an agent name or a pane ([`resolve::session_ref`]).
/// The `why` of an item closed by hand when the owner gave no reason.
const CLOSED_BY_HAND: &str = "closed by hand";

/// The kinds that start a session on an item.
const STARTS: [CommandKind; 4] = [
    CommandKind::SessionStart,
    CommandKind::DispatchNext,
    CommandKind::PrSessionStart,
    CommandKind::ReviewStart,
];

/// `item.close` (data.md section 4, "Closing an item"), for a caller that may send it. A
/// `done` item is refused, a closed one answers `already` and stays as it is, and an item that
/// a session works on, or that a start is on its way to, is refused until that session is
/// closed or lost. The answer names the items that wait on it: they don't start while it is
/// closed.
fn close_item(
    tx: &mut Tx<'_>,
    id: &str,
    pv: Value,
    row: &Item,
    reason: Option<&str>,
) -> Result<Command, RecErr> {
    let item = row.id.clone();
    if row.state == ItemState::Done {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("item {item} is done: a done item stays done"),
        )
        .detail("reason", "state")
        .into());
    }
    let mut dependants = Vec::new();
    for d in tx.dependents(&item)? {
        let waits = tx
            .item(&d.item_id)?
            .is_some_and(|i| !matches!(i.state, ItemState::Done | ItemState::Closed));
        if waits {
            dependants.push(d.item_id);
        }
    }
    let new = NewCommand::new(id, CommandKind::ItemClose, Decided::Done)
        .params(pv)
        .subject(Subject::default().with_item(item.clone()));
    if row.state == ItemState::Closed {
        let mut new = new;
        new.result = Some(json!({"already": true, "dependants": dependants}));
        return Ok(submit_new(tx, new)?.command().clone());
    }
    let sessions: Vec<String> = tx
        .sessions(&SessionFilter {
            item: Some(item.clone()),
            states: vec![SessionState::Starting, SessionState::Live],
            ..SessionFilter::default()
        })?
        .into_iter()
        .map(|s| s.id)
        .collect();
    let starts: Vec<String> = tx
        .commands(&CommandFilter {
            item: Some(item.clone()),
            statuses: vec![CommandStatus::Approved, CommandStatus::Running],
            ..CommandFilter::default()
        })?
        .into_iter()
        .filter(|c| STARTS.iter().any(|k| k.as_str() == c.kind))
        .map(|c| c.id)
        .collect();
    if let Some(s) = sessions.first() {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "item {item} has a session at work on it ({}): close it first",
                sessions.join(", ")
            ),
        )
        .detail("reason", "live_session")
        .detail("sessions", sessions.clone())
        .next(format!("herd close {s}"))
        .into());
    }
    if !starts.is_empty() {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "a start of item {item} is on its way ({}): close its session once it is up",
                starts.join(", ")
            ),
        )
        .detail("reason", "live_session")
        .detail("commands", starts)
        .into());
    }
    let mut new = new;
    new.result = Some(json!({"from": row.state, "dependants": dependants}));
    let s = submit_new(tx, new)?;
    if !s.is_new() {
        return Ok(s.command().clone());
    }
    tx.transition_item(
        &item,
        ItemState::Closed,
        reason.unwrap_or(CLOSED_BY_HAND),
        TransitionData::default(),
    )?;
    Ok(tx.command(id)?.unwrap_or_else(|| s.command().clone()))
}

fn message_target(tx: &Tx<'_>, to: &str, since: &resolve::Lifetime) -> Result<String, RecErr> {
    if herd_protocol::ids::session_id(to).is_ok() {
        return Ok(resolve::session_ref(tx, to, since)?);
    }
    if to.contains('/') && herd_protocol::ids::item_id(to).is_ok() {
        if tx.item(to)?.is_none() {
            return Err(ErrorBody::new(ErrorCode::NotFound, format!("no item {to}"))
                .detail("item", to)
                .into());
        }
        let worker = tx
            .sessions(&herd_store::model::SessionFilter {
                item: Some(to.to_string()),
                states: vec![SessionState::Live],
                ..Default::default()
            })?
            .into_iter()
            .find(|s| s.role.as_deref() == Some(herd_protocol::Role::Worker.as_str()));
        return match worker {
            Some(w) => Ok(w.id),
            None => Err(ErrorBody::new(
                ErrorCode::Precondition,
                format!("item {to} has no live worker to tell"),
            )
            .detail("reason", "no_worker")
            .into()),
        };
    }
    if let Some(plan) = tx.plan(to)? {
        return match plan.planner_session_id {
            Some(p) => Ok(p),
            None => Err(ErrorBody::new(
                ErrorCode::Precondition,
                format!("plan {to} has no planner to tell"),
            )
            .detail("reason", "no_planner")
            .into()),
        };
    }
    Ok(resolve::session_ref(tx, to, since)?)
}

async fn tighten(
    shared: &Shared,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
) -> Result<Command, ErrorBody> {
    let id = p.id.clone();
    let pv = Value::Object(p.params.clone());
    if kind == CommandKind::SessionTakeOver {
        // The owner holds the session: herd types nothing into it and parks what it would
        // do there until the owner hands it back. A tightening, so it runs at once; only the
        // owner's own channels send it.
        let t = SessionTakeOver::from_map(p.params.clone())?;
        guard_caller(caller, kind)?;
        own_live_session(shared, &t.session).await?;
        let by = caller.origin().actor;
        return shared
            .store
            .write(caller.origin(), move |tx| {
                let s = tx.submit_command(
                    NewCommand::new(id.clone(), kind, Decided::Done)
                        .params(pv)
                        .subject(Subject::session(t.session.clone())),
                )?;
                if s.is_new() {
                    let result = match tx.take_over(&t.session, &by, t.reason.as_deref())? {
                        TakeOver::Taken { guard, parked } => {
                            let n = u32::try_from(parked.len()).unwrap_or(u32::MAX);
                            json!({ "guard": guard.wire(Some(n)), "parked": parked })
                        }
                        TakeOver::Already(g) => {
                            let n = tx.parked(&t.session, g.since)?.len();
                            let n = u32::try_from(n).unwrap_or(u32::MAX);
                            json!({ "guard": g.wire(Some(n)), "parked": [], "already": true })
                        }
                    };
                    tx.set_command_result(&id, &result)?;
                }
                Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| s.command().clone()))
            })
            .await
            .map_err(store_error);
    }
    if kind == CommandKind::GrantRevoke {
        // A tightening runs for every caller (wire.md section 5): ending a grant, or every
        // live grant of an origin (`herd away --end`), takes effect at once.
        let g = GrantRevoke::from_map(p.params.clone())?;
        let now = shared.now();
        return shared
            .store
            .write(caller.origin(), move |tx| {
                if let Some(gid) = &g.grant {
                    if tx.grant(gid)?.is_none() {
                        return Err(herd_store::Error::NotFound {
                            what: "grant",
                            key: gid.clone(),
                        });
                    }
                }
                let s =
                    tx.submit_command(NewCommand::new(id.clone(), kind, Decided::Done).params(pv))?;
                if s.is_new() {
                    let ids: Vec<String> = match (&g.grant, &g.origin) {
                        (Some(gid), _) => vec![gid.clone()],
                        (None, Some(o)) => tx
                            .live_grants(now)?
                            .into_iter()
                            .filter(|x| &x.origin == o)
                            .map(|x| x.id)
                            .collect(),
                        _ => Vec::new(),
                    };
                    let mut revoked = Vec::new();
                    for gid in ids {
                        if tx.revoke_grant(&gid)? {
                            revoked.push(gid);
                        }
                    }
                    tx.set_command_result(&id, &json!({ "revoked": revoked }))?;
                }
                Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| s.command().clone()))
            })
            .await
            .map_err(store_error);
    }
    if kind == CommandKind::LitForce {
        // A tightening runs for every caller: the item is Lit until the owner clears it.
        // The hold is the caller's own: it replaces that caller's earlier one and no other.
        let f = LitForce::from_map(p.params.clone())?;
        let by = caller.origin().actor;
        return shared
            .store
            .write(caller.origin(), move |tx| {
                let Some(item) = tx.item(&f.item)? else {
                    return Err(herd_store::Error::NotFound {
                        what: "item",
                        key: f.item.clone(),
                    });
                };
                let s = tx.submit_command(
                    NewCommand::new(id.clone(), kind, Decided::Done)
                        .params(pv)
                        .subject(Subject::plan(item.plan_id.clone()).with_item(item.id.clone())),
                )?;
                if s.is_new() {
                    let (hold, forced) =
                        tx.hold_lit(&item.id, herd_protocol::HoldSource::Force, &by, &f.reason)?;
                    tx.set_command_result(&id, &json!({ "forced": forced, "hold": hold.wire() }))?;
                }
                Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| s.command().clone()))
            })
            .await
            .map_err(store_error);
    }
    if kind == CommandKind::LaneSkip {
        // A tightening runs for every caller: the next opening of the lane's schedule that
        // herd hasn't decided doesn't happen. Which one that is is read in the transaction.
        let k = LaneSkip::from_map(p.params.clone())?;
        let now = shared.now();
        let sched = crate::openings::skip_schedule(&shared.zone, &shared.profile(), &k.lane)?;
        return shared
            .store
            .write(caller.origin(), move |tx| {
                let s =
                    tx.submit_command(NewCommand::new(id.clone(), kind, Decided::Done).params(pv))?;
                if s.is_new() {
                    let Some((window, ends)) =
                        crate::openings::record_skip(tx, &k.lane, &sched, now, &id)?
                    else {
                        return Err(herd_store::Error::Invalid {
                            what: "lane",
                            value: format!("lane {}'s schedule never opens", k.lane),
                        });
                    };
                    let r = json!({
                        "lane": k.lane,
                        "window": herd_protocol::format_ms(window),
                        "until": herd_protocol::format_ms(ends),
                    });
                    tx.set_command_result(&id, &r)?;
                }
                Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| s.command().clone()))
            })
            .await
            .map_err(store_error);
    }
    let pp = PolicyPause::from_map(p.params.clone())?;
    shared
        .store
        .write(caller.origin(), move |tx| {
            let s =
                tx.submit_command(NewCommand::new(id.clone(), kind, Decided::Done).params(pv))?;
            if s.is_new() {
                tx.set_pause(true, pp.reason.as_deref())?;
            }
            Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| s.command().clone()))
        })
        .await
        .map_err(store_error)
}

/// A grant the acknowledged profile allows, ready to store.
#[derive(Debug)]
pub(crate) struct AllowedGrant {
    grant: herd_store::model::NewGrant,
    /// For a switch: the lane and the light.
    switch: Option<(String, herd_protocol::Light)>,
}

impl AllowedGrant {
    /// Stores it under `id`; returns the sentence that says what it lets run.
    fn store(mut self, tx: &mut Tx<'_>, id: &str) -> herd_store::Result<String> {
        self.grant.id = id.to_string();
        let text = grant_text(&self.grant, self.switch.as_ref());
        match self.switch {
            Some((lane, light)) => tx.create_lane_grant(self.grant, &lane, light)?,
            None => tx.create_grant(self.grant)?,
        };
        Ok(text)
    }
}

/// A grant as the acknowledged profile allows it (wire.md section 8: `grant.create` is
/// checked for every caller, the owner too): an acknowledged profile (I13: no grant without
/// one) and an end later than now. An away grant: every kind in `away.kinds` or
/// `away.new_work`, at most `away.max_hours` long. A lane grant (a switch): a lane of the
/// acknowledged `policy.toml`, every kind in that lane's table for the light, at most the
/// lane's `max_hours` long.
pub(crate) fn grant_allowed(
    profile: &herd_profile::ActiveProfile,
    g: &GrantCreate,
    now: i64,
) -> Result<AllowedGrant, ErrorBody> {
    let Some(policy) = profile.policy.as_ref().filter(|_| profile.acked) else {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "no profile is acknowledged: no grant applies (I13)",
        )
        .detail("reason", "not_acknowledged"));
    };
    let ends =
        parse_ms(&g.expires_at).map_err(|e| ErrorBody::bad_param("expires_at", e.to_string()))?;
    let within = |max_hours: u32, of: String| {
        if ends <= now {
            return Err(ErrorBody::bad_param(
                "expires_at",
                "a grant must end later than now",
            ));
        }
        let max = i64::from(max_hours) * 3_600_000;
        if ends - now > max + 60_000 {
            return Err(ErrorBody::bad_param("expires_at", of));
        }
        Ok(())
    };
    if g.parsed_origin() == herd_protocol::GrantOrigin::Lane {
        let Some((name, light)) = g.switch() else {
            return Err(ErrorBody::bad_param("lane", "name the lane and its light"));
        };
        let Some(lane) = policy.lane_named(name) else {
            return Err(ErrorBody::bad_param(
                "lane",
                format!("policy.toml has no lane {name}"),
            ));
        };
        let table = lane.table(light);
        // No kinds named: everything this light raises in the lane.
        let kinds: Vec<CommandKind> = if g.kinds.is_empty() {
            table.keys().copied().collect()
        } else {
            g.parsed_kinds()
        };
        if let Some(k) = kinds.iter().find(|k| !table.contains_key(k)) {
            return Err(ErrorBody::bad_param(
                "kinds",
                format!("{k} is not in the {light} table of lane {name} (policy.toml)"),
            ));
        }
        if kinds.is_empty() {
            return Err(ErrorBody::bad_param(
                "light",
                format!("lane {name} raises nothing when {light} (policy.toml)"),
            ));
        }
        within(
            lane.max_hours,
            format!(
                "a switch of lane {name} lasts at most {} hours (policy.toml [[lane]] max_hours)",
                lane.max_hours
            ),
        )?;
        return Ok(AllowedGrant {
            grant: herd_store::model::NewGrant {
                id: String::new(),
                origin: herd_protocol::GrantOrigin::Lane,
                plan_id: None,
                repo: None,
                kinds,
                level: g.parsed_level(),
                expires_at: ends,
            },
            switch: Some((name.to_string(), light)),
        });
    }
    let away = &policy.away;
    for k in g.parsed_kinds() {
        if !away.kinds.contains(&k) && !away.new_work.contains(&k) {
            return Err(ErrorBody::bad_param(
                "kinds",
                format!("{k} is not in policy.toml [away] kinds or new_work"),
            ));
        }
    }
    within(
        away.max_hours,
        format!(
            "a grant lasts at most {} hours (policy.toml [away] max_hours)",
            away.max_hours
        ),
    )?;
    Ok(AllowedGrant {
        grant: herd_store::model::NewGrant {
            id: String::new(),
            origin: herd_protocol::GrantOrigin::Away,
            plan_id: g.plan.clone(),
            repo: g.repo.clone(),
            kinds: g.parsed_kinds(),
            level: g.parsed_level(),
            expires_at: ends,
        },
        switch: None,
    })
}

fn grant_text(
    g: &herd_store::model::NewGrant,
    switch: Option<&(String, herd_protocol::Light)>,
) -> String {
    let kinds: Vec<&str> = g.kinds.iter().map(|k| k.as_str()).collect();
    match switch {
        Some((lane, light)) => format!(
            "lane {lane} is {light}: its items let {} run at up to {} until {}",
            kinds.join(", "),
            g.level.as_str(),
            herd_protocol::format_ms(g.expires_at)
        ),
        None => format!(
            "a grant lets {} run at {} until {}",
            kinds.join(", "),
            g.level.as_str(),
            herd_protocol::format_ms(g.expires_at)
        ),
    }
}

/// One lane of a `lane.switch` as the acknowledged profile allows it: the lane, and the
/// switch to make for `dim` or `dark` (none for `lit`).
#[derive(Debug)]
pub(crate) struct SetLight {
    lane: String,
    switch: Option<(herd_protocol::Light, herd_store::model::NewGrant)>,
}

/// A `lane.switch` as the acknowledged profile allows it: the light of each lane, and for a
/// later start when herdd sets them.
#[derive(Debug)]
pub(crate) struct Switching {
    sets: Vec<SetLight>,
    starts_at: Option<i64>,
}

impl Switching {
    /// How many grant ids it needs.
    pub(crate) fn len(&self) -> usize {
        self.sets.len()
    }
}

/// A `lane.switch` as the acknowledged profile allows it (wire.md section 8), checked for
/// every caller, the owner too: an acknowledged profile, each lane in its `policy.toml`, a
/// light whose table raises something, an end later than the start, and with `preset` the
/// very lights that preset gives every lane. Without `expires_at` a preset's own length
/// gives the end (`until` read in the owner's time zone, `offset`). Each switch it makes
/// raises every kind of its light's table, and ends at the end or at the lane's `max_hours`
/// from its start, whichever comes first: a lane bounds every switch of it. A later start
/// (`starts_at`) must be later than now.
pub(crate) fn switch_allowed(
    profile: &herd_profile::ActiveProfile,
    s: &LaneSwitch,
    now: i64,
    offset: &dyn Fn(i64) -> i32,
) -> Result<Switching, ErrorBody> {
    let Some(policy) = profile.policy.as_ref().filter(|_| profile.acked) else {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "no profile is acknowledged: no lane can be switched (I13)",
        )
        .detail("reason", "not_acknowledged"));
    };
    if let Some(preset) = s.preset.as_deref() {
        let Some(lights) = policy.preset(preset) else {
            return Err(ErrorBody::bad_param(
                "preset",
                format!("policy.toml has no preset {preset} ([presets])"),
            ));
        };
        let want: std::collections::BTreeMap<&str, herd_protocol::LaneLight> =
            lights.into_iter().collect();
        let sent: std::collections::BTreeMap<&str, herd_protocol::LaneLight> =
            s.parsed_lights().into_iter().collect();
        if want != sent {
            let words: Vec<String> = want.iter().map(|(n, l)| format!("{n} {l}")).collect();
            return Err(ErrorBody::bad_param(
                "lights",
                format!(
                    "the preset {preset} sets every lane: {} (policy.toml)",
                    words.join(", ")
                ),
            ));
        }
    }
    let starts_at = match &s.starts_at {
        Some(t) => {
            let at = parse_ms(t).map_err(|e| ErrorBody::bad_param("starts_at", e.to_string()))?;
            if at <= now {
                return Err(ErrorBody::bad_param(
                    "starts_at",
                    "a later start must be later than now",
                ));
            }
            Some(at)
        }
        None => None,
    };
    let from = starts_at.unwrap_or(now);
    let ends = match (&s.expires_at, s.preset.as_deref()) {
        (Some(t), _) => {
            let ends =
                parse_ms(t).map_err(|e| ErrorBody::bad_param("expires_at", e.to_string()))?;
            if ends <= from {
                return Err(ErrorBody::bad_param(
                    "expires_at",
                    "a switch must end later than it starts",
                ));
            }
            Some(ends)
        }
        (None, Some(preset)) if !s.only_lit() => {
            use herd_profile::files::PresetLength;
            let length = policy.presets.0.get(preset).and_then(|p| p.length());
            Some(match length {
                Some(PresetLength::For(ms)) => from + ms,
                Some(PresetLength::Until(minute)) => {
                    herd_profile::schedule::next_at(minute, &[true; 7], from, offset)
                        .unwrap_or(from + 86_400_000)
                }
                None => {
                    return Err(ErrorBody::bad_param(
                        "expires_at",
                        format!("the preset {preset} has no length in policy.toml: give an end"),
                    ))
                }
            })
        }
        (None, _) => None,
    };
    let mut sets = Vec::new();
    for (name, light) in s.parsed_lights() {
        let Some(lane) = policy.lane_named(name) else {
            return Err(ErrorBody::bad_param(
                "lights",
                format!("policy.toml has no lane {name}"),
            ));
        };
        let switch = match (light.switched(), ends) {
            (None, _) => None,
            (Some(light), Some(ends)) => {
                let kinds: Vec<CommandKind> = lane.table(light).keys().copied().collect();
                if kinds.is_empty() {
                    return Err(ErrorBody::bad_param(
                        "lights",
                        format!("lane {name} raises nothing when {light} (policy.toml)"),
                    ));
                }
                let max = from + i64::from(lane.max_hours) * 3_600_000;
                Some((
                    light,
                    herd_store::model::NewGrant {
                        id: String::new(),
                        origin: herd_protocol::GrantOrigin::Lane,
                        plan_id: None,
                        repo: None,
                        kinds,
                        level: Level::Auto,
                        expires_at: ends.min(max),
                    },
                ))
            }
            // The params' own check refuses a dim or dark light without an end.
            (Some(_), None) => {
                return Err(ErrorBody::bad_param(
                    "expires_at",
                    "a lane set to dim or dark needs an end",
                ))
            }
        };
        sets.push(SetLight {
            lane: name.to_string(),
            switch,
        });
    }
    Ok(Switching { sets, starts_at })
}

/// Carries out a `lane.switch` in one transaction: [`set_lights`] now, or for a later start
/// [`set_later`]. Returns the sentence for the notice, when it lets herd do more.
fn switch(
    tx: &mut Tx<'_>,
    id: &str,
    sw: Switching,
    ids: Vec<String>,
    now: i64,
) -> herd_store::Result<Option<String>> {
    match sw.starts_at {
        Some(at) => set_later(tx, id, sw.sets, at),
        None => set_lights(tx, id, sw.sets, ids, now),
    }
}

/// Sets each lane's light, in one transaction: the lane's live switches end, and a `dim` or
/// `dark` lane gets its new switch, under one of `ids`; a lane turned Lit loses its later
/// start too. Writes the command's result: the light of each lane, the switch it got and
/// when that ends, and the switches that ended. Returns the sentence of what it lets run
/// when it made a switch, for the notice.
fn set_lights(
    tx: &mut Tx<'_>,
    id: &str,
    sets: Vec<SetLight>,
    ids: Vec<String>,
    now: i64,
) -> herd_store::Result<Option<String>> {
    let live = tx.live_grants(now)?;
    let (mut lights, mut revoked, mut made) = (Vec::new(), Vec::new(), Vec::new());
    for (set, gid) in sets.into_iter().zip(ids) {
        let ending = live
            .iter()
            .filter(|g| g.switch().is_some_and(|(lane, _)| lane == set.lane));
        for g in ending {
            if tx.revoke_grant(&g.id)? {
                revoked.push(g.id.clone());
            }
        }
        match set.switch {
            Some((light, mut grant)) => {
                grant.id = gid.clone();
                let until = herd_protocol::format_ms(grant.expires_at);
                tx.create_lane_grant(grant, &set.lane, light)?;
                made.push(format!("lane {} is {light} until {until}", set.lane));
                lights.push(json!({"lane": set.lane, "light": light.as_str(),
                                   "grant": gid, "until": until}));
            }
            None => {
                tx.cancel_lane_start(&set.lane, "lit")?;
                lights.push(json!({"lane": set.lane, "light": "lit",
                                   "grant": null, "until": null}))
            }
        }
    }
    tx.set_command_result(id, &json!({ "lights": lights, "revoked": revoked }))?;
    Ok((!made.is_empty()).then(|| made.join(", ")))
}

/// Stores each lane's later start (`start:<lane>`, replacing the lane's earlier one); herdd
/// sets the lights at `starts_at` ([`crate::openings`]). Nothing changes now. Writes the
/// command's result: the light of each lane, when it starts and ends. Returns the sentence
/// for the notice.
fn set_later(
    tx: &mut Tx<'_>,
    id: &str,
    sets: Vec<SetLight>,
    starts_at: i64,
) -> herd_store::Result<Option<String>> {
    let from = herd_protocol::format_ms(starts_at);
    let (mut lights, mut made) = (Vec::new(), Vec::new());
    for set in sets {
        let (light, until) = match &set.switch {
            Some((light, g)) => (herd_protocol::LaneLight::from(*light), Some(g.expires_at)),
            None => (herd_protocol::LaneLight::Lit, None),
        };
        tx.put_lane_start(&herd_store::model::LaneStart {
            lane: set.lane.clone(),
            light,
            starts_at,
            until,
            command: id.to_string(),
            cause_seq: 0,
        })?;
        let until = until.map(herd_protocol::format_ms);
        if let Some(u) = &until {
            made.push(format!(
                "lane {} turns {light} at {from} until {u}",
                set.lane
            ));
        }
        lights.push(json!({"lane": set.lane, "light": light.as_str(),
                           "from": from, "until": until}));
    }
    tx.set_command_result(
        id,
        &json!({ "lights": lights, "starts_at": from, "revoked": [] }),
    )?;
    Ok((!made.is_empty()).then(|| made.join(", ")))
}

async fn loosen(
    shared: &Arc<Shared>,
    caller: &Caller,
    kind: CommandKind,
    p: &CmdSubmitParams,
    expires_at: Option<i64>,
) -> Result<Command, ErrorBody> {
    let id = p.id.clone();
    let pv = Value::Object(p.params.clone());
    match kind {
        CommandKind::SessionAdopt => crate::adopt::submit(shared, caller, p, expires_at).await,
        CommandKind::SessionHandBack => {
            let h = SessionHandBack::from_map(p.params.clone())?;
            guard_caller(caller, kind)?;
            let owner = caller.owner_web();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            // The note's `pane.reply` gets its id now, so the hand back can name it.
            let reply = h.note.as_ref().map(|_| shared.new_command_id());
            let r = reply.clone();
            let sid = h.session.clone();
            let mut new = NewCommand::new(id.clone(), kind, Decided::Done)
                .params(pv)
                .subject(Subject::session(h.session.clone()));
            if let Some(n) = &h.note {
                new = new.rendered(n.clone());
            }
            // `fresh`: this submit stored the hand back. A repeat of its id gets the stored
            // command and files nothing: the note was filed by the first.
            let (cmd, fresh, again) = shared
                .store
                .write(caller.origin(), move |tx| {
                    if !owner {
                        // From anyone but the owner on the web it waits for the owner (I4:
                        // a hand back frees the session). Nothing held is nothing to hand
                        // back.
                        if tx.command(&id)?.is_none() && !held(tx, &sid)? {
                            return Err(not_held(&sid));
                        }
                        let mut new = new;
                        new.decided = Decided::Suggested;
                        let s = tx.submit_command(
                            new.expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        return Ok((s.command().clone(), false, false));
                    }
                    if tx.command(&id)?.is_none() && !held(tx, &sid)? {
                        return Err(not_held(&sid));
                    }
                    let s = tx.submit_command(new)?;
                    let fresh = s.is_new();
                    let again = match fresh {
                        true => hand_back(tx, &id, &sid, r.as_deref(), "owner")?.1,
                        false => false,
                    };
                    Ok::<_, herd_store::Error>((
                        tx.command(&id)?.unwrap_or_else(|| s.command().clone()),
                        fresh,
                        again,
                    ))
                })
                .await
                .map_err(store_error)?;
            if fresh && cmd.status == CommandStatus::Done {
                if let (Some(rid), Some(note)) = (reply.clone(), h.note) {
                    file_note(shared, &cmd.id, rid, &h.session, note).await;
                }
                if again {
                    crate::revisit::after_hand_back(shared, cmd.id.clone(), dropped(&cmd), reply);
                }
            }
            let cid = cmd.id.clone();
            Ok(shared
                .store
                .read(move |v| v.command(&cid))
                .await
                .ok()
                .flatten()
                .unwrap_or(cmd))
        }
        CommandKind::SessionGuard => {
            let g = SessionGuard::from_map(p.params.clone())?;
            guard_caller(caller, kind)?;
            own_live_session(shared, &g.session).await?;
            let mode = g.parsed_mode();
            let owner = caller.owner_web();
            let by = caller.origin().actor;
            let filer = caller.actor.as_str().to_string();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            shared
                .store
                .write(caller.origin(), move |tx| {
                    let subject = Subject::session(g.session.clone());
                    if let Some(c) = tx.command(&id)? {
                        return Ok(c);
                    }
                    let now = tx
                        .guard(&g.session)?
                        .map(|x| x.mode)
                        .unwrap_or(GuardMode::Free);
                    if now == GuardMode::Held {
                        return Err(held_now(&g.session));
                    }
                    // To `guarded` only tightens, and a mode it has already changes nothing:
                    // both run at once. To `free` is the owner's own click, or waits for it.
                    if owner || mode == GuardMode::Guarded || mode == now {
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done)
                                .params(pv)
                                .subject(subject),
                        )?;
                        let from = tx.set_guard(&g.session, mode, &by)?;
                        tx.set_command_result(
                            &id,
                            &json!({ "mode": mode.as_str(), "from": from.as_str() }),
                        )?;
                        if from != mode && mode == GuardMode::Free {
                            loosened_notice(tx, &filer, kind, &guard_text(&g.session))?;
                        }
                        return Ok(tx.command(&id)?.unwrap_or_else(|| s.command().clone()));
                    }
                    let s = tx.submit_command(
                        NewCommand::new(id.clone(), kind, Decided::Suggested)
                            .params(pv)
                            .subject(subject)
                            .expires_at(ttl)
                            .reason("the owner confirms in the web app"),
                    )?;
                    Ok::<_, herd_store::Error>(s.command().clone())
                })
                .await
                .map_err(store_error)
        }
        CommandKind::PolicyResume => {
            let owner = caller.owner_web();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            shared
                .store
                .write(caller.origin(), move |tx| {
                    if owner {
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done).params(pv),
                        )?;
                        if s.is_new() {
                            tx.set_pause(false, None)?;
                            // I4: the owner's own resume on the web appends
                            // its event and raises no notice.
                            loosened_notice(tx, "owner", kind, "herd resumed")?;
                        }
                        Ok::<_, herd_store::Error>(
                            tx.command(&id)?.unwrap_or_else(|| s.command().clone()),
                        )
                    } else {
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Suggested)
                                .params(pv)
                                .expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        Ok(s.command().clone())
                    }
                })
                .await
                .map_err(store_error)
        }
        CommandKind::GrantCreate => {
            let g = GrantCreate::from_map(p.params.clone())?;
            let grant = grant_allowed(&shared.profile(), &g, shared.now())?;
            let owner = caller.owner_web();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            shared
                .store
                .write(caller.origin(), move |tx| {
                    if owner {
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done).params(pv),
                        )?;
                        if s.is_new() {
                            let text = grant.store(tx, &id)?;
                            // I4: the owner's own grant appends its events and
                            // raises no notice.
                            loosened_notice(tx, "owner", kind, &text)?;
                        }
                        Ok::<_, herd_store::Error>(
                            tx.command(&id)?.unwrap_or_else(|| s.command().clone()),
                        )
                    } else {
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Suggested)
                                .params(pv)
                                .expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        Ok(s.command().clone())
                    }
                })
                .await
                .map_err(store_error)
        }
        CommandKind::LaneSwitch => {
            let s = LaneSwitch::from_map(p.params.clone())?;
            let now = shared.now();
            let zone = shared.zone.clone();
            let sw = switch_allowed(&shared.profile(), &s, now, &|t| zone.offset_s(t))?;
            let ids: Vec<String> = (0..sw.len()).map(|_| shared.new_command_id()).collect();
            // Turning lanes Lit only ends switches: a tightening, which runs at once for
            // every caller, as `grant.revoke` does. Anything that makes a switch is the
            // owner's own click, or waits for it.
            let at_once = caller.owner_web() || s.only_lit();
            let ttl = expires_at.unwrap_or(now + ACT_TTL_MS);
            shared
                .store
                .write(caller.origin(), move |tx| {
                    if at_once {
                        let st = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done).params(pv),
                        )?;
                        if st.is_new() {
                            // I4: the owner's own switch appends its events and raises no
                            // notice; a switch to Lit loosens nothing.
                            if let Some(text) = switch(tx, &id, sw, ids, now)? {
                                loosened_notice(tx, "owner", kind, &text)?;
                            }
                        }
                        Ok::<_, herd_store::Error>(
                            tx.command(&id)?.unwrap_or_else(|| st.command().clone()),
                        )
                    } else {
                        let st = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Suggested)
                                .params(pv)
                                .expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        Ok(st.command().clone())
                    }
                })
                .await
                .map_err(store_error)
        }
        CommandKind::SupervisorMode => {
            let s = SupervisorSwitch::from_map(p.params.clone())?;
            let (mode, until) = (s.mode, until_of(&s));
            // A mode below the one it has (`off` below `on_call` below `on_shift`) runs at
            // once for every caller, as a tightening does. A mode above it is the owner's own
            // click, or waits for it, at most until its end.
            let owner = caller.owner_web();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            let ttl = until.map_or(ttl, |u| ttl.min(u));
            let done = shared
                .store
                .write(caller.origin(), move |tx| {
                    let at_once = owner || mode <= crate::supervisor::mode_of(tx)?.0;
                    if at_once {
                        let st = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done).params(pv),
                        )?;
                        if st.is_new() {
                            // I4: the owner's own switch raises no notice; a lower mode
                            // loosens nothing.
                            if let Some(text) = set_supervisor(tx, &id, mode, until)? {
                                loosened_notice(tx, "owner", kind, &text)?;
                            }
                        }
                        Ok::<_, herd_store::Error>(
                            tx.command(&id)?.unwrap_or_else(|| st.command().clone()),
                        )
                    } else {
                        let st = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Suggested)
                                .params(pv)
                                .expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        Ok(st.command().clone())
                    }
                })
                .await
                .map_err(store_error);
            // The owner's own switch on the board: the owner is back.
            if owner {
                crate::supervisor::owner_back(shared).await;
            }
            done
        }
        CommandKind::LitClear => {
            let c = LitClear::from_map(p.params.clone())?;
            let owner = caller.owner_web();
            let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
            shared
                .store
                .write(caller.origin(), move |tx| {
                    let Some(item) = tx.item(&c.item)? else {
                        return Err(herd_store::Error::NotFound {
                            what: "item",
                            key: c.item.clone(),
                        });
                    };
                    let subject = Subject::plan(item.plan_id.clone()).with_item(item.id.clone());
                    let stored = tx.command(&id)?;
                    if owner {
                        // A clear sent again is answered as it stands. A new one lifts the
                        // holds it names, each there and reading as named, or every hold
                        // when it names none.
                        let lift = match stored {
                            Some(_) => Vec::new(),
                            None => holds_to_lift(&item.id, c.holds.as_deref(), tx)?,
                        };
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Done)
                                .params(pv)
                                .subject(subject),
                        )?;
                        if s.is_new() {
                            // I4: the owner's own clear appends its event and raises no
                            // notice.
                            lift_holds(tx, &id, "owner", &item.id, &lift)?;
                        }
                        Ok::<_, herd_store::Error>(
                            tx.command(&id)?.unwrap_or_else(|| s.command().clone()),
                        )
                    } else {
                        // A clear filed before, sent again, is answered as it stands. Its
                        // stored params name every hold in full, so it is matched on its
                        // kind, its item and the holds it names, not on its params.
                        if let Some(stored) = stored {
                            return match same_clear(&stored, kind, &c) {
                                true => Ok(stored),
                                false => Err(herd_store::Error::IdConflict { id: id.clone() }),
                            };
                        }
                        let lift = holds_to_lift(&item.id, c.holds.as_deref(), tx)?;
                        // Nothing to clear is nothing to ask the owner for.
                        if lift.is_empty() {
                            return Err(herd_store::Error::Precondition {
                                reason: "state",
                                message: format!("item {} is not forced Lit", item.id),
                            });
                        }
                        // A clear names at most CLEAR_HOLDS_MAX holds, and the one that waits
                        // names every hold it would lift. With more than that a clear of
                        // every hold was stored and could never be approved: its params were
                        // refused when the approval read them. It is refused here instead,
                        // and says what to send.
                        if lift.len() > CLEAR_HOLDS_MAX {
                            return Err(herd_store::Error::Precondition {
                                reason: "too_many_holds",
                                message: format!(
                                    "item {} has {} holds and one clear names at most \
                                     {CLEAR_HOLDS_MAX}: name the holds to lift (`holds`, or \
                                     `herd item lit {} --clear --hold ID` for each)",
                                    item.id,
                                    lift.len(),
                                    item.id
                                ),
                            });
                        }
                        // The waiting clear names every hold it asks to lift, as herd reads
                        // it now: the owner reads them on the card, and the approval lifts
                        // those and no other. Nothing the caller wrote about a hold is kept.
                        let named = LitClear {
                            item: c.item.clone(),
                            holds: Some(lift.iter().map(|h| h.wire().into()).collect()),
                        };
                        let s = tx.submit_command(
                            NewCommand::new(id.clone(), kind, Decided::Suggested)
                                .params(Value::Object(named.to_map()))
                                .subject(subject)
                                .expires_at(ttl)
                                .reason("the owner confirms in the web app"),
                        )?;
                        Ok(s.command().clone())
                    }
                })
                .await
                .map_err(store_error)
        }
        CommandKind::Ack => {
            if !caller.owner_web() {
                return Err(ErrorBody::new(
                    ErrorCode::OwnerRequired,
                    "only the owner on the web channel acknowledges profile files",
                ));
            }
            let a = Ack::from_map(p.params.clone())?;
            let held = shared.profile_lock.lock().await;
            let (staged, installed) = stage(shared, &a);
            let (s, new) = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let s = tx.submit_command(
                        NewCommand::new(id.clone(), kind, Decided::Done).params(pv),
                    )?;
                    let new = s.is_new();
                    if new {
                        for (file, hash) in &installed {
                            ack_policy(tx, file, hash)?;
                        }
                        // I4: the owner's own ack raises no notice.
                        loosened_notice(
                            tx,
                            "owner",
                            kind,
                            &format!("profile files acknowledged: {}", files_of(&installed)),
                        )?;
                    }
                    Ok::<_, herd_store::Error>((
                        tx.command(&id)?.unwrap_or_else(|| s.command().clone()),
                        new,
                    ))
                })
                .await
                .map_err(store_error)?;
            // The copies go in place only after the transaction that records them.
            if new {
                commit(staged);
            }
            drop(held);
            profile_watch::reload(shared).await;
            Ok(s)
        }
        _ => Err(ErrorBody::new(
            ErrorCode::Unsupported,
            format!("{kind} is not in this build"),
        )),
    }
}

pub(crate) fn ack_policy(tx: &mut Tx<'_>, file: &str, hash: &str) -> herd_store::Result<()> {
    tx.set_policy(
        &format!("ack:{file}"),
        hash,
        EventDraft::new(EventKind::PolicyLoosened)
            .field("what", "ack")
            .field("detail", json!({"file": file, "content_hash": hash})),
    )
    .map(drop)
}

/// Stages every listed file whose live hash still matches and that validates; returns the
/// staged copies and what they are. Nothing is in place until [`commit`]: the caller
/// commits after the transaction that records the acknowledgement, and a failed
/// transaction drops the staged copies, so the acknowledged copy never runs ahead of the
/// tables.
pub(crate) fn stage(shared: &Shared, a: &Ack) -> (Vec<ack::Staged>, Vec<(String, String)>) {
    let mut staged = Vec::new();
    let mut out = Vec::new();
    for f in &a.files {
        let live = std::fs::read(shared.home.profile_dir().join(&f.file)).ok();
        let ok = live.as_ref().is_some_and(|b| {
            ack::content_hash(b) == f.content_hash && ack::file_errors(&f.file, b).is_empty()
        });
        if !ok {
            continue;
        }
        if let Ok(st) = ack::stage_acked(&shared.home, &f.file, &f.content_hash) {
            staged.push(st);
            out.push((f.file.clone(), f.content_hash.clone()));
        }
    }
    (staged, out)
}

/// Puts staged acknowledged copies in place. A failed rename leaves the recorded hash
/// without its copy: the acknowledgement check then fails and raises its notice.
pub(crate) fn commit(staged: Vec<ack::Staged>) {
    for st in staged {
        let _ = st.commit();
    }
}

/// `cmd.approve` (owner on web only).
pub(crate) async fn approve(
    shared: &Arc<Shared>,
    caller: &Caller,
    p: CmdApproveParams,
) -> Result<Value, ErrorBody> {
    if !caller.owner_web() {
        return Err(ErrorBody::new(
            ErrorCode::OwnerRequired,
            "only the owner on the web channel approves",
        ));
    }
    let cid = p.id.clone();
    let cmd = shared
        .store
        .read(move |v| v.command(&cid))
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            ErrorBody::new(ErrorCode::NotFound, format!("no command {}", p.id))
                .detail("command", p.id.clone())
        })?;
    if cmd.status == CommandStatus::Expired
        || (cmd.status == CommandStatus::Suggested
            && cmd.expires_at.is_some_and(|at| at <= shared.now()))
    {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("command {} expired", cmd.id),
        )
        .detail("reason", "expired"));
    }
    if cmd.status != CommandStatus::Suggested {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("command {} is {}, not suggested", cmd.id, cmd.status),
        )
        .detail("reason", "state"));
    }
    if cmd.expires_at.is_some_and(|at| at <= shared.now()) {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("command {} expired", cmd.id),
        )
        .detail("reason", "expired"));
    }
    let kind = CommandKind::parse(&cmd.kind).map_err(ErrorBody::from)?;
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let id = cmd.id.clone();
    // wire.md section 7: a loosening filed by a non-owner (a session or a local caller)
    // takes a second confirmation. herdd's own acknowledgement requests do not.
    let filed_by_other = matches!(cmd.actor_kind.as_str(), "session" | "local");
    if kind.class() == CommandClass::Loosen && filed_by_other && !p.confirm {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "command {} is a loosening filed by a {}: approve it with confirm",
                cmd.id, cmd.actor_kind
            ),
        )
        .detail("reason", "confirm"));
    }
    match kind.class() {
        CommandClass::Act => {
            let Some(exec) = shared.executor().cloned() else {
                return Err(ErrorBody::new(ErrorCode::Unavailable, "no executor"));
            };
            // data.md section 7: approval runs the full decide() for the command as its
            // submitter sent it; at `suggest` it can only be dismissed.
            let owner_submitted = cmd.actor_kind == "owner" && cmd.channel == "web";
            let check = exec.check_stored(&cmd.id).await;
            let after = match check {
                Err(r) if r.stored => {
                    let reason = r.reason.clone();
                    shared
                        .store
                        .write(Origin::owner(), move |tx| tx.refuse_command(&id, &reason))
                        .await
                        .map_err(store_error)?
                }
                Err(r) => return Err(r.to_error()),
                Ok(ac) => {
                    let d = ac.decision;
                    match d.as_ {
                        DecidedAs::Refused(r) => shared
                            .store
                            .write(Origin::owner(), move |tx| tx.refuse_command(&id, r))
                            .await
                            .map_err(store_error)?,
                        // The owner's own web request is the click (profile.md step 6), as
                        // the intent check also reads it: only another submitter's command
                        // below `click` can only be dismissed.
                        _ if d.level.is_some_and(|l| l < Level::Click) && !owner_submitted => {
                            let level = d.level.map(|l| l.as_str()).unwrap_or("suggest");
                            return Err(ErrorBody::new(
                                ErrorCode::Precondition,
                                format!(
                                    "command {} is at level {level} now: it can only be dismissed",
                                    cmd.id
                                ),
                            )
                            .detail("reason", "level")
                            .detail("level", level));
                        }
                        _ => {
                            let again = match d.level {
                                Some(l) => Redecision::new(l, d.trace),
                                None => Redecision::keep(),
                            };
                            shared
                                .store
                                .write(Origin::owner(), move |tx| tx.approve_command(&id, again))
                                .await
                                .map_err(store_error)?
                        }
                    }
                }
            };
            if after.status == CommandStatus::Approved {
                exec.run(&after.id);
            }
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::Ack => {
            let a = Ack::from_map(params)?;
            let held = shared.profile_lock.lock().await;
            let (staged, installed) = stage(shared, &a);
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let c = tx.approve_command(&id, Redecision::keep())?;
                    for (file, hash) in &installed {
                        ack_policy(tx, file, hash)?;
                    }
                    loosened_notice(
                        tx,
                        &filer,
                        CommandKind::Ack,
                        &format!("profile files acknowledged: {}", files_of(&installed)),
                    )?;
                    Ok::<_, herd_store::Error>(c)
                })
                .await
                .map_err(store_error)?;
            commit(staged);
            drop(held);
            profile_watch::reload(shared).await;
            profile_watch::scan(shared, false).await;
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::GrantCreate => {
            let g = GrantCreate::from_map(params)?;
            let grant = grant_allowed(&shared.profile(), &g, shared.now())?;
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let c = tx.approve_command(&id, Redecision::keep())?;
                    let text = grant.store(tx, &id)?;
                    // I4: a grant another caller filed raises its notice once approved.
                    loosened_notice(tx, &filer, CommandKind::GrantCreate, &text)?;
                    Ok::<_, herd_store::Error>(c)
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::LaneSwitch => {
            // Checked again against the profile as it is now: a lane gone or narrowed since
            // the switch was filed refuses it, and a switch never outlasts its lane's
            // max_hours from the approval.
            let s = LaneSwitch::from_map(params)?;
            let now = shared.now();
            let zone = shared.zone.clone();
            let sw = switch_allowed(&shared.profile(), &s, now, &|t| zone.offset_s(t))?;
            let ids: Vec<String> = (0..sw.len()).map(|_| shared.new_command_id()).collect();
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let c = tx.approve_command(&id, Redecision::keep())?;
                    // I4: a switch another caller filed raises its notice once approved.
                    if let Some(text) = switch(tx, &id, sw, ids, now)? {
                        loosened_notice(tx, &filer, CommandKind::LaneSwitch, &text)?;
                    }
                    Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or(c))
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::SessionAdopt => {
            crate::adopt::approve(shared, cmd).await
        }
        CommandClass::Loosen if kind == CommandKind::SessionHandBack => {
            let h = SessionHandBack::from_map(params)?;
            let filer = cmd.actor_kind.clone();
            let reply = h.note.as_ref().map(|_| shared.new_command_id());
            let r = reply.clone();
            let sid = h.session.clone();
            let (after, again) = shared
                .store
                .write(Origin::owner(), move |tx| {
                    if !held(tx, &sid)? {
                        return Err(not_held(&sid));
                    }
                    tx.approve_command(&id, Redecision::keep())?;
                    hand_back(tx, &id, &sid, r.as_deref(), &filer)
                })
                .await
                .map_err(store_error)?;
            if let (Some(rid), Some(note)) = (reply.clone(), h.note) {
                file_note(shared, &after.id, rid, &h.session, note).await;
            }
            if again {
                crate::revisit::after_hand_back(shared, after.id.clone(), dropped(&after), reply);
            }
            let cid = after.id.clone();
            let after = shared
                .store
                .read(move |v| v.command(&cid))
                .await
                .ok()
                .flatten()
                .unwrap_or(after);
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::SessionGuard => {
            let g = SessionGuard::from_map(params)?;
            let mode = g.parsed_mode();
            let filer = cmd.actor_kind.clone();
            let by = herd_store::model::Actor {
                kind: ActorKind::parse(&cmd.actor_kind).unwrap_or(ActorKind::Local),
                id: cmd.actor_id.clone(),
            };
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    if tx
                        .guard(&g.session)?
                        .is_some_and(|x| x.mode == GuardMode::Held)
                    {
                        return Err(held_now(&g.session));
                    }
                    tx.approve_command(&id, Redecision::keep())?;
                    let from = tx.set_guard(&g.session, mode, &by)?;
                    tx.set_command_result(
                        &id,
                        &json!({ "mode": mode.as_str(), "from": from.as_str() }),
                    )?;
                    if from != mode && mode == GuardMode::Free {
                        loosened_notice(tx, &filer, kind, &guard_text(&g.session))?;
                    }
                    Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or_else(|| cmd.clone()))
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::SupervisorMode => {
            // Checked again as the profile is now: a supervisor removed since the switch was
            // filed refuses it.
            let s = SupervisorSwitch::from_map(params)?;
            supervisor_switchable(shared, &s)?;
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let c = tx.approve_command(&id, Redecision::keep())?;
                    // I4: a switch another caller filed raises its notice once approved.
                    if let Some(text) = set_supervisor(tx, &id, s.mode, until_of(&s))? {
                        loosened_notice(tx, &filer, CommandKind::SupervisorMode, &text)?;
                    }
                    Ok::<_, herd_store::Error>(tx.command(&id)?.unwrap_or(c))
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Loosen if kind == CommandKind::LitClear => {
            let c = LitClear::from_map(params)?;
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    tx.approve_command(&id, Redecision::keep())?;
                    // The clear lifts the holds its card shows and no other: each must be
                    // there and read as herdd stored it when the clear was filed. A hold
                    // made since is not named, so it stays. A waiting clear that names none
                    // is not one herdd filed, and lifts nothing.
                    let Some(named) = c.holds.as_deref() else {
                        return Err(herd_store::Error::Precondition {
                            reason: "changed",
                            message: format!(
                                "this clear of item {} names no hold: file a new one",
                                c.item
                            ),
                        });
                    };
                    let lift = holds_to_lift(&c.item, Some(named), tx)?;
                    // I4: a clear another caller filed raises its notice once approved.
                    lift_holds(tx, &id, &filer, &c.item, &lift)
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Loosen => {
            let filer = cmd.actor_kind.clone();
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let c = tx.approve_command(&id, Redecision::keep())?;
                    if kind == CommandKind::PolicyResume {
                        tx.set_pause(false, None)?;
                        loosened_notice(tx, &filer, kind, "herd resumed")?;
                    }
                    Ok::<_, herd_store::Error>(c)
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Record => {
            // Owner-confirmed records: applied in the approving transaction.
            let submitter = (cmd.actor_kind == "session").then(|| cmd.actor_id.clone());
            let item = cmd.item_id.clone();
            let lanes = crate::lanes::MoveGuard::of(&shared.profile());
            // Who filed the record: an item it moves into a lane is held in that caller's
            // name, not in the name of the owner who approves it.
            let filer = herd_store::model::Actor {
                kind: herd_protocol::ActorKind::parse(&cmd.actor_kind)
                    .unwrap_or(herd_protocol::ActorKind::Local),
                id: cmd.actor_id.clone(),
            };
            let after = shared
                .store
                .write(Origin::owner(), move |tx| {
                    let mut c = tx.approve_command(&id, Redecision::keep())?;
                    match kind {
                        CommandKind::ItemMilestone => {
                            if let Ok(m) = ItemMilestone::from_map(params.clone()) {
                                let item = m.item.clone().or(item).unwrap_or_default();
                                apply_milestone(tx, &item, &m)?;
                            }
                        }
                        CommandKind::ItemVerdict => {
                            if let Ok(v) = ItemVerdict::from_map(params.clone()) {
                                let mut more = Map::new();
                                if !v.evidence.is_empty() {
                                    more.insert("evidence".into(), json!(v.evidence));
                                }
                                tx.item_verdict_with(
                                    &v.item,
                                    v.verdict,
                                    &v.sha,
                                    v.note.as_deref(),
                                    more,
                                )?;
                                // As on submit: the result says whether it counted.
                                let head = match tx.item(&v.item)? {
                                    Some(row) => tx.item_head(&row)?,
                                    None => None,
                                };
                                let counted = verdict_counts(&v.sha, head.as_deref());
                                c = tx.set_command_result(
                                    &id,
                                    &json!({"counted": counted, "head": head}),
                                )?;
                            }
                        }
                        CommandKind::PlanImport => {
                            c = crate::import::apply_approved(
                                tx,
                                &id,
                                params.clone(),
                                &lanes,
                                &filer,
                            )?;
                        }
                        CommandKind::PlanRegister => {
                            if let (Ok(p), Some(s)) =
                                (PlanRegister::from_map(params.clone()), &submitter)
                            {
                                // A submitter that has ended would take the plan from the
                                // live planner for nothing.
                                let alive = tx.session(s)?.is_some_and(|row| {
                                    matches!(row.state, SessionState::Live | SessionState::Starting)
                                });
                                if !alive {
                                    return Err(herd_store::Error::Precondition {
                                        reason: "state",
                                        message: format!(
                                            "session {s} is no longer live: it cannot become the \
                                             planner of {}",
                                            p.plan
                                        ),
                                    });
                                }
                                tx.set_planner(&p.plan, Some(s))?;
                            }
                        }
                        _ => {}
                    }
                    Ok::<_, herd_store::Error>(c)
                })
                .await
                .map_err(store_error)?;
            Ok(result(&after, false))
        }
        CommandClass::Tighten => Err(ErrorBody::new(
            ErrorCode::Precondition,
            "a tightening is never suggested",
        )
        .detail("reason", "state")),
    }
}

pub(crate) fn files_of(installed: &[(String, String)]) -> String {
    let names: Vec<&str> = installed.iter().map(|(f, _)| f.as_str()).collect();
    if names.is_empty() {
        "none (their contents changed)".into()
    } else {
        names.join(", ")
    }
}

/// The kinds that take a session over, hand it back or set its guard.
fn guard_kind(kind: CommandKind) -> bool {
    matches!(
        kind,
        CommandKind::SessionTakeOver | CommandKind::SessionHandBack | CommandKind::SessionGuard
    )
}

/// Who may take a session over, hand it back or set its guard: the owner on the web, or a
/// `local` caller (the owner's shell). No session, no rule and not herdd: an agent never
/// holds a session, nor frees one.
fn guard_caller(caller: &Caller, kind: CommandKind) -> Result<(), ErrorBody> {
    if caller.owner_web() || caller.actor == ActorKind::Local {
        return Ok(());
    }
    Err(ErrorBody::new(
        ErrorCode::Refused,
        format!("only the owner sends {kind}: in the web app, or with herd from a shell"),
    )
    .detail("reason", not_allowed()))
}

/// The session a take over or a guard names: herd started it and it is live. herd types
/// into nothing else, so there is nothing else to hold.
async fn own_live_session(shared: &Shared, sid: &str) -> Result<(), ErrorBody> {
    let id = sid.to_string();
    let (row, own) = shared
        .store
        .read(move |v| {
            let row = v.session(&id)?;
            let own = row.is_some() && v.bound_by_herd(&id)?;
            Ok::<_, herd_store::Error>((row, own))
        })
        .await
        .map_err(store_error)?;
    let Some(s) = row else {
        return Err(
            ErrorBody::new(ErrorCode::NotFound, format!("no session {sid}"))
                .detail("session", sid.to_string()),
        );
    };
    if s.role.is_none() || !own {
        return Err(ErrorBody::new(
            ErrorCode::Refused,
            format!("session {sid} is not one herd started: herd types nothing into it anyway"),
        )
        .detail("reason", not_allowed()));
    }
    if s.state != SessionState::Live {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("session {sid} is {}, not live", s.state),
        )
        .detail("reason", "state"));
    }
    Ok(())
}

/// Whether the owner holds `sid` now.
fn held(tx: &Tx<'_>, sid: &str) -> herd_store::Result<bool> {
    Ok(tx.guard(sid)?.is_some_and(|g| g.mode == GuardMode::Held))
}

fn not_held(sid: &str) -> herd_store::Error {
    herd_store::Error::Precondition {
        reason: "state",
        message: format!("session {sid} is not held: there is nothing to hand back"),
    }
}

fn held_now(sid: &str) -> herd_store::Error {
    herd_store::Error::Precondition {
        reason: "held",
        message: format!(
            "session {sid} is held: hand it back first, and it goes back to its mode then"
        ),
    }
}

fn guard_text(sid: &str) -> String {
    format!("session {sid} is free: herd acts on it at its levels again")
}

/// Ends the hold of `sid` for the hand back `id`, and stores what it did as its result. True
/// with it when herd looks again at what it parked ([`crate::revisit`]): after a hold of the
/// owner's, not after herd's own hold of a session herdr restored outside its flags.
fn hand_back(
    tx: &mut Tx<'_>,
    id: &str,
    sid: &str,
    reply: Option<&str>,
    filer: &str,
) -> herd_store::Result<(Command, bool)> {
    let again = tx
        .guard(sid)?
        .is_some_and(|g| g.by.kind != ActorKind::Herdd);
    let h = tx.hand_back(sid, reply)?;
    tx.set_command_result(
        id,
        &json!({ "mode": h.mode.as_str(), "dropped": h.dropped, "reply": reply }),
    )?;
    // I4: the owner's own hand back appends its event and raises no notice.
    loosened_notice(
        tx,
        filer,
        CommandKind::SessionHandBack,
        &format!("session {sid} was handed back: herd acts on it again"),
    )?;
    let c = tx.command(id)?.ok_or_else(|| herd_store::Error::NotFound {
        what: "command",
        key: id.to_string(),
    })?;
    Ok((c, again))
}

/// The acts a hand back dropped, as its result names them.
fn dropped(back: &Command) -> Vec<String> {
    back.result
        .as_ref()
        .map(|r| r.to_value())
        .and_then(|r| serde_json::from_value(r["dropped"].clone()).ok())
        .unwrap_or_default()
}

/// Types the hand back's note into the session as its next message: a `pane.reply` from the
/// owner on the web, who wrote it (on the hand back, or on its card when approving). It goes
/// through the act check and the typing gate like any reply. When it cannot even be stored,
/// the hand back's result says why.
pub(crate) async fn file_note(
    shared: &Arc<Shared>,
    back: &str,
    reply: String,
    sid: &str,
    note: String,
) {
    let p = CmdSubmitParams {
        id: reply,
        kind: CommandKind::PaneReply.as_str().to_string(),
        params: json!({ "session": sid, "text": note })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..CmdSubmitParams::default()
    };
    if let Err(e) = act(shared, &Caller::owner(), CommandKind::PaneReply, &p, None).await {
        let id = back.to_string();
        let _ = shared
            .store
            .write(Origin::owner(), move |tx| {
                let mut r = tx
                    .command(&id)?
                    .and_then(|c| c.result.map(|r| r.to_value()))
                    .unwrap_or_else(|| json!({}));
                r["reply_error"] = json!(e.message);
                tx.set_command_result(&id, &r)
            })
            .await;
    }
}

/// I4: every loosening appends its event (the caller
/// does), and this raises its notice in the transaction that applies it, unless the loosening
/// is the owner's own action: applied by the owner on the web and either filed by the owner,
/// or an `ack` herdd filed for the owner's review. `filed_by` is the actor kind of the command
/// that asked for it and `kind` its kind. Any other loosening still raises its notice: one a
/// session, a local caller or a rule filed, one herdd filed that is not an `ack` (a rule's
/// `policy.resume`, say), and one applied by anyone but the owner on the web.
pub(crate) fn loosened_notice(
    tx: &mut Tx<'_>,
    filed_by: &str,
    kind: CommandKind,
    text: &str,
) -> herd_store::Result<()> {
    if owners_own(tx.origin(), filed_by, kind) {
        return Ok(());
    }
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .field("kind", "loosened")
            .field("text", text),
    )
    .map(drop)
}

/// Whether the supervisor may be switched to `s.mode`: `on_call` and `on_shift` need a
/// `[supervisor]` in the `rules.toml` the owner approved on the board.
fn supervisor_switchable(shared: &Shared, s: &SupervisorSwitch) -> Result<(), ErrorBody> {
    match s.mode {
        SupervisorMode::OnCall | SupervisorMode::OnShift
            if crate::supervisor::configured(&shared.profile()).is_none() =>
        {
            Err(ErrorBody::new(
                ErrorCode::Precondition,
                "no supervisor is set up: add [supervisor] to rules.toml and approve it on the \
                 board",
            )
            .detail("reason", "no_supervisor"))
        }
        _ => Ok(()),
    }
}

/// The end of a switch (`until`), already checked as an RFC 3339 time.
fn until_of(s: &SupervisorSwitch) -> Option<herd_protocol::Ms> {
    s.until.as_deref().and_then(|t| parse_ms(t).ok())
}

/// A switch with an end (`until`) must end in the future and go up: at its end herd puts the
/// supervisor back in the mode it has now, so a switch to that mode or a lower one has none
/// (`precondition`, reason `not_higher`).
async fn supervisor_until(shared: &Shared, s: &SupervisorSwitch) -> Result<(), ErrorBody> {
    let Some(until) = until_of(s) else {
        return Ok(());
    };
    if until <= shared.now() {
        return Err(ErrorBody::bad_param(
            "until",
            "the end is not in the future",
        ));
    }
    let now = shared
        .store
        .read(|v| crate::supervisor::mode_of(v).map(|m| m.0))
        .await
        .map_err(store_error)?;
    if s.mode <= now {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "herd's supervisor is {} now: an end bounds only a switch to a higher mode",
                now.as_str().replace('_', " ")
            ),
        )
        .detail("reason", "not_higher"));
    }
    Ok(())
}

/// Sets the supervisor's mode (`supervisor.mode`): one `policy.loosened` for a mode above the
/// one it has, or `policy.tightened` for one below, with `what: "supervisor"`. Nothing when it
/// is so already, its end included. A switch up with `until` keeps the mode it had as the one
/// to go back to then; any other switch drops an end. Returns the text of a loosening, for its
/// notice.
fn set_supervisor(
    tx: &mut Tx<'_>,
    id: &str,
    mode: SupervisorMode,
    until: Option<herd_protocol::Ms>,
) -> herd_store::Result<Option<String>> {
    use crate::supervisor::{End, ModeRow};
    let from = crate::supervisor::mode_of(tx)?.0;
    if from == mode {
        return Ok(None);
    }
    let kind = match mode < from {
        true => EventKind::PolicyTightened,
        false => EventKind::PolicyLoosened,
    };
    let row = ModeRow::with_end(
        mode,
        until.map(|until| End {
            until,
            back_to: from,
        }),
    );
    let mut detail = json!({"mode": mode.as_str(), "from": from.as_str(), "command": id});
    if let Some(e) = row.end {
        detail["until"] = json!(herd_protocol::format_ms(e.until));
        detail["then"] = json!(e.back_to.as_str());
    }
    tx.set_policy(
        crate::supervisor::MODE_KEY,
        &row.value(),
        EventDraft::new(kind)
            .field("what", "supervisor")
            .field("detail", detail),
    )?;
    Ok((mode > from).then(|| match mode {
        SupervisorMode::OnShift => {
            "herd's supervisor is on shift: it files the commands it decides on, within your \
             levels"
                .to_string()
        }
        _ => "herd's supervisor is on call".to_string(),
    }))
}

/// The holds of `item` a `lit.clear` lifts: the ones it names, or every hold in force when
/// it names none. A named hold that is gone, or that reads differently from what the clear
/// says of it, refuses the whole clear (`precondition`, reason `changed`): nothing a clear
/// did not show is lifted, and nothing of what it shows is lifted alone.
fn holds_to_lift(
    item: &str,
    named: Option<&[herd_protocol::kinds::HoldName]>,
    tx: &Tx<'_>,
) -> herd_store::Result<Vec<herd_store::model::LitHold>> {
    let in_force = tx.lit_holds(item)?;
    let Some(named) = named else {
        return Ok(in_force);
    };
    let changed = |message: String| herd_store::Error::Precondition {
        reason: "changed",
        message,
    };
    let mut lift = Vec::new();
    for n in named {
        match in_force.iter().find(|h| h.id() == n.id) {
            Some(h) if n.reads_as(&h.wire()) => lift.push(h.clone()),
            Some(h) => {
                return Err(changed(format!(
                    "the hold {} of item {item} reads differently now ({}): file a new clear \
                     for it",
                    n.id, h.reason
                )))
            }
            None => {
                return Err(changed(format!(
                    "item {item} has no hold {} now: file a new clear for what holds it",
                    n.id
                )))
            }
        }
    }
    Ok(lift)
}

/// Lifts `lift` from `item` for the `lit.clear` command `id`, which `filer` filed: the
/// result lists the holds lifted (`cleared`) and the ones that still hold the item
/// (`holds`), and a clear that lifted something raises the notice of a loosening (I4), unless
/// it is the owner's own.
fn lift_holds(
    tx: &mut Tx<'_>,
    id: &str,
    filer: &str,
    item: &str,
    lift: &[herd_store::model::LitHold],
) -> herd_store::Result<Command> {
    let ids: Vec<String> = lift.iter().map(|h| h.id()).collect();
    let lifted = tx.clear_lit(item, &ids)?;
    let left = tx.lit_holds(item)?;
    if !lifted.is_empty() {
        loosened_notice(
            tx,
            filer,
            CommandKind::LitClear,
            &lit_text(item, &ids, left.len()),
        )?;
    }
    let wire = |holds: &[herd_store::model::LitHold]| -> Vec<herd_protocol::types::Hold> {
        holds.iter().map(|h| h.wire()).collect()
    };
    tx.set_command_result(
        id,
        &json!({ "cleared": wire(&lifted), "holds": wire(&left) }),
    )
}

/// Whether a `lit.clear` sent again under the id of the waiting clear `stored` is that
/// clear: the same item and, when it names holds, the same ones.
fn same_clear(stored: &Command, kind: CommandKind, sent: &LitClear) -> bool {
    let params = stored.params.to_value();
    let ids = |v: &Value| -> Vec<String> {
        let mut ids: Vec<String> = v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| h["id"].as_str().map(str::to_string))
            .collect();
        ids.sort();
        ids
    };
    let named = sent.holds.as_ref().map(|holds| {
        let mut ids: Vec<String> = holds.iter().map(|h| h.id.clone()).collect();
        ids.sort();
        ids
    });
    stored.kind == kind.as_str()
        && params["item"] == json!(sent.item)
        && named.is_none_or(|n| n == ids(&params["holds"]))
}

/// What a clear that lifted the holds `ids` of `item` did, for the notice of a loosening.
fn lit_text(item: &str, ids: &[String], left: usize) -> String {
    let lifted = ids.join(", ");
    match left {
        0 => format!(
            "{item} is no longer forced Lit ({lifted} lifted): the switch of its lane applies \
             to it again"
        ),
        n => format!(
            "{lifted} lifted from {item}, which is still forced Lit: {n} other hold{} it",
            if n == 1 { " holds" } else { "s hold" }
        ),
    }
}

/// Whether a loosening of `kind`, filed by `filed_by` and applied in a transaction of
/// `origin`, is the owner's own action on the web. herdd counts only for an
/// `ack`: that is herdd asking the owner to review the owner's profile, while anything else
/// herdd files (rules file as herdd) is not the owner's doing.
fn owners_own(origin: &Origin, filed_by: &str, kind: CommandKind) -> bool {
    origin.actor.kind == herd_protocol::ActorKind::Owner
        && origin.channel == herd_protocol::Channel::Web
        && (filed_by == "owner" || (filed_by == "herdd" && kind == CommandKind::Ack))
}

/// `cmd.dismiss`: the owner on web, or the session that submitted it.
pub(crate) async fn dismiss(
    shared: &Shared,
    caller: &Caller,
    p: CmdIdParams,
) -> Result<Value, ErrorBody> {
    let cid = p.id.clone();
    let cmd = shared
        .store
        .read(move |v| v.command(&cid))
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            ErrorBody::new(ErrorCode::NotFound, format!("no command {}", p.id))
                .detail("command", p.id.clone())
        })?;
    let own = caller
        .session_id()
        .is_some_and(|s| s == cmd.actor_id && cmd.actor_kind == "session");
    if !caller.owner_web() && !own {
        return Err(ErrorBody::new(
            ErrorCode::Refused,
            "only the owner or the submitting session may dismiss",
        )
        .detail("reason", "not_allowed"));
    }
    let id = cmd.id.clone();
    let after = shared
        .store
        .write(caller.origin(), move |tx| tx.dismiss_command(&id))
        .await
        .map_err(store_error)?;
    Ok(result(&after, false))
}

/// Expires suggested and approved commands whose time passed, every second.
pub(crate) async fn expiry_loop(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = shared
            .store
            .write(Origin::herdd(), |tx| tx.expire_commands())
            .await;
        let now = shared.now();
        let mut web = crate::state::lock(&shared.web);
        web.codes.retain(|_, at| *at > now);
        let before = web.sessions.len();
        web.sessions.retain(|_, (_, at)| *at > now);
        if web.sessions.len() != before {
            crate::web_session::save_or_log(&shared.home, &web.sessions);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::owners_own;

    #[test]
    fn a_grant_needs_an_acknowledged_profile() {
        let text = std::fs::read_to_string(herd_testkit::example_profile_dir().join("policy.toml"))
            .unwrap();
        let mut p = herd_profile::ActiveProfile::defaults("example");
        p.policy = Some(herd_profile::files::parse_policy(&text).unwrap());
        let now = 1_795_996_800_000;
        let serde_json::Value::Object(m) = serde_json::json!({
            "origin": "away",
            "kinds": ["nudge.ci"],
            "expires_at": herd_protocol::format_ms(now + 3_600_000),
        }) else {
            unreachable!()
        };
        let g = herd_protocol::kinds::GrantCreate::from_map(m).unwrap();
        // A policy is loaded but not acknowledged: no grant (I13).
        let e = super::grant_allowed(&p, &g, now).unwrap_err();
        assert_eq!(
            e.detail.get("reason"),
            Some(&serde_json::json!("not_acknowledged")),
            "{e:?}"
        );
        p.acked = true;
        assert!(super::grant_allowed(&p, &g, now).is_ok());
    }

    /// `grant_allowed` takes no caller: what it refuses, it refuses for the owner too.
    #[test]
    fn a_lane_grant_is_held_to_its_lane() {
        let text =
            "schema = 0\n[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n\
                    dim = { \"nudge.continue\" = \"click\" }\n\
                    dark = { \"nudge.continue\" = \"auto\", \"session.wake\" = \"auto\" }\n\
                    max_hours = 4\n";
        let mut p = herd_profile::ActiveProfile::defaults("example");
        p.policy = Some(herd_profile::files::parse_policy(text).unwrap());
        p.acked = true;
        let p = p;
        let now = 1_795_996_800_000;
        let ask_of = |p: &herd_profile::ActiveProfile, v: serde_json::Value| {
            let serde_json::Value::Object(m) = v else {
                unreachable!()
            };
            let g = herd_protocol::kinds::GrantCreate::from_map(m).unwrap();
            super::grant_allowed(p, &g, now)
        };
        let ask = |v: serde_json::Value| ask_of(&p, v);
        let lane = |light: &str, kinds: &[&str], hours: i64| {
            serde_json::json!({
                "origin": "lane", "lane": "docs", "light": light, "kinds": kinds,
                "expires_at": herd_protocol::format_ms(now + hours * 3_600_000),
            })
        };
        let param = |e: herd_protocol::ErrorBody| e.detail.get("param").cloned();
        // A kind outside the lane's table for the light.
        let e = ask(lane("dark", &["session.close"], 1)).unwrap_err();
        assert_eq!(param(e), Some(serde_json::json!("kinds")));
        let e = ask(lane("dim", &["session.wake"], 1)).unwrap_err();
        assert_eq!(param(e), Some(serde_json::json!("kinds")));
        // An end past max_hours, and one that is not later than now.
        let e = ask(lane("dark", &["nudge.continue"], 5)).unwrap_err();
        assert_eq!(param(e), Some(serde_json::json!("expires_at")));
        let e = ask(lane("dark", &["nudge.continue"], 0)).unwrap_err();
        assert_eq!(param(e), Some(serde_json::json!("expires_at")));
        // A lane the acknowledged policy does not have.
        let mut other = lane("dark", &["nudge.continue"], 1);
        other["lane"] = serde_json::json!("other");
        assert_eq!(
            param(ask(other).unwrap_err()),
            Some(serde_json::json!("lane"))
        );
        // What the lane allows; no kinds named means all of the light's table.
        let ok = ask(lane("dark", &["session.wake"], 4)).unwrap();
        assert_eq!(ok.grant.kinds, [CommandKind::SessionWake]);
        assert_eq!(
            ok.switch,
            Some(("docs".to_string(), herd_protocol::Light::Dark))
        );
        let all = ask(lane("dark", &[], 1)).unwrap();
        assert_eq!(
            all.grant.kinds,
            [CommandKind::NudgeContinue, CommandKind::SessionWake]
        );
        assert_eq!(all.grant.origin, herd_protocol::GrantOrigin::Lane);
        // Not acknowledged: no grant at all (I13).
        let mut unacked = p.clone();
        unacked.acked = false;
        let e = ask_of(&unacked, lane("dark", &["nudge.continue"], 1)).unwrap_err();
        assert_eq!(
            e.detail.get("reason"),
            Some(&serde_json::json!("not_acknowledged"))
        );
    }
    use herd_protocol::{Channel, CommandKind};
    use herd_store::model::Origin;

    const LOOSENINGS: [CommandKind; 3] = [
        CommandKind::Ack,
        CommandKind::PolicyResume,
        CommandKind::GrantCreate,
    ];

    #[test]
    fn only_the_owners_own_loosening_on_the_web_goes_without_a_notice() {
        // Filed by the owner and applied by the owner on the web, any kind.
        for kind in LOOSENINGS {
            assert!(owners_own(&Origin::owner(), "owner", kind), "{kind:?}");
        }
        // An ack herdd filed for the owner's review counts as the owner's own.
        assert!(owners_own(&Origin::owner(), "herdd", CommandKind::Ack));
        // Anything else herdd files (rules file as herdd) raises its notice once approved.
        for kind in [CommandKind::PolicyResume, CommandKind::GrantCreate] {
            assert!(!owners_own(&Origin::owner(), "herdd", kind), "{kind:?}");
        }
        // Filed by someone else and approved by the owner: the notice stays. `rule` is an
        // actor kind of the protocol, though rules file as herdd today.
        for filer in ["session", "local", "rule", ""] {
            for kind in LOOSENINGS {
                assert!(
                    !owners_own(&Origin::owner(), filer, kind),
                    "{filer} {kind:?}"
                );
            }
        }
        // Applied by anyone but the owner on the web: the notice stays.
        for origin in [
            Origin::herdd(),
            Origin::local(Channel::Socket),
            Origin::session("s_01JFA0Q8Z6T0V9W4K3M7N5P1B2", Channel::Socket),
        ] {
            for filer in ["owner", "herdd"] {
                for kind in LOOSENINGS {
                    assert!(
                        !owners_own(&origin, filer, kind),
                        "{origin:?} {filer} {kind:?}"
                    );
                }
            }
        }
    }
}

//! Rules firing (profile.md section 6): schedules, event rules, one-shots and command rules
//! of the acknowledged `rules.toml`, and a routine's `max_minutes`.
//!
//! - **Who acts.** A rule's `do` is filed through the normal `cmd.submit` pipeline as actor
//!   `rule` (channel `rule`, id the rule's id), so rights, the act check, `decide()`, levels,
//!   caps, the deny list and pause apply as to any caller (C3). An `argv` rule files
//!   `rule.exec` (C4), which the executor runs.
//! - **Only acknowledged rules, only trusted ones** (I6, profile.md section 9): nothing fires
//!   without an acknowledged profile or while the acknowledgement of `rules.toml` does not
//!   point at the owner's web event with the same hash.
//! - **Fired** (C5): a `counters` row `rule:<id>` per period of a schedule (window 0 for a
//!   one-shot: once ever), with `rule.fired` in the same transaction. A period skipped is
//!   `rule-skipped:<id>` with `rule.skipped`. Periods are in [`herd_profile::schedule`].
//! - **No double fire across restarts.** The command a fire files has an id made from the rule
//!   and the period or event, so filing it again after a crash returns the stored command;
//!   a fire whose command exists is not filed again. Event rules read the log from a saved
//!   cursor (`herdd:rules`); the first start begins at the head, so history never fires.
//! - **Loop guard** (C5): an `on` rule never fires on an event whose actor is a rule, on
//!   `rule.fired`, `rule.skipped`, or on an event whose cause chain (event to command to
//!   command, through `cause`) reaches a command a rule filed: the `cmd.*` of a rule's own
//!   commands (`cmd.finished` of herdd's run included), and whatever a command rule's program
//!   files with its `HERD_RULE_RUN` token. At most `rate` times per window too (60 per hour
//!   when the rule names none).
//! - **Routines.** A routine does not fire while the start its last fire filed waits
//!   (`suggested` or `approved`) or the session it started is live (`rule.skipped`, why
//!   `running`), so a start left unapproved never piles up. A routine `live` longer than `[roles.routine]
//!   max_minutes` opens `session.over_time`, which herdd answers with `session.close` at its
//!   level (data.md section 6); the incident closes when the session ends.

use std::sync::Arc;

use herd_profile::files::RuleCfg;
use herd_profile::schedule::{self, Due, Rate, Trigger};
use herd_profile::ActiveProfile;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{
    format_ms, ActorKind, CommandKind, CommandStatus, Cursor, EventKind, IncidentKind, Ms, Role,
    SessionState,
};
use herd_store::model::{EventDraft, EventQuery, IncidentSource, Origin, SessionFilter, Subject};
use serde_json::{json, Map, Value};

use crate::state::Shared;
use crate::wire::Caller;

/// The consumer that holds the event rules' place in the log.
pub(crate) const CURSOR: &str = "herdd:rules";

/// What makes one fire distinct.
#[derive(Clone, Debug)]
enum Key {
    /// A schedule's period (its start, UTC).
    Period { window: Ms, late: bool, missed: u32 },
    /// An event: its id, kind and time.
    Event { id: String, kind: String, ts: Ms },
}

/// A command id made from the rule and what fired it: `c_` and a ULID whose time is the
/// period or the event and whose random part is a hash of the rule id and the key.
fn command_id(rule: &str, key: &Key) -> String {
    let (ts, text) = match key {
        Key::Period { window, .. } => (*window, format!("{rule}|p|{window}")),
        Key::Event { id, ts, .. } => (*ts, format!("{rule}|e|{id}")),
    };
    let mut r = [0u8; 10];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, slot) in r.iter_mut().enumerate() {
        for b in text.bytes().chain([i as u8]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        *slot = (h >> 24) as u8;
    }
    herd_protocol::ids::new_command_id(ts.max(0), r)
}

/// The params of what a rule files: its `do` minus `kind`, or `rule.exec` for an `argv` rule.
fn filed(rule: &RuleCfg, key: &Key) -> Option<(CommandKind, Map<String, Value>)> {
    if rule.argv.is_some() {
        let mut p = Map::new();
        p.insert("rule".into(), json!(rule.id));
        match key {
            Key::Event { id, .. } => p.insert("event".into(), json!(id)),
            Key::Period { window, .. } => p.insert("period".into(), json!(format_ms(*window))),
        };
        return Some((CommandKind::RuleExec, p));
    }
    let d = rule.do_.as_ref()?;
    let kind = rule.do_kind()?;
    let Ok(Value::Object(mut p)) = serde_json::to_value(d) else {
        return None;
    };
    p.remove("kind");
    Some((kind, p))
}

fn last_window(v: &herd_store::View<'_>, id: &str) -> herd_store::Result<Option<Ms>> {
    let a = v.counter_latest(&format!("rule:{id}"))?.map(|x| x.0);
    let b = v
        .counter_latest(&format!("rule-skipped:{id}"))?
        .map(|x| x.0);
    Ok(a.max(b))
}

fn expired(rule: &RuleCfg, now: Ms) -> bool {
    rule.expires
        .as_deref()
        .and_then(|x| herd_protocol::parse_ms(x).ok())
        .is_some_and(|x| x <= now)
}

/// Why a routine may not start again now: the start its last fire filed still waits for the
/// owner (`suggested` or `approved`), or the session it started is `starting` or `live`. The
/// last fire is the latest `rule:<id>` period (a skipped period filed nothing).
fn routine_running(v: &herd_store::View<'_>, rule: &RuleCfg) -> herd_store::Result<Option<String>> {
    let Some(w) = v.counter_latest(&format!("rule:{}", rule.id))?.map(|x| x.0) else {
        return Ok(None);
    };
    let id = command_id(
        &rule.id,
        &Key::Period {
            window: w,
            late: false,
            missed: 0,
        },
    );
    let Some(cmd) = v.command(&id)? else {
        return Ok(None);
    };
    if matches!(
        cmd.status,
        CommandStatus::Suggested | CommandStatus::Approved
    ) {
        return Ok(Some(format!(
            "its previous start {} still waits ({})",
            cmd.id,
            cmd.status.as_str()
        )));
    }
    let Some(sid) = cmd.session_id else {
        return Ok(None);
    };
    Ok(v.session(&sid)?
        .filter(|s| matches!(s.state, SessionState::Starting | SessionState::Live))
        .map(|s| format!("its previous session {} is still live", s.id)))
}

/// One schedule's decision this pass.
enum Plan {
    Fire(Key),
    Skip {
        window: Ms,
        why: &'static str,
        note: String,
    },
}

/// What one read of the store finds for the schedules.
fn schedules(
    v: &herd_store::View<'_>,
    rules: &[RuleCfg],
    now: Ms,
    offset: &dyn Fn(Ms) -> i32,
) -> herd_store::Result<Vec<(RuleCfg, Plan)>> {
    let known = v.policy("ack:rules.toml")?.map(|p| p.set_at);
    let mut out = Vec::new();
    for r in rules {
        let Some(t) = schedule::trigger(r) else {
            continue;
        };
        if matches!(t, Trigger::On(_)) || expired(r, now) {
            continue;
        }
        if r.once && v.counter_latest(&format!("rule:{}", r.id))?.is_some() {
            continue;
        }
        let last = last_window(v, &r.id)?;
        match schedule::due(&t, last, known, now, offset) {
            Due::Nothing => {}
            Due::Missed { window } => {
                let next = schedule::next_fire(&t, Some(window), now, offset)
                    .map(format_ms)
                    .unwrap_or_default();
                out.push((
                    r.clone(),
                    Plan::Skip {
                        window,
                        why: "missed",
                        note: format!(
                            "rule {} did not fire for {} while herdd was down; it is too late to \
                             fire now, so it fires next at {next}",
                            r.id,
                            format_ms(window)
                        ),
                    },
                ));
            }
            Due::Fire {
                window,
                late,
                missed,
            } => {
                if r.do_kind() == Some(CommandKind::SessionStart) {
                    if let Some(why) = routine_running(v, r)? {
                        out.push((
                            r.clone(),
                            Plan::Skip {
                                window,
                                why: "running",
                                note: format!("routine {} did not start: {why}", r.id),
                            },
                        ));
                        continue;
                    }
                }
                out.push((
                    r.clone(),
                    Plan::Fire(Key::Period {
                        window,
                        late,
                        missed,
                    }),
                ));
            }
        }
    }
    Ok(out)
}

/// How far the loop guard follows a cause chain.
const CAUSE_DEPTH: usize = 16;

/// Whether the loop guard keeps every rule off this event (C5): its actor is a rule, it is a
/// rule's own record, or its cause chain reaches a command a rule filed (a rule's `do`
/// command, its `rule.exec`, or what a command rule's program filed with its run token).
fn guarded(v: &herd_store::View<'_>, e: &herd_store::model::Event) -> herd_store::Result<bool> {
    if e.actor_kind == ActorKind::Rule.as_str()
        || e.kind == EventKind::RuleFired.as_str()
        || e.kind == EventKind::RuleSkipped.as_str()
        || (e.kind.starts_with("cmd.")
            && e.payload.to_value()["kind"].as_str() == Some(CommandKind::RuleExec.as_str()))
    {
        return Ok(true);
    }
    let mut cause = e.cause.clone();
    for _ in 0..CAUSE_DEPTH {
        let Some(c) = cause.take() else { break };
        if let Some(cmd) = v.command(&c)? {
            if cmd.actor_kind == ActorKind::Rule.as_str()
                || cmd.kind == CommandKind::RuleExec.as_str()
            {
                return Ok(true);
            }
            cause = cmd.cause;
        } else if let Some(seq) = c.rsplit('.').next().and_then(|x| x.parse::<i64>().ok()) {
            match v.event_at(seq)? {
                Some(ev) if ev.id() == c => {
                    if ev.actor_kind == ActorKind::Rule.as_str() {
                        return Ok(true);
                    }
                    cause = ev.cause;
                }
                _ => {}
            }
        }
    }
    Ok(false)
}

/// `where` holds for the event: equality on its plan, item, session, or the repository of its
/// item (no item, no match).
fn where_holds(
    v: &herd_store::View<'_>,
    rule: &RuleCfg,
    e: &herd_store::model::Event,
) -> herd_store::Result<bool> {
    let Some(w) = &rule.where_ else {
        return Ok(true);
    };
    for (k, want) in w {
        let ok = match k.as_str() {
            "plan" => e.plan_id.as_deref() == Some(want),
            "item" => e.item_id.as_deref() == Some(want),
            "session" => e.session_id.as_deref() == Some(want),
            "repo" => match &e.item_id {
                Some(i) => v.item(i)?.and_then(|i| i.repo).as_deref() == Some(want),
                None => false,
            },
            _ => false,
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The rate of an `on` rule.
fn rate_of(rule: &RuleCfg) -> Rate {
    rule.rate
        .as_deref()
        .and_then(Rate::parse)
        .unwrap_or(schedule::DEFAULT_RATE)
}

/// The fires the events after the cursor give, and the cursor after them.
fn events(
    v: &herd_store::View<'_>,
    rules: &[RuleCfg],
    since: Cursor,
    now: Ms,
    firing: bool,
) -> herd_store::Result<(Vec<(RuleCfg, Key)>, Cursor)> {
    let page = v.events(&EventQuery::after(since).limit(EventQuery::MAX_LIMIT))?;
    let mut out = Vec::new();
    if !firing {
        return Ok((out, page.next));
    }
    let on: Vec<(&RuleCfg, String)> = rules
        .iter()
        .filter_map(|r| r.on.clone().map(|o| (r, o)))
        .filter(|(r, _)| !expired(r, now))
        .collect();
    if on.is_empty() {
        return Ok((out, page.next));
    }
    for e in &page.events {
        if guarded(v, e)? {
            continue;
        }
        for (r, pattern) in &on {
            if !schedule::on_matches(pattern, &e.kind) || !where_holds(v, r, e)? {
                continue;
            }
            out.push((
                (*r).clone(),
                Key::Event {
                    id: e.id(),
                    kind: e.kind.clone(),
                    ts: e.ts,
                },
            ));
        }
    }
    Ok((out, page.next))
}

/// Records a skipped period: `rule-skipped:<id>`, `rule.skipped` and one notice.
async fn skip(shared: &Arc<Shared>, rule: &RuleCfg, window: Ms, why: &'static str, note: String) {
    let id = rule.id.clone();
    let _ = shared
        .store
        .write(Origin::rule(id.clone()), move |tx| {
            if tx.counter(&format!("rule-skipped:{id}"), window)? > 0 {
                return Ok(());
            }
            tx.count(&format!("rule-skipped:{id}"), window)?;
            tx.append_event(
                EventDraft::new(EventKind::RuleSkipped)
                    .field("rule", id.as_str())
                    .field("why", why)
                    .field("period", format_ms(window)),
            )?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "rule")
                    .field("text", note),
            )
            .map(drop)
        })
        .await;
}

/// The rate check of an event rule: false (and, the first time in its window, one
/// `rule.skipped` with a notice) when the rule fired `rate` times in this window already.
async fn within_rate(shared: &Arc<Shared>, rule: &RuleCfg, now: Ms) -> bool {
    let rate = rate_of(rule);
    let w = rate.window(now);
    let id = rule.id.clone();
    let n = shared
        .store
        .read({
            let id = id.clone();
            move |v| v.counter(&format!("rate:{id}"), w)
        })
        .await
        .unwrap_or(i64::MAX);
    if n < i64::from(rate.n) {
        return true;
    }
    let text = format!(
        "rule {id} reached its rate ({}): it does not fire again before {}",
        rule.rate.clone().unwrap_or_else(|| "60/h".into()),
        format_ms(w + rate.per_ms)
    );
    let _ = shared
        .store
        .write(Origin::rule(id.clone()), move |tx| {
            if tx.counter(&format!("rate-skipped:{id}"), w)? > 0 {
                return Ok(());
            }
            tx.count(&format!("rate-skipped:{id}"), w)?;
            tx.append_event(
                EventDraft::new(EventKind::RuleSkipped)
                    .field("rule", id.as_str())
                    .field("why", "rate"),
            )?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "rule")
                    .field("text", text),
            )
            .map(drop)
        })
        .await;
    false
}

/// What a fire finds of an earlier attempt at the same fire.
#[derive(Debug, PartialEq, Eq)]
enum Refile {
    /// Nothing: file the command and record the fire.
    New,
    /// The command was filed before a crash, the period not recorded: record it only.
    RecordOnly,
    /// Filed and recorded (or an event's command, filed already): nothing to do.
    Done,
}

/// The crash guard of a fire: a command filed under the fire's id is never filed again, and a
/// period recorded is never recorded twice.
fn refile(v: &herd_store::View<'_>, rule: &RuleCfg, key: &Key) -> herd_store::Result<Refile> {
    if v.command(&command_id(&rule.id, key))?.is_none() {
        return Ok(Refile::New);
    }
    let Key::Period { window, .. } = key else {
        return Ok(Refile::Done);
    };
    let w = if rule.once { 0 } else { *window };
    if v.counter(&format!("rule:{}", rule.id), w)? > 0 {
        return Ok(Refile::Done);
    }
    Ok(Refile::RecordOnly)
}

/// Files what `rule` does for `key` and records the fire.
async fn fire(shared: &Arc<Shared>, profile: &ActiveProfile, rule: &RuleCfg, key: Key) {
    let now = shared.now();
    let cid = command_id(&rule.id, &key);
    let period = match &key {
        Key::Period { window, .. } => Some(*window),
        Key::Event { .. } => None,
    };
    let (r2, k2) = (rule.clone(), key.clone());
    let exists = match shared.store.read(move |v| refile(v, &r2, &k2)).await {
        Ok(Refile::New) => false,
        Ok(Refile::RecordOnly) => true,
        Ok(Refile::Done) | Err(_) => return,
    };
    if rule.on.is_some() && !within_rate(shared, rule, now).await {
        return;
    }
    let mut error: Option<Value> = None;
    let mut status: Option<String> = None;
    if !exists {
        match filed(rule, &key) {
            None => error = Some(json!("the rule's do names no act kind")),
            Some((kind, params)) => {
                let ttl_h = profile
                    .profile
                    .as_ref()
                    .map(|p| p.watch.suggestion_ttl_h)
                    .unwrap_or(8);
                let p = CmdSubmitParams {
                    id: cid.clone(),
                    kind: kind.as_str().to_string(),
                    params,
                    expires_at: Some(format_ms(now + i64::from(ttl_h) * 3_600_000)),
                    wait_ms: None,
                    dry_run: false,
                };
                match crate::submit::submit(shared, &Caller::rule(&rule.id), p, None).await {
                    Ok(v) => {
                        status = v["command"]["status"].as_str().map(str::to_string);
                    }
                    Err(e) => error = Some(json!({"code": e.code.as_str(), "message": e.message})),
                }
            }
        }
    }
    let id = rule.id.clone();
    let once = rule.once;
    let rate = rule.on.is_some().then(|| rate_of(rule).window(now));
    let (why, extra) = match &key {
        Key::Period {
            window,
            late,
            missed,
        } => (
            if *late { "late" } else { "schedule" },
            json!({"period": format_ms(*window), "late": late, "missed": missed}),
        ),
        Key::Event { id, kind, .. } => ("event", json!({"event": id, "event_kind": kind})),
    };
    let cmd = cid.clone();
    let _ = shared
        .store
        .write(Origin::rule(id.clone()).caused_by(cid.clone()), move |tx| {
            if let Some(w) = period {
                tx.count(&format!("rule:{id}"), if once { 0 } else { w })?;
            } else if once {
                tx.count(&format!("rule:{id}"), 0)?;
            }
            if let Some(w) = rate {
                tx.count(&format!("rate:{id}"), w)?;
            }
            let mut d = EventDraft::new(EventKind::RuleFired)
                .field("rule", id.as_str())
                .field("why", why)
                .field("command", cmd.as_str());
            if let Value::Object(m) = extra {
                for (k, v) in m {
                    d = d.field(&k, v);
                }
            }
            if let Some(s) = status {
                d = d.field("status", s);
            }
            if let Some(e) = error {
                d = d.field("error", e);
            }
            tx.append_event(d).map(drop)
        })
        .await;
}

/// `session.over_time` for a routine past `max_minutes`; closes the incidents of routines that
/// ended.
async fn over_time(shared: &Arc<Shared>, profile: &ActiveProfile, now: Ms) {
    let max = profile
        .profile
        .as_ref()
        .and_then(|p| p.roles.routine.max_minutes)
        .unwrap_or(30);
    let max_ms = i64::from(max) * 60_000;
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let live = tx.sessions(&SessionFilter {
                states: vec![SessionState::Live],
                ..SessionFilter::default()
            })?;
            for s in &live {
                if s.role.as_deref() != Some(Role::Routine.as_str()) || now - s.created_at < max_ms
                {
                    continue;
                }
                tx.open_incident(
                    IncidentKind::SessionOverTime,
                    &format!("session:{}", s.id),
                    "",
                    Subject::session(s.id.clone()),
                    IncidentSource::Herd,
                )?;
            }
            for i in tx.open_incidents()? {
                if i.kind != IncidentKind::SessionOverTime.as_str() {
                    continue;
                }
                let gone = match &i.session_id {
                    Some(sid) => tx
                        .session(sid)?
                        .is_none_or(|s| s.state != SessionState::Live),
                    None => true,
                };
                if gone {
                    tx.close_incident(i.id)?;
                }
            }
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

/// One pass of rules firing.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let now = shared.now();
    let firing = profile.acked && profile.rules_trusted;
    let rules: Vec<RuleCfg> = if firing {
        profile
            .rules
            .as_ref()
            .map(|r| r.rule.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if profile.acked {
        over_time(shared, profile, now).await;
    }
    // Schedules.
    if !rules.is_empty() {
        let zone = shared.zone.clone();
        let rs = rules.clone();
        let plans = shared
            .store
            .read(move |v| schedules(v, &rs, now, &|t| zone.offset_s(t)))
            .await
            .unwrap_or_default();
        for (r, plan) in plans {
            match plan {
                Plan::Fire(key) => fire(shared, profile, &r, key).await,
                Plan::Skip { window, why, note } => skip(shared, &r, window, why, note).await,
            }
        }
    }
    // Event rules: from the saved cursor; the first time from the head. The cursor moves on
    // also while nothing may fire, so old events never fire late.
    let rs = rules.clone();
    let read = shared
        .store
        .read(move |v| {
            let since = match v.consumer(CURSOR)? {
                Some(c) => Cursor {
                    epoch: c.epoch,
                    seq: c.seq,
                },
                None => v.head()?,
            };
            let fresh = v.consumer(CURSOR)?.is_none();
            let (fires, next) = events(v, &rs, since, now, firing && !fresh)?;
            Ok::<_, herd_store::Error>((fires, next))
        })
        .await;
    let Ok((fires, next)) = read else { return };
    for (r, key) in fires {
        if r.once {
            let id = r.id.clone();
            let spent = shared
                .store
                .read(move |v| v.counter_latest(&format!("rule:{id}")))
                .await
                .ok()
                .flatten()
                .is_some();
            if spent {
                continue;
            }
        }
        fire(shared, profile, &r, key).await;
    }
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| tx.save_cursor(CURSOR, &next))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use herd_protocol::Channel;
    use herd_store::model::{Decided, NewCommand};
    use herd_store::{OpenOptions, Store};

    fn store() -> (Store, impl Sized) {
        let dir = herd_testkit::test_dir();
        let (store, _) = Store::open(OpenOptions::new(
            dir.path().join("herd.db"),
            "7f3a9c21",
            "example",
        ))
        .unwrap();
        (store, dir)
    }

    fn rules(text: &str) -> Vec<RuleCfg> {
        herd_profile::files::parse_rules(text).unwrap().rule
    }

    fn file(store: &Store, origin: Origin, id: &str, kind: CommandKind, decided: Decided) {
        let id = id.to_string();
        store
            .write(origin, move |tx| {
                tx.submit_command(NewCommand::new(id, kind, decided).expires_at(4_102_444_800_000))
                    .map(drop)
            })
            .wait()
            .unwrap();
    }

    fn all_events(store: &Store) -> Vec<herd_store::model::Event> {
        store
            .read(|v| {
                let mut out = Vec::new();
                for seq in 1..500 {
                    if let Some(e) = v.event_at(seq)? {
                        out.push(e);
                    }
                }
                Ok::<_, herd_store::Error>(out)
            })
            .wait()
            .unwrap()
    }

    fn is_guarded(store: &Store, e: &herd_store::model::Event) -> bool {
        let e = e.clone();
        store.read(move |v| guarded(v, &e)).wait().unwrap()
    }

    fn local_id(n: u8) -> String {
        herd_protocol::ids::new_command_id(1_795_996_800_000, [n; 10])
    }

    #[test]
    fn the_loop_guard_follows_the_cause_chain_to_a_rules_command() {
        let (store, _d) = store();
        let ev = Key::Event {
            id: "7f3a9c21.b4e10c55.3".into(),
            kind: "cmd.decided".into(),
            ts: 1_795_996_800_000,
        };
        // A command rule's run, and what its program files with its token (actor local,
        // cause the run).
        let run = command_id("resume-on-decide", &ev);
        file(
            &store,
            Origin::rule("resume-on-decide"),
            &run,
            CommandKind::RuleExec,
            Decided::Approved,
        );
        let by_program = local_id(1);
        file(
            &store,
            Origin::local(Channel::Socket).caused_by(run.clone()),
            &by_program,
            CommandKind::PolicyResume,
            Decided::Suggested,
        );
        // A rule's own start, and something herdd writes about it (as for its cmd.finished).
        let start = command_id("check", &ev);
        file(
            &store,
            Origin::rule("check"),
            &start,
            CommandKind::SessionStart,
            Decided::Suggested,
        );
        store
            .write(Origin::herdd().caused_by(start.clone()), |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "test")
                        .field("text", "about the rule's start"),
                )
                .map(drop)
            })
            .wait()
            .unwrap();
        // A shell's own resume, with no token.
        let shell = local_id(2);
        file(
            &store,
            Origin::local(Channel::Socket),
            &shell,
            CommandKind::PolicyResume,
            Decided::Suggested,
        );
        let events = all_events(&store);
        let decided_of = |id: &str| {
            events
                .iter()
                .find(|e| e.kind == "cmd.decided" && e.cause.as_deref() == Some(id))
                .cloned()
                .unwrap_or_else(|| panic!("cmd.decided of {id}"))
        };
        let program = decided_of(&by_program);
        assert_eq!(program.actor_kind, "local");
        assert!(is_guarded(&store, &program), "the program's own resume");
        let about = events
            .iter()
            .find(|e| e.kind == "notice.raised" && e.cause.as_deref() == Some(start.as_str()))
            .unwrap();
        assert_eq!(about.actor_kind, "herdd");
        assert!(
            is_guarded(&store, about),
            "herdd's event about a rule's command"
        );
        assert!(
            !is_guarded(&store, &decided_of(&shell)),
            "a shell's resume fires rules"
        );
    }

    #[test]
    fn a_fire_whose_command_is_filed_and_recorded_does_nothing_again() {
        let (store, _d) = store();
        let r = rules(
            "schema = 0\n[[rule]]\nid = \"hourly\"\nevery = \"1h\"\nargv = [\"/bin/true\"]\n",
        )
        .remove(0);
        let key = Key::Period {
            window: 1_795_996_800_000,
            late: false,
            missed: 0,
        };
        let decide = |store: &Store| {
            let (r, k) = (r.clone(), key.clone());
            store.read(move |v| refile(v, &r, &k)).wait().unwrap()
        };
        assert_eq!(decide(&store), Refile::New);
        // Filed, then herdd stopped before the period was recorded: record only.
        let cid = command_id("hourly", &key);
        file(
            &store,
            Origin::rule("hourly"),
            &cid,
            CommandKind::RuleExec,
            Decided::Approved,
        );
        assert_eq!(decide(&store), Refile::RecordOnly);
        store
            .write(Origin::rule("hourly"), |tx| {
                tx.count("rule:hourly", 1_795_996_800_000)?;
                tx.append_event(EventDraft::new(EventKind::RuleFired).field("rule", "hourly"))
                    .map(drop)
            })
            .wait()
            .unwrap();
        assert_eq!(decide(&store), Refile::Done);
    }

    #[test]
    fn a_routine_waits_while_its_last_start_waits_for_the_owner() {
        let (store, _d) = store();
        let r = rules(
            "schema = 0\n[[rule]]\nid = \"check\"\nevery = \"1h\"\ndo = { kind = \"session.start\", role = \"routine\", prompt = \"prompts/check.md\", cwd = \"/home/user/repos/app\" }\n",
        )
        .remove(0);
        let running = |store: &Store| {
            let r = r.clone();
            store.read(move |v| routine_running(v, &r)).wait().unwrap()
        };
        assert_eq!(running(&store), None);
        let w = 1_795_996_800_000;
        let cid = command_id(
            "check",
            &Key::Period {
                window: w,
                late: false,
                missed: 0,
            },
        );
        file(
            &store,
            Origin::rule("check"),
            &cid,
            CommandKind::SessionStart,
            Decided::Suggested,
        );
        store
            .write(Origin::rule("check"), move |tx| {
                tx.count("rule:check", w)?;
                tx.append_event(EventDraft::new(EventKind::RuleFired).field("rule", "check"))
                    .map(drop)
            })
            .wait()
            .unwrap();
        // A skipped period after it does not hide the start that waits.
        store
            .write(Origin::rule("check"), move |tx| {
                tx.count("rule-skipped:check", w + 3_600_000)?;
                tx.append_event(EventDraft::new(EventKind::RuleSkipped).field("rule", "check"))
                    .map(drop)
            })
            .wait()
            .unwrap();
        let why = running(&store).expect("the waiting start holds the routine");
        assert!(why.contains("still waits"), "{why}");
        let c2 = cid.clone();
        store
            .write(Origin::owner(), move |tx| tx.dismiss_command(&c2).map(drop))
            .wait()
            .unwrap();
        assert_eq!(running(&store), None);
    }

    #[test]
    fn a_fire_has_one_command_id() {
        let k = Key::Period {
            window: 1_795_996_800_000,
            late: false,
            missed: 0,
        };
        let a = command_id("dependency-check", &k);
        assert_eq!(a, command_id("dependency-check", &k));
        assert!(herd_protocol::ids::command_id(&a).is_ok());
        assert_ne!(a, command_id("other", &k));
        let e = Key::Event {
            id: "7f3a9c21.b4e10c55.12".into(),
            kind: "notice.raised".into(),
            ts: 1_795_996_800_000,
        };
        let f = Key::Event {
            id: "7f3a9c21.b4e10c55.13".into(),
            kind: "notice.raised".into(),
            ts: 1_795_996_800_000,
        };
        assert_ne!(command_id("notify", &e), command_id("notify", &f));
    }
}

//! herdd's own rules that file commands (harness.md section 5, data.md section 6):
//!
//! - `session.wake` for a session herd started and bound that rests and has had news for
//!   longer than `watch.wake_grace_s`: at most one per unread head (the first unread news
//!   event of the session). A wake made at or after that event's time counts for it,
//!   whatever became of it (typed, dismissed, refused, expired), so a worker that never runs
//!   `herd events` gets one pointer, not one per turn, and a dismissed card does not come
//!   back for the same news. Status changes do not count: `idle` and `done` are one resting
//!   state, and a turn that ends again files nothing new. None while one waits. `[caps]`
//!   bounds the typed wakes per session (`decide()`, step 5). None for a harness with its own
//!   channel (dialect `pi_extension`: herd's Pi extension delivers the news itself;
//!   harness.md section 5, "the first of these ways that its harness has").
//! - A waiting wake (`suggested` or `approved`) of a session that has read all its news is
//!   withdrawn: `dismissed`, reason `already_read`.
//! - `nudge.continue` for each open `session.idle_stuck`, `nudge.report` for each open
//!   `report.missing`: one per incident. With a judge in the approved `rules.toml`, herd asks
//!   it first, once per incident, and only `continue` or no answer files the nudge
//!   ([`judge_one`]; profile.md section 6, "The judge"). A stretch the judge was asked about
//!   counts in `judge:<session>`, the window being when its incident opened, so it is never
//!   asked about again, not even after a restart.
//! - The forge nudges (data.md section 6): `nudge.ci` for an open `pr.ci_failed`,
//!   `nudge.conflict` for `pr.conflict` and `pr.behind`, `nudge.comments` for `pr.threads` and
//!   `pr.changes_requested`, to the item's live worker. One nudge covers every incident of
//!   its kind that was open when it was made (a conflict and a behind of one push get one
//!   nudge), and a worker started after the incident opened (`pr_session.start` with that
//!   task) gets none for it: its first prompt said so.
//!
//! - `session.close` for each open `session.over_time` (a routine past `max_minutes`), once.
//! - `dispatch.next` for an item that became ready: `todo`, every item it depends on `done`,
//!   no worker and no start waiting, its plan active. Only while the approved `policy.toml`
//!   has a `[dispatch]` table: without it none is filed at any level, and the ones that wait
//!   are withdrawn. With the table and no `max_workers` each is a card: herd starts an item
//!   by itself only when the table sets that limit. None is filed while herdr is not
//!   connected; what became ready then is filed when herdr is back. One for each time the
//!   item becomes ready, filed again only when herd may now start it itself (an away window
//!   opened for new work, a higher level, room under `[dispatch]`) or may no longer (the
//!   limit is gone, the level fell), and a waiting one whose item is not ready any more is
//!   withdrawn. One that is refused for good gets a notice. What is due is the executor's to say
//!   (`ExecutorPort::dispatch_due`); this loop files and withdraws ([`dispatch`]).
//!
//! - `pr.merge` for a ready item whose ready gate passed a head, in a repository the approved
//!   `[merge]` names, once per head: a `pr.merge` of the item for that head counts, whatever
//!   became of it. On the queue path only once the forge says the PR is approved. None while
//!   `pr.merge` is `off`. A card whose item is not ready any more, or whose gate passed another
//!   head since, is withdrawn ([`merges`]).
//!
//! - Nothing of the above for an item a breaker or its budget holds, or for its worker: no
//!   wake, no nudge, no judge, no `dispatch.next`, no `pr.merge` ([`crate::breakers`]). The
//!   owner's clear lets herd file again.
//!
//! The same loop runs the rules of `rules.toml` ([`crate::fire`]), the digest
//! ([`crate::digest`]), the breaker on progress ([`crate::breakers::pass`]), the hold and
//! `session.restart` of a session herdr restored outside its sandbox ([`crate::restored`]) and
//! the `review.start` of a ready pull request ([`crate::reviewers`]).
//!
//! Each is filed as herdd through the normal submit path, so `decide()` gives it its level
//! (a wake waits for the owner's click by default) and the act check refuses what may
//! not run. Every read goes through an index (`commands_by_session`, `commands_by_item`):
//! the rules never load every command row.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use herd_profile::files::{MergeAct, MergeCfg};
use herd_protocol::act::Judged;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{
    ActorKind, BlockedKind, Channel, CommandKind, CommandStatus, ContractVia, DoneRule, EventKind,
    FactSource, GuardMode, HoldSource, IncidentKind, ItemState, JudgeVerdict, Level, Ms, Role,
    SessionState, SessionStatus,
};
use herd_store::model::{
    CommandFilter, EventDraft, IncidentSource, ItemFilter, Origin, SessionFilter, Subject,
};
use serde_json::{json, Map, Value};

use crate::state::{lock, Shared};
use crate::wire::Caller;

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        session: None,
        ctx_mismatch: false,
        rule: None,
        cause: None,
        pane: None,
    }
}

/// What one look at the store finds to do.
#[derive(Debug, Default)]
struct Due {
    /// Commands to file.
    file: Vec<(CommandKind, Map<String, Value>)>,
    /// Waiting wakes to withdraw: their session read its news.
    withdraw: Vec<String>,
    /// Stuck stretches to ask the judge about.
    judge: Vec<JudgeDue>,
    /// Every open `session.idle_stuck`.
    stuck: Vec<i64>,
}

/// Whether a pass asks the judge before `nudge.continue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Judge {
    /// No judge runs: the nudge is filed as without one.
    Off,
    /// A judge runs, but not now: herd is paused, or herdr is not connected or within its
    /// reconnect grace. The stretch waits for it.
    Wait,
    /// Ask it.
    Ask,
}

/// One stuck stretch to ask the judge about: its worker and its `session.idle_stuck`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct JudgeDue {
    session: String,
    incident: i64,
    opened_at: Ms,
}

/// The counter of a worker's stretches the judge was asked about (data.md section 3).
fn judge_counter(session: &str) -> String {
    format!("judge:{session}")
}

/// What one look at the store finds.
fn due(
    view: &herd_store::View<'_>,
    now: herd_protocol::Ms,
    grace_ms: i64,
    own_channel: &std::collections::HashSet<String>,
    judge: Judge,
) -> herd_store::Result<Due> {
    let mut out = Due::default();
    let judge = if judge == Judge::Ask && view.paused()? {
        Judge::Wait
    } else {
        judge
    };
    let live = view.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    // The items a breaker or their budget holds: herd files nothing of its own for them or
    // their workers.
    let parked = crate::breakers::parked(view)?;
    for s in &live {
        if s.role.is_none() {
            continue;
        }
        let wakes = view.commands(&CommandFilter::of_session(&s.id, CommandKind::SessionWake))?;
        let waiting = |c: &herd_store::model::Command| {
            matches!(c.status, CommandStatus::Suggested | CommandStatus::Approved)
        };
        let Some(news) = view.first_news(&s.id)? else {
            out.withdraw
                .extend(wakes.iter().filter(|c| waiting(c)).map(|c| c.id.clone()));
            continue;
        };
        // Never for a row whose binding herd did not make (restored): herd types nothing
        // into an agent it did not start.
        if !s.status.is_resting() || !view.bound_by_herd(&s.id)? {
            continue;
        }
        // An agent herd adopted runs without herd's extension: it has no channel of its own.
        let adopted = s.contract_via.as_deref() == Some(ContractVia::FirstPrompt.as_str());
        if own_channel.contains(&s.harness) && !adopted {
            continue;
        }
        if s.item_id.as_ref().is_some_and(|i| parked.contains(i)) {
            continue;
        }
        if now - news.ts < grace_ms {
            continue;
        }
        let filed = wakes
            .iter()
            .any(|c| c.created_at >= news.ts || !c.status.is_terminal());
        if !filed {
            let mut p = Map::new();
            p.insert("session".into(), json!(s.id));
            out.file.push((CommandKind::SessionWake, p));
        }
    }
    for i in view.open_incidents()? {
        let Ok(ik) = IncidentKind::parse(&i.kind) else {
            continue;
        };
        // data.md section 6: a routine past `max_minutes` leads to `session.close` (herdd may
        // file it on `session.over_time`, wire.md section 8), once per incident: a close of
        // the session made since the incident opened counts, whatever became of it.
        if ik == IncidentKind::SessionOverTime {
            let Some(sid) = &i.session_id else { continue };
            let filed =
                view.commands(&CommandFilter::of_session(sid, CommandKind::SessionClose))?
                    .iter()
                    .any(|c| c.created_at >= i.opened_at)
                    || out.file.iter().any(|(k, p)| {
                        *k == CommandKind::SessionClose && p["session"] == json!(sid)
                    });
            if !filed {
                let mut p = Map::new();
                p.insert("session".into(), json!(sid));
                out.file.push((CommandKind::SessionClose, p));
            }
            continue;
        }
        if ik == IncidentKind::SessionIdleStuck {
            out.stuck.push(i.id);
        }
        let kind = match ik {
            IncidentKind::SessionIdleStuck => CommandKind::NudgeContinue,
            IncidentKind::ReportMissing => CommandKind::NudgeReport,
            IncidentKind::PrCiFailed => CommandKind::NudgeCi,
            IncidentKind::PrConflict | IncidentKind::PrBehind => CommandKind::NudgeConflict,
            IncidentKind::PrThreads | IncidentKind::PrChangesRequested => {
                CommandKind::NudgeComments
            }
            _ => continue,
        };
        if i.item_id.as_ref().is_some_and(|it| parked.contains(it)) {
            continue;
        }
        let forge = herd_protocol::kinds::FORGE_NUDGES.contains(&kind);
        // A nudge names the incident's item (data.md section 6): its commands are read
        // through the item's index, of this kind only.
        let mut filter = CommandFilter {
            kind: Some(kind),
            ..CommandFilter::default()
        };
        match (&i.item_id, &i.session_id) {
            (Some(item), _) => filter.item = Some(item.clone()),
            (None, Some(s)) => filter.session = Some(s.clone()),
            (None, None) => continue,
        }
        let filed = view.commands(&filter)?.iter().any(|c| {
            c.params.to_value()["incident"] == json!(i.id) || (forge && c.created_at >= i.opened_at)
        }) || out.file.iter().any(|(k, p)| {
            forge && *k == kind && p.get("item").and_then(Value::as_str) == i.item_id.as_deref()
        });
        if filed {
            continue;
        }
        let session = match (&i.session_id, &i.item_id) {
            (Some(s), _) => Some(s.clone()),
            (None, Some(item)) => view
                .sessions(&SessionFilter {
                    item: Some(item.clone()),
                    states: vec![SessionState::Live],
                    ..SessionFilter::default()
                })?
                .into_iter()
                .find(|s| {
                    s.role.as_deref() == Some(Role::Worker.as_str())
                        && (!forge || s.created_at <= i.opened_at)
                })
                .map(|s| s.id),
            _ => None,
        };
        // A nudge with no live worker makes nothing (data.md section 6).
        let Some(session) = session else {
            continue;
        };
        // A session the owner holds gets no judge call: its nudge is filed as without a
        // judge, and herd parks it (`refused`, reason `held`). A guard that cannot be read
        // counts as held.
        let held = view
            .guard(&session)
            .map_or(true, |g| g.is_some_and(|g| g.mode == GuardMode::Held));
        if kind == CommandKind::NudgeContinue {
            // The judge's answer settled a stretch it was asked about ([`judge_one`]).
            if view.counter(&judge_counter(&session), i.opened_at)? > 0 {
                continue;
            }
            match judge {
                _ if held => {}
                Judge::Off => {}
                Judge::Wait => continue,
                Judge::Ask => {
                    out.judge.push(JudgeDue {
                        session,
                        incident: i.id,
                        opened_at: i.opened_at,
                    });
                    continue;
                }
            }
        }
        let mut p = Map::new();
        p.insert("session".into(), json!(session));
        p.insert("incident".into(), json!(i.id));
        if forge {
            // Only to find a second incident of this pass for the same item; not sent.
            p.insert("item".into(), json!(i.item_id));
        }
        out.file.push((kind, p));
    }
    Ok(out)
}

/// What one look finds for `pr.merge`.
#[derive(Debug, Default)]
struct Merges {
    /// `pr.merge` params to file.
    file: Vec<Map<String, Value>>,
    /// Waiting cards to withdraw.
    withdraw: Vec<String>,
    /// Waiting cards whose item a breaker, a band, a `lit.force` or a hard stop holds, to
    /// withdraw.
    held: Vec<String>,
}

/// Whether a hold of the item stops every merge of it ([`HoldSource::stops_merge`]).
fn merge_held(view: &herd_store::View<'_>, item: &str) -> herd_store::Result<bool> {
    Ok(view
        .lit_holds(item)?
        .iter()
        .any(|h| HoldSource::stored_stops_merge(&h.source)))
}

/// The reasons a `pr.merge` ends with when a hold stopped it: a breaker or the item budget
/// withdrew it, or a hold that stops every merge refused or withdrew it (`held`). Such a merge
/// doesn't count as filed, so herd files its head again once the owner lifts the hold.
const HELD_MERGE: [&str; 3] = ["breaker", "budget", "held"];

/// `pr.merge` for each ready item whose ready gate passed a head, in a repository `[merge]`
/// names, once per head, and only while the forge's snapshot says the act check would let it
/// through (on the queue path: approved) and no hold stops it. A card whose item is not ready
/// any more, whose gate passed another head, or that a breaker, a band or a `lit.force` holds,
/// is withdrawn.
fn merges(view: &herd_store::View<'_>, cfg: &MergeCfg, file: bool) -> herd_store::Result<Merges> {
    let mut out = Merges::default();
    let parked = crate::breakers::parked(view)?;
    let ready = view.items(&ItemFilter {
        plan: None,
        states: vec![ItemState::Ready],
    })?;
    for item in ready.iter().filter(|_| file) {
        if item.done_rule != DoneRule::PrMerged || parked.contains(&item.id) {
            continue;
        }
        if merge_held(view, &item.id)? {
            continue;
        }
        let (Some(repo), Some(n)) = (&item.repo, item.pr_number) else {
            continue;
        };
        let Some(act) = cfg.act(repo) else {
            continue;
        };
        let Some(sha) = view.gate_head(item)? else {
            continue;
        };
        // Only once the forge's snapshot says what the act check will ask (on the queue
        // path, approved): herdd files nothing the check would turn away, and files again
        // nothing it turned away.
        let Some(pr) = herd_forge::PrRef::new(repo, n) else {
            continue;
        };
        let Some(fact) = view.fact(FactSource::Forge, &pr.subject())? else {
            continue;
        };
        let snap = fact.snapshot.to_value();
        let facts = herd_forge::merge::Facts::of_snapshot(&snap);
        if herd_forge::merge::verify(&pr, &sha, act == MergeAct::Queue, &facts).is_err() {
            continue;
        }
        let filed = view
            .commands(&CommandFilter {
                item: Some(item.id.clone()),
                kind: Some(CommandKind::PrMerge),
                ..CommandFilter::default()
            })?
            .iter()
            .filter(|c| {
                let stopped = matches!(c.status, CommandStatus::Dismissed | CommandStatus::Refused)
                    && c.reason.as_deref().is_some_and(|r| HELD_MERGE.contains(&r));
                !stopped
            })
            .any(|c| c.params.to_value()["sha"] == json!(sha));
        if !filed {
            let mut p = Map::new();
            p.insert("item".into(), json!(item.id));
            p.insert("sha".into(), json!(sha));
            out.file.push(p);
        }
    }
    for c in view.commands(&CommandFilter {
        kind: Some(CommandKind::PrMerge),
        statuses: vec![CommandStatus::Suggested],
        ..CommandFilter::default()
    })? {
        let row = c
            .item_id
            .as_deref()
            .map(|i| view.item(i))
            .transpose()?
            .flatten();
        if let Some(i) = &row {
            if merge_held(view, &i.id)? {
                out.held.push(c.id.clone());
                continue;
            }
        }
        let gate = match row {
            Some(i) if i.state == ItemState::Ready => view.gate_head(&i)?,
            _ => None,
        };
        if gate.is_none() || c.params.to_value()["sha"].as_str() != gate.as_deref() {
            out.withdraw.push(c.id.clone());
        }
    }
    Ok(out)
}

/// Runs the rules every `Timings::rules_tick` while herdd runs.
pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(shared.timings.rules_tick).await;
        if shared.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let profile = shared.profile();
        // No acknowledged profile: compiled defaults, no herdr, nothing to file (I13).
        if !profile.acked {
            continue;
        }
        let grace = shared.timings.wake_grace_override.unwrap_or_else(|| {
            let s = profile
                .profile
                .as_ref()
                .map(|p| p.watch.wake_grace_s)
                .unwrap_or(20);
            Duration::from_secs(u64::from(s))
        });
        let now = shared.now();
        let grace_ms = grace.as_millis() as i64;
        let own_channel: std::collections::HashSet<String> = profile
            .manifests
            .iter()
            .filter(|m| m.hooks.dialect == herd_profile::harness::Dialect::PiExtension)
            .map(|m| m.id.clone())
            .collect();
        let judge = judge_mode(&shared, &profile);
        let found = shared
            .store
            .read(move |v| due(v, now, grace_ms, &own_channel, judge))
            .await
            .unwrap_or_default();
        // An incident stays in `judging` until it closes, so one whose answer was recorded
        // after this pass read the store is not asked about twice.
        lock(&shared.judging).retain(|id| found.stuck.contains(id));
        for j in found.judge {
            if lock(&shared.judging).insert(j.incident) {
                let s = shared.clone();
                tokio::spawn(async move { judge_one(&s, j).await });
            }
        }
        for id in found.withdraw {
            let _ = shared
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.withdraw_command(
                        &id,
                        "already_read",
                        "the session read its news before the wake was typed",
                    )
                })
                .await;
        }
        dispatch(&shared, &profile).await;
        // Rules of the acknowledged rules.toml, the day's digest, the breakers, the supervisor,
        // then the notices for the `[notices]` program.
        crate::fire::pass(&shared, &profile).await;
        crate::openings::pass(&shared, &profile).await;
        crate::digest::pass(&shared, &profile).await;
        crate::breakers::pass(&shared, &profile).await;
        crate::restored::pass(&shared, &profile).await;
        crate::reviewers::pass(&shared, &profile).await;
        crate::supervisor::pass(&shared, &profile).await;
        // `pr.merge`: filed while the approved policy names a repository in `[merge]` and the
        // kind is not `off` there.
        let policy = profile.policy.clone().unwrap_or_default();
        let file = !policy.merge.is_empty()
            && policy.levels.get(&CommandKind::PrMerge) != Some(&Level::Off);
        let cfg = policy.merge.clone();
        let m = shared
            .store
            .read(move |v| merges(v, &cfg, file))
            .await
            .unwrap_or_default();
        for id in m.withdraw {
            let _ = shared
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.withdraw_command(
                        &id,
                        "not_ready",
                        "the item is not ready at the head this merge names any more",
                    )
                })
                .await;
        }
        for id in m.held {
            let _ = shared
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.withdraw_command(
                        &id,
                        "held",
                        "a breaker, a band or a lit.force holds the item: herd merges it for \
                         nobody until the owner lifts that hold",
                    )
                })
                .await;
        }
        for params in m.file {
            let p = CmdSubmitParams {
                id: shared.new_command_id(),
                kind: CommandKind::PrMerge.as_str().to_string(),
                params,
                expires_at: None,
                wait_ms: None,
                dry_run: false,
            };
            let _ = crate::submit::submit(&shared, &herdd(), p, None).await;
        }
        crate::notices::pass(&shared, &profile).await;
        for (kind, mut params) in found.file {
            params.remove("item");
            let p = CmdSubmitParams {
                id: shared.new_command_id(),
                kind: kind.as_str().to_string(),
                params,
                expires_at: None,
                wait_ms: None,
                dry_run: false,
            };
            let _ = crate::submit::submit(&shared, &herdd(), p, None).await;
        }
    }
}

/// Whether this pass asks the judge: only with a `[judge]` in an approved `rules.toml` the
/// owner approved on the board (as for a command rule), only while `nudge.continue` isn't
/// `off` in the approved `policy.toml` (no grant or window lifts `off`, so the nudge the judge
/// guards could never be sent), and only while herdr is connected outside its reconnect
/// grace, since the judge reads the worker's pane.
fn judge_mode(shared: &Shared, profile: &herd_profile::ActiveProfile) -> Judge {
    let nudge_off = profile
        .policy
        .as_ref()
        .and_then(|p| p.levels.get(&CommandKind::NudgeContinue))
        == Some(&herd_protocol::Level::Off);
    let on = profile.acked
        && profile.rules_trusted
        && profile.rules.as_ref().is_some_and(|r| r.judge.is_some())
        && !nudge_off;
    if !on || shared.executor().is_none() {
        return Judge::Off;
    }
    match shared.observer() {
        Some(o) if o.settled() => Judge::Ask,
        _ => Judge::Wait,
    }
}

/// Asks the judge about one stuck stretch, records the answer and acts on it (profile.md
/// section 6, "The judge"): `continue`, or no answer, files `nudge.continue` as herd does
/// without a judge; `needs_user` raises what `herd ask` raises; `done` and `blocked` stay
/// quiet. Whatever the answer, the stretch is never asked about again. When herdd stops
/// meanwhile nothing is recorded, and herd asks again after the restart.
async fn judge_one(shared: &Arc<Shared>, j: JudgeDue) {
    let Some(exec) = shared.executor().cloned() else {
        return;
    };
    let started = shared.now();
    let judged = exec.judge(j.session.clone()).await;
    if shared.stopping.load(Ordering::SeqCst) {
        return;
    }
    let (verdict, reason, error, cost) = match judged {
        Judged::Stopped => return,
        Judged::Off => {
            nudge_continue(shared, &j).await;
            return;
        }
        Judged::Answer {
            verdict,
            reason,
            cost_usd,
        } => (Some(verdict), reason, None, cost_usd),
        Judged::Failed {
            error,
            why,
            cost_usd,
        } => (None, why, Some(error), cost_usd),
    };
    let now = shared.now();
    let ms = now - started;
    let day = crate::supervisor::day_start(shared, now);
    let (rec, why, err) = (j.clone(), reason.clone(), error.clone());
    let open = shared
        .store
        .write(Origin::herdd(), move |tx| {
            // The call is herd's own spend in the ledger, whatever it answered.
            let ran = crate::ledger::ran(err.as_deref());
            crate::ledger::count_call(tx, crate::ledger::Own::Judge, day, ran, cost)?;
            record_verdict(tx, &rec, verdict, &why, err.as_deref(), ms, cost)
        })
        .await
        .unwrap_or(true);
    // herd did not ask when it could not read the pane: that says nothing about the judge.
    if let Some(error) = error.as_deref().filter(|e| *e != "no_pane") {
        shared
            .notice_once(
                &format!("judge:{error}"),
                "judge",
                format!(
                    "herd's judge gave no answer ({reason}), so herd nudges as it does \
                     without a judge. The judge's output is in log/judge.log"
                ),
            )
            .await;
    }
    if open && matches!(verdict, None | Some(JudgeVerdict::Continue)) {
        nudge_continue(shared, &j).await;
    }
}

/// Records the judge's answer about one stretch in one transaction: a `session.judged`
/// event with what the call cost when the program said, the count in `judge:<session>`, and
/// for `needs_user` what `herd ask` raises (status `blocked` with a question, and a
/// `session.blocked` incident from `ask`), unless the session works again, ended or is
/// blocked already. True while the stretch is still open.
fn record_verdict(
    tx: &mut herd_store::Tx<'_>,
    j: &JudgeDue,
    verdict: Option<JudgeVerdict>,
    reason: &str,
    error: Option<&str>,
    ms: i64,
    cost_usd: Option<f64>,
) -> herd_store::Result<bool> {
    let open = tx
        .incident(j.incident)?
        .is_some_and(|i| i.closed_at.is_none());
    let row = tx.session(&j.session)?;
    let mut e = EventDraft::new(EventKind::SessionJudged)
        .subject(Subject {
            plan: row.as_ref().and_then(|s| s.plan_id.clone()),
            item: row.as_ref().and_then(|s| s.item_id.clone()),
            session: Some(j.session.clone()),
        })
        .field("incident", j.incident)
        .field("verdict", verdict.map(JudgeVerdict::as_str))
        .field("reason", reason)
        .field("ms", ms)
        .field("cost_usd", cost_usd);
    if let Some(error) = error {
        e = e.field("error", error);
    }
    tx.append_event(e)?;
    tx.count(&judge_counter(&j.session), j.opened_at)?;
    if open && verdict == Some(JudgeVerdict::NeedsUser) {
        let resting = row.filter(|s| s.state == SessionState::Live && s.status.is_resting());
        if let Some(s) = resting {
            if tx.open_blocked(&s.id)?.is_none() {
                let text = if reason.is_empty() {
                    "herd's judge says this session needs you".to_string()
                } else {
                    format!("herd's judge: {reason}")
                };
                tx.set_session_status(
                    &s.id,
                    SessionStatus::Blocked,
                    Some(BlockedKind::Question),
                    Some(&text),
                )?;
                let head = tx.now().to_string();
                tx.open_incident(
                    IncidentKind::SessionBlocked,
                    &format!("session:{}", s.id),
                    &head,
                    Subject::session(&s.id),
                    IncidentSource::Ask,
                )?;
            }
        }
    }
    Ok(open)
}

/// Files the stretch's `nudge.continue` as herd does without a judge, unless one was filed
/// for it meanwhile (the judge was taken out while it ran).
async fn nudge_continue(shared: &Arc<Shared>, j: &JudgeDue) {
    let (sid, id) = (j.session.clone(), j.incident);
    let filed = shared
        .store
        .read(move |v| {
            Ok::<_, herd_store::Error>(
                v.commands(&CommandFilter::of_session(&sid, CommandKind::NudgeContinue))?
                    .iter()
                    .any(|c| c.params.to_value()["incident"] == json!(id)),
            )
        })
        .await
        .unwrap_or(false);
    if filed {
        return;
    }
    let mut params = Map::new();
    params.insert("session".into(), json!(j.session));
    params.insert("incident".into(), json!(j.incident));
    let p = CmdSubmitParams {
        id: shared.new_command_id(),
        kind: CommandKind::NudgeContinue.as_str().to_string(),
        params,
        expires_at: None,
        wait_ms: None,
        dry_run: false,
    };
    let _ = crate::submit::submit(shared, &herdd(), p, None).await;
}

/// The dispatch rule: withdraws the waiting `dispatch.next` commands that have nothing left
/// to do, then files one for each item that became ready, as herdd through the normal submit
/// path. Without a `[dispatch]` table in the approved `policy.toml`, and while herdr is not
/// connected, the executor finds nothing to file. `decide()` gives each its level (`suggest` unless the policy or an away window
/// opened for new work says more), and a card waits as long as any suggestion of a rule
/// (`[watch].suggestion_ttl_h`).
async fn dispatch(shared: &Arc<Shared>, profile: &herd_profile::ActiveProfile) {
    let Some(exec) = shared.executor().cloned() else {
        return;
    };
    let found = exec.dispatch_due().await;
    for w in found.withdraw {
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                tx.withdraw_command(&w.command, &w.reason, &w.note)
            })
            .await;
    }
    let ttl_h = profile
        .profile
        .as_ref()
        .map(|p| p.watch.suggestion_ttl_h)
        .unwrap_or(8);
    let parked = shared
        .store
        .read(crate::breakers::parked)
        .await
        .unwrap_or_default();
    for params in found.file {
        // An item a breaker or its budget holds waits for the owner's clear.
        if params
            .get("item")
            .and_then(Value::as_str)
            .is_some_and(|i| parked.contains(i))
        {
            continue;
        }
        let id = shared.new_command_id();
        let item = params
            .get("item")
            .and_then(Value::as_str)
            .map(str::to_string);
        let p = CmdSubmitParams {
            id: id.clone(),
            kind: CommandKind::DispatchNext.as_str().to_string(),
            params,
            expires_at: Some(herd_protocol::format_ms(
                shared.now() + i64::from(ttl_h) * 3_600_000,
            )),
            wait_ms: None,
            dry_run: false,
        };
        let Ok(stored) = crate::submit::submit(shared, &herdd(), p, None).await else {
            continue;
        };
        // Nobody waits for the answer to a command herdd files. One that was refused for
        // good gets a notice, so the item is never left unstarted in silence.
        let c = &stored["command"];
        let text = match (c["status"].as_str(), c["reason"].as_str(), &item) {
            (Some("refused"), Some(reason), Some(item)) => {
                herd_protocol::act::dispatch_notice(item, &id, false, reason)
            }
            _ => None,
        };
        if let (Some(text), Some(item)) = (text, item) {
            let _ = shared
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .subject(Subject {
                                plan: item.split_once('/').map(|(plan, _)| plan.to_string()),
                                item: Some(item),
                                session: None,
                            })
                            .field("kind", "dispatch")
                            .field("text", text),
                    )
                    .map(drop)
                })
                .await;
        }
    }
}

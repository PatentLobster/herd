//! `dispatch.next` (wire.md section 8): starting the worker of an item whose dependencies are
//! done.
//!
//! Three things live here, all pure reads of one store view:
//!
//! - [`readiness`]: whether an item may be dispatched now, since when, and why in one line.
//! - [`Load`]: the workers that count against `[dispatch]` in `policy.toml`.
//! - [`check`], the act check, and [`due`], what herdd's dispatch rule finds to file and to
//!   withdraw. Both use the two above, so the rule never files what the check would refuse
//!   for not being ready.
//!
//! A `dispatch.next` that runs is a `session.start` of role `worker` for its item: the check
//! ends in the start's own check ([`crate::check`]), and the executor runs it on the start
//! path ([`crate::start`]). It has its own level (`suggest` unless the policy or an away
//! window opened for new work says more), and only herdd and the owner may submit it.
//!
//! herdd files one only while the approved `policy.toml` has a `[dispatch]` table ([`on`]).
//! Without the table [`due`] files nothing and withdraws what herdd filed before; the
//! owner's own request still runs.
//!
//! herd starts an item by itself only when that table sets `max_workers` to 1 or more.
//! Without it `decide()` caps every `dispatch.next` but the owner's own at `click`, so what
//! herdd files is a card. Nothing here reads the key for that: the level `decide()` gives
//! is the one place that says whether a command runs.
//!
//! herdd files none while herdr is not connected ([`Herdr`]), and the check refuses one that
//! would act then (`herdr_down`), so an outage costs an item nothing: no card, no failed
//! start, no notice. A command that met the outage all the same is no answer about its item
//! ([`answer`]), and the item is filed again when herdr is back. What its start had done by
//! then does not stand in the way of the next one: a worktree it made is used again, and
//! the branch it recorded on the item for that worktree is no change of the item
//! ([`readiness`]).
//!
//! Above `click` herd starts by itself only what a merge it watched led to
//! ([`Ready::led`]): the last of the item's dependencies became `done` because herd saw its
//! pull request open and then merged, and the item has not changed since. Every other ready
//! item is capped at `click` by `decide()`. Anyone who may make an item or write a plan note
//! can make an item ready in every other way (an item that waits for nothing, a dependency
//! taken away, a dependency that arrives `done` or is pointed at an old merge), and none of
//! them may start a worker without the owner's click by asking for one.
//!
//! Nor does herd start by itself an item it already has an answer about ([`answer`]): the
//! owner dismissed a `dispatch.next` of it, one ran, or one was refused for good. The answer
//! outlives the readiness it was given in, so an item made ready a second time (a dependency
//! added and then merged) is a card again, not a start.
//!
//! When things happened is read from herd's own event log ([`herd_store::View::item_log`]),
//! never from the times on an item's row: an import and a plan note write those themselves.

use std::collections::BTreeMap;

use herd_profile::files::DispatchCfg;
use herd_profile::policy::DecidedAs;
use herd_profile::{rights, ActiveProfile};
use herd_protocol::act::{
    refused_at_level, ActFacts, CheckCaller, DispatchDue, DispatchWithdraw, Refusal,
    DISPATCH_ITEM_FACTS, DISPATCH_NOT_READY, HERDR_DOWN, HERDR_UNAVAILABLE, PR_MERGED,
};
use herd_protocol::kinds::DispatchNext;
use herd_protocol::{
    ActorKind, CommandKind, CommandStatus, DoneRule, ErrorCode, ItemState, Level, Ms, PlanState,
    SessionState,
};
use herd_store::model::{Command, CommandFilter, Item, SessionFilter};
use herd_store::View;
use serde_json::{json, Map, Value};

use crate::check::{last_start_run, not_allowed, refuse, start_met_outage, who, Prepared};
use crate::Composer;

/// The most `dispatch.next` commands herdd files for one item in an hour, whatever became of
/// them: a bound on the rule, should it ever disagree with itself. It is a rate and not a
/// count per readiness, so the cards herdd itself withdrew (a start that waited and expired,
/// a pause, a window that opened) never stop an item for good.
const MAX_PER_HOUR: usize = 8;

const HOUR_MS: Ms = 3_600_000;

/// An item that may be dispatched now.
pub(crate) struct Ready {
    /// When it became ready, by herd's own log: the latest of the time herd made the item
    /// and the times its dependencies came to `done`.
    pub since: Ms,
    /// When the item, its dependencies or its state last changed, by herd's own log. The
    /// branch a start of the item recorded on it before that start met a herdr outage is not
    /// counted.
    pub changed: Ms,
    /// What made it ready, in one line ("a merged; b can start").
    pub why: String,
    /// A merge herd watched led to it: the item depends on something, the last of those
    /// to become `done` did so because herd saw its pull request open and then merged
    /// ([`PR_MERGED`]), and nothing about the item changed after that. Only such an item may
    /// herd start without the owner's click.
    pub led: bool,
    /// herd already has an answer about the item: an earlier `dispatch.next` of it, in this
    /// readiness or one before, that the owner dismissed, that ran, or that was refused for
    /// good ([`answer`]). herd does not start such an item without the owner's click, whatever
    /// led to it.
    pub answered: bool,
}

impl Ready {
    /// What `decide()` is told ([`ActFacts::bare`]): herd may not run a `dispatch.next` for
    /// this item by itself, so it stops at `click`.
    pub(crate) fn bare(&self) -> bool {
        !self.led || self.answered
    }
}

/// Why an item may not be dispatched now.
pub(crate) struct NotReady {
    pub reason: &'static str,
    pub message: String,
}

fn not_ready(reason: &'static str, message: String) -> herd_store::Result<Result<Ready, NotReady>> {
    Ok(Err(NotReady { reason, message }))
}

/// A dependency as the reason names it: its key inside the item's plan, else its full id.
fn label(dep: &str, item: &Item) -> String {
    match dep.split_once('/') {
        Some((plan, key)) if plan == item.plan_id => key.to_string(),
        _ => dep.to_string(),
    }
}

/// "a", "a and b", "a, b and c", "a, b and 2 more".
fn names(keys: &[String]) -> String {
    match keys {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// What an item's note says it depends on that made no edge, as the plan source leaves it in
/// `items.extra` (data.md section 10).
struct Unseen {
    /// `depends_on_pending`: the keys no item has yet.
    pending: Vec<String>,
    /// `depends_on_refused`: the keys herd made no edge for, because the edge would close a
    /// cycle.
    refused: Vec<String>,
    /// `depends_on_text` holds a dependency in words. `none` and an empty value are no
    /// dependency, as in the plan's status file.
    text: bool,
}

impl Unseen {
    fn of(item: &Item) -> Unseen {
        let extra = item.extra.to_value();
        let keys = |name: &str| -> Vec<String> {
            extra
                .get(name)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let (pending, refused) = (keys("depends_on_pending"), keys("depends_on_refused"));
        let text = extra
            .get("depends_on_text")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|t| !t.is_empty() && !t.eq_ignore_ascii_case("none"));
        Unseen {
            pending,
            refused,
            text,
        }
    }
}

/// Whether `item` may be dispatched now (data.md section 4, "Dispatching the next item"): it
/// is `todo`, its plan is active, every item it depends on is `done`, its note names no
/// dependency herd cannot see done ([`Unseen`]), it is no thin issue (`extra.intake_thin`), no
/// worker for it is `starting` or `live`, no
/// start of it waits, and the last start of it that ran did not end `unknown`. `skip` names
/// the commands that do not count as a waiting start: the command being checked itself, or
/// for the rule every `dispatch.next` (the rule looks at those itself).
pub(crate) fn readiness(
    view: &View<'_>,
    item: &Item,
    skip: &dyn Fn(&Command) -> bool,
) -> herd_store::Result<Result<Ready, NotReady>> {
    let id = &item.id;
    if item.state != ItemState::Todo {
        return not_ready("state", format!("item {id} is {}, not todo", item.state));
    }
    let active = view
        .plan(&item.plan_id)?
        .is_some_and(|p| p.state == PlanState::Active);
    if !active {
        return not_ready(
            "plan_archived",
            format!("plan {} is not active", item.plan_id),
        );
    }
    let (mut done, mut waits, mut merged) = (Vec::new(), Vec::new(), true);
    let mut done_ids = Vec::new();
    for d in view.deps(id)? {
        match view.item(&d.depends_on)? {
            Some(dep) if dep.state == ItemState::Done => {
                merged &= dep.done_rule == DoneRule::PrMerged;
                done.push(label(&dep.id, item));
                done_ids.push(dep.id);
            }
            _ => waits.push(label(&d.depends_on, item)),
        }
    }
    if !waits.is_empty() {
        return not_ready("deps", format!("item {id} waits for {}", names(&waits)));
    }
    // A dependency the item's note names that made no edge (data.md section 10): a key no
    // item has yet, one herd refused an edge for, or one written in words. herd cannot see
    // any of them done, so the item waits.
    let unseen = Unseen::of(item);
    if !unseen.pending.is_empty() {
        return not_ready(
            "deps",
            format!(
                "item {id} waits for {}: no item has that key yet",
                names(&unseen.pending)
            ),
        );
    }
    if !unseen.refused.is_empty() {
        return not_ready(
            "deps",
            format!(
                "the note of item {id} depends on {}, which herd did not keep (it would close \
                 a cycle); start it with herd spawn",
                names(&unseen.refused)
            ),
        );
    }
    if unseen.text {
        // The words are the note's, not herd's: they are not repeated here.
        return not_ready(
            "deps",
            format!(
                "the note of item {id} gives depends_on in words, which herd does not read; \
                 start it with herd spawn"
            ),
        );
    }
    // An issue handed to herd with no acceptance criteria (data.md section 10c) is a card for
    // the owner, not work: it waits until the issue is filled in, or the owner starts it.
    if item.extra.to_value().get("intake_thin") == Some(&Value::Bool(true)) {
        return not_ready(
            "thin",
            format!(
                "item {id} came from an issue that lists no acceptance criteria: fill in the \
                 issue, or start the item with herd spawn"
            ),
        );
    }
    let busy = view
        .sessions(&SessionFilter {
            item: Some(id.clone()),
            ..SessionFilter::default()
        })?
        .into_iter()
        .any(|s| {
            s.role.as_deref() == Some("worker")
                && matches!(s.state, SessionState::Starting | SessionState::Live)
        });
    if busy {
        return not_ready("worker_exists", format!("item {id} has a worker session"));
    }
    let commands = view.commands(&CommandFilter {
        item: Some(id.clone()),
        ..CommandFilter::default()
    })?;
    for c in &commands {
        if skip(c) {
            continue;
        }
        // A start of the item someone asked for that has not ended: a card that waits for
        // the owner, one about to run, one that runs. A `dispatch.next` that only waits as a
        // card is not a start yet (at `suggest` nobody can approve it).
        let waits = matches!(
            (CommandKind::parse(&c.kind), c.status),
            (
                Ok(CommandKind::SessionStart),
                CommandStatus::Suggested | CommandStatus::Approved | CommandStatus::Running,
            ) | (
                Ok(CommandKind::DispatchNext),
                CommandStatus::Approved | CommandStatus::Running
            )
        );
        if waits {
            return not_ready(
                "start_waiting",
                format!("a start of item {id} already waits ({} {})", c.kind, c.id),
            );
        }
    }
    // A start that ended `unknown` may have left an agent in its pane (herdd stopped while
    // it ran, or herdr never answered), and an unknown outcome is never retried by herd.
    // While it is the last start of the item that ran, the item waits for the owner: a start
    // by hand that runs to an end is a later one. Last is by when a start ended, not by when
    // it was asked for: a card may be approved long after a newer start has run.
    let last_run = last_start_run(&commands);
    if let Some(c) = last_run.filter(|c| c.status == CommandStatus::Unknown) {
        return not_ready(
            "start_unknown",
            format!(
                "a start of item {id} ended unknown ({} {}): look at its pane, then start \
                 the item with herd spawn",
                c.kind, c.id
            ),
        );
    }
    let key = &item.key;
    let why = match (done.is_empty(), done.len(), merged) {
        (true, _, _) => format!("{key} waits for nothing; it can start"),
        (false, _, true) => format!("{} merged; {key} can start", names(&done)),
        (false, 1, false) => format!("{} is done; {key} can start", names(&done)),
        (false, _, false) => format!("{} are done; {key} can start", names(&done)),
    };
    // When the item was made and last changed, and how each dependency became done, are
    // read from herd's own log. The times on the rows are what an import or a note gave
    // them: a dependency "done" in the future, or an item "made" long ago, would otherwise
    // look like a merge that just led to the item. An item with no such event in the log
    // counts as older than everything the log holds, and as not watched.
    //
    // The branch a start rendered for the worktree it made, and recorded on the item, is no
    // change of the item when that start then met a herdr outage. The write is later than
    // the merge, and counted as a change it would turn the start herd files when herdr is
    // back into a card: the outage would have cost the item its start. Only that write
    // names its start as its cause.
    let outages: Vec<String> = commands
        .iter()
        .filter(|c| start_met_outage(c))
        .map(|c| c.id.clone())
        .collect();
    let own = view.item_log_without(id, &outages)?;
    let mut since = own.made_at.unwrap_or(0);
    let (changed_seq, changed) = own.changed.unwrap_or((0, 0));
    // The dependency that became done last: the seq of the event that did it, and whether
    // that was a merge herd watched.
    let mut last: Option<(i64, bool)> = None;
    for dep in &done_ids {
        let (seq, watched) = match view.item_log(dep)?.state {
            Some(mark) => {
                since = since.max(mark.at);
                let watched =
                    mark.to == ItemState::Done.as_str() && mark.why.as_deref() == Some(PR_MERGED);
                (mark.seq, watched)
            }
            None => (0, false),
        };
        if last.is_none_or(|(at, _)| seq > at) {
            last = Some((seq, watched));
        }
    }
    let led = last.is_some_and(|(seq, watched)| watched && seq > changed_seq);
    Ok(Ok(Ready {
        since,
        changed,
        why,
        led,
        answered: commands.iter().any(answer),
    }))
}

/// `[dispatch]` of the acknowledged policy, when it has the table: herdd files
/// `dispatch.next` only then.
pub(crate) fn on(profile: &ActiveProfile) -> Option<DispatchCfg> {
    if !profile.acked {
        return None;
    }
    profile.policy.as_ref().and_then(|p| p.dispatch)
}

/// The limits of `[dispatch]`; none without the table. They hold the owner's own request
/// as well, which needs no table. A `max_workers` of 0 holds nothing: it only means that herd
/// starts no item by itself, which is `decide()`'s to say.
pub(crate) fn limits(profile: &ActiveProfile) -> DispatchCfg {
    on(profile).unwrap_or_default()
}

/// The workers that count against `[dispatch]`: every worker session that is `starting` or
/// `live` and whose item is neither `done` nor `closed`, whoever started it, and every
/// approved start of a worker that has no session row yet.
#[derive(Clone, Debug, Default)]
pub(crate) struct Load {
    total: u32,
    by_plan: BTreeMap<String, u32>,
}

impl Load {
    /// Reads the load. `own`: the session id of the command being checked, which does not
    /// count against itself.
    pub(crate) fn read(view: &View<'_>, own: Option<&str>) -> herd_store::Result<Load> {
        let mut load = Load::default();
        let mut seen = std::collections::BTreeSet::new();
        let rows = view.sessions(&SessionFilter {
            states: vec![SessionState::Starting, SessionState::Live],
            ..SessionFilter::default()
        })?;
        for s in rows {
            if s.role.as_deref() != Some("worker") {
                continue;
            }
            seen.insert(s.id.clone());
            if own == Some(s.id.as_str()) {
                continue;
            }
            // A worker whose item is finished only waits to be closed.
            let finished = match &s.item_id {
                Some(i) => view
                    .item(i)?
                    .is_some_and(|i| matches!(i.state, ItemState::Done | ItemState::Closed)),
                None => false,
            };
            if !finished {
                load.add(s.plan_id.as_deref());
            }
        }
        let approved = view.commands(&CommandFilter {
            statuses: vec![CommandStatus::Approved],
            ..CommandFilter::default()
        })?;
        for c in approved {
            let start = match CommandKind::parse(&c.kind) {
                Ok(CommandKind::DispatchNext) => true,
                Ok(CommandKind::SessionStart) => c.item_id.is_some(),
                _ => false,
            };
            let counted = c.session_id.as_ref().is_some_and(|s| seen.contains(s));
            if start && !counted && (own.is_none() || c.session_id.as_deref() != own) {
                load.add(c.plan_id.as_deref());
            }
        }
        Ok(load)
    }

    pub(crate) fn add(&mut self, plan: Option<&str>) {
        self.total += 1;
        if let Some(p) = plan {
            *self.by_plan.entry(p.to_string()).or_default() += 1;
        }
    }

    /// The limit one more worker in `plan` would pass, in words; None while there is room.
    pub(crate) fn full(&self, cfg: DispatchCfg, plan: &str) -> Option<String> {
        let total = self.total;
        let in_plan = self.by_plan.get(plan).copied().unwrap_or(0);
        if let Some(max) = DispatchCfg::limit(cfg.max_workers) {
            if total >= max {
                return Some(format!(
                    "{total} workers run or wait to start, and dispatch.max_workers is {max}"
                ));
            }
        }
        if let Some(max) = DispatchCfg::limit(cfg.max_workers_per_plan) {
            if in_plan >= max {
                return Some(format!(
                    "{in_plan} workers of plan {plan} run or wait to start, and \
                     dispatch.max_workers_per_plan is {max}"
                ));
            }
        }
        None
    }
}

fn store_err(e: herd_store::Error) -> Refusal {
    refuse(ErrorCode::Internal, "store", e.to_string(), false)
}

/// The act check of `dispatch.next`. In order: who may send it (herdd and the owner), the
/// item, its readiness, the worker limits, whether herdr is connected, then everything
/// `session.start` checks for a worker of that item (harness and permission mode, repository,
/// worktree, the first prompt).
///
/// Not ready, past a limit and herdr not connected are `precondition` and are not stored: the
/// item may be ready, there may be room, or herdr may be back, a moment later. What the
/// start's check refuses is stored when herdd asks, so the rule sees it and does not ask
/// again every second.
///
/// The herdr check holds for every caller and at every time the check runs: at submit
/// (nothing is stored), at approval (the card stays as it is) and right before herd acts
/// (the command ends `refused`, reason `herdr_down`, which is no answer about the item). A
/// start that is tried while herdr is away can only fail, and a failed start of the item
/// would be final.
pub(crate) fn check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = DispatchNext::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    if !rights::may(CommandKind::DispatchNext, &who(caller, false, false)) {
        return Err(not_allowed(
            "only herd itself, its supervisor and the owner dispatch the next item; a planner \
             starts a worker with herd spawn",
        ));
    }
    let item = view.item(&p.item).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no item {}", p.item),
            false,
        )
    })?;
    let own = prepared.session_id.as_deref();
    let mine = |c: &Command| own.is_some() && c.session_id.as_deref() == own;
    let ready = match readiness(view, &item, &mine).map_err(store_err)? {
        Ok(r) => r,
        Err(n) => return Err(refuse(ErrorCode::Precondition, n.reason, n.message, false)),
    };
    let cfg = limits(profile);
    if cfg != DispatchCfg::default() {
        let load = Load::read(view, own).map_err(store_err)?;
        if let Some(why) = load.full(cfg, &item.plan_id) {
            return Err(refuse(ErrorCode::Precondition, "cap", why, false));
        }
    }
    if prepared.connected_since.is_none() {
        return Err(refuse(
            ErrorCode::Precondition,
            HERDR_DOWN,
            format!(
                "herdr is not connected, so herd cannot start item {} now; nothing was tried",
                item.id
            ),
            false,
        ));
    }
    // The start's own checks. Who may send `dispatch.next` is settled above, and its level is
    // decided for the caller itself: the supervisor's start is checked as herd's own is.
    let start_caller = match caller.actor {
        ActorKind::Supervisor => CheckCaller {
            actor: ActorKind::Herdd,
            ..caller.clone()
        },
        _ => caller.clone(),
    };
    crate::check::submit_check(
        CommandKind::SessionStart,
        &p.as_start().to_map(),
        &start_caller,
        view,
        profile,
        composer,
        prepared,
    )
    .map(|mut facts| {
        // `decide()` caps at `click` what no merge herd watched led to, and what herd
        // already has an answer about.
        facts.bare = ready.bare();
        facts
    })
    .map_err(|mut r| {
        if caller.actor == ActorKind::Herdd && r.code != ErrorCode::Internal {
            r.stored = true;
        }
        r
    })
}

/// The params herdd files for an item: the item, why, and the harness, permission mode and
/// model the item records (`herd item add --harness`), when they are ones a request may name.
fn params_for(item: &Item, why: &str) -> Map<String, Value> {
    let mut base = Map::new();
    base.insert("item".into(), json!(item.id));
    let mut why = why.to_string();
    if why.len() > herd_protocol::kinds::DISPATCH_WHY_MAX {
        let mut end = herd_protocol::kinds::DISPATCH_WHY_MAX;
        while !why.is_char_boundary(end) {
            end -= 1;
        }
        why.truncate(end);
    }
    if !why.chars().any(char::is_control) {
        base.insert("why".into(), json!(why));
    }
    let mut full = base.clone();
    if let Value::Object(extra) = item.extra.to_value() {
        for k in ["harness", "perm", "model"] {
            if let Some(v) = extra.get(k).filter(|v| v.is_string()) {
                full.insert(k.into(), v.clone());
            }
        }
    }
    if DispatchNext::from_map(full.clone()).is_ok() {
        full
    } else {
        base
    }
}

/// Whether the command is a `dispatch.next` from a caller who may send one (herdd, the
/// owner, the supervisor on shift). Only such a command says anything about its item: from
/// anyone else it was refused before herd looked at the item.
fn counts(c: &Command) -> bool {
    c.kind == CommandKind::DispatchNext.as_str()
        && [
            ActorKind::Herdd.as_str(),
            ActorKind::Owner.as_str(),
            ActorKind::Supervisor.as_str(),
        ]
        .contains(&c.actor_kind.as_str())
}

/// Whether the command ended only because herdr was not connected: the check refused it at
/// its moment of acting (`herdr_down`), or it began to run and lost herdr before an
/// `agent.start` of it launched anything (`failed`, reason `herdr_unavailable`: a request
/// never left, or herdr went away before the start's `agent.start` was sent, so no agent
/// was started). Such a command says nothing about its item. It neither [`blocks`] a new
/// filing nor is an [`answer`], so the item is filed again when herdr is back; only the
/// hourly bound of the rule counts it.
fn outage(c: &Command) -> bool {
    let reason = c.reason.as_deref();
    match c.status {
        CommandStatus::Refused => reason == Some(HERDR_DOWN),
        CommandStatus::Failed => reason == Some(HERDR_UNAVAILABLE),
        _ => false,
    }
}

/// Whether the command is an answer about its item that outlives the readiness it was given
/// in: a `dispatch.next` that [`counts`] and that the owner dismissed, that ran (whatever
/// came of the start), or that was refused for good. Not for good are a refusal that was
/// only about the level ([`refused_at_level`]: `off`, or `observe` right before herd acted),
/// one because the item was not ready ([`DISPATCH_NOT_READY`]) and one for something the
/// item lacked ([`DISPATCH_ITEM_FACTS`]). herdd's own withdrawals are no answer, and neither
/// is a command that expired or was only observed.
///
/// A command that met a herdr outage is no answer either ([`outage`]): it was refused
/// because herdr was not connected, or its start failed because herd could not reach herdr.
///
/// Inside its readiness such a command stops herdd from filing another ([`blocks`]). In a
/// later readiness the item gets its one command again, and [`Ready::bare`] keeps herd from
/// running it by itself: anyone who may write an item can begin a new readiness (a
/// dependency on unfinished work that then merges), and that must not turn the owner's no,
/// a failed start or a refusal by the deny list into a start with no click.
fn answer(c: &Command) -> bool {
    if !counts(c) || outage(c) {
        return false;
    }
    let reason = c.reason.as_deref();
    match c.status {
        CommandStatus::Done | CommandStatus::Failed | CommandStatus::Unknown => true,
        CommandStatus::Dismissed => !reason.is_some_and(|r| DISPATCH_NOT_READY.contains(&r)),
        CommandStatus::Refused => !reason.is_some_and(|r| {
            refused_at_level(r).is_some()
                || DISPATCH_NOT_READY.contains(&r)
                || DISPATCH_ITEM_FACTS.contains(&r)
        }),
        _ => false,
    }
}

/// Whether an ended `dispatch.next` of this readiness stops herdd from filing another at
/// `now`: the owner dismissed it, it ran, it was refused for anything but its level (the
/// deny list, the start's own check), or it was already decided at this level or a higher
/// one. One that expired, was only observed or was refused only for its level lets a higher
/// level through: an away window opened for new work, or a level raised in `policy.toml`.
/// A refusal for the level was decided at the level its reason names ([`refused_at_level`]),
/// whatever the command stores: one herd had approved at `auto` and refused right before it
/// acted, because the level had fallen to `observe` or `off`, still stores `auto`.
///
/// Two endings never were an answer and do not block at all. One that a `[dispatch]` limit
/// or pause sent back to wait and that expired there reached neither the owner nor a run.
/// One the start's check refused for something the item lacked ([`DISPATCH_ITEM_FACTS`])
/// blocks only until the item changes (`changed`: [`Ready::changed`]) after the refusal.
fn blocks(c: &Command, now: Level, changed: Ms) -> bool {
    let reason = c.reason.as_deref();
    match c.status {
        CommandStatus::Expired if matches!(reason, Some("cap" | "paused")) => false,
        CommandStatus::Refused if reason.is_some_and(|r| DISPATCH_ITEM_FACTS.contains(&r)) => {
            changed <= c.finished_at.unwrap_or(c.created_at)
        }
        CommandStatus::Refused => reason
            .and_then(refused_at_level)
            .is_none_or(|was| was >= now),
        CommandStatus::Expired | CommandStatus::Observed => {
            match c.level.as_deref().map(Level::parse) {
                Some(Ok(was)) => was >= now,
                _ => true,
            }
        }
        _ => true,
    }
}

/// The herdr connection as the dispatch rule needs it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Herdr {
    /// herdr is connected (`HerdrAccess::connected_since` is some). While it is not, the
    /// rule files nothing: a start could only fail, and a card would expire unseen by an
    /// owner who cannot act on it.
    pub connected: bool,
    /// Another herd acts on this herdr (I14): this one starts nothing.
    pub readonly: bool,
}

/// Whether a waiting `dispatch.next` was to run by itself: it is stored at `auto`. A limit
/// sent it back to wait for room, or pause held it.
///
/// One whose level fell before herd acted is not among them: the decision right before the
/// act ([`crate::check::decide_at_intent`]) sent it back as the card it now is, stored at
/// the level it has now and saying why. That card is left alone here, as any card is, and
/// is filed again only when herd may run it itself once more.
fn waited_to_run(c: &Command) -> bool {
    c.status == CommandStatus::Suggested && c.level.as_deref() == Some(Level::Auto.as_str())
}

/// What herdd's dispatch rule finds in one look at the store.
///
/// For every item that is ready (oldest readiness first), with `prior` its `dispatch.next`
/// commands made since it became ready by a caller who may send one (herdd, the owner):
///
/// - one waits as a card or runs: nothing, except that a card herdd filed which would run by
///   itself now (the level rose, or there is room again) is withdrawn (`superseded`) and
///   filed again;
/// - none was made: file one;
/// - all ended: file again only when none of them [`blocks`] it.
///
/// Nothing is filed without room under `[dispatch]`, and room is counted in two ways. What
/// herd would run itself now needs room among the workers that run or are about to
/// (`run`): a card that waits for the owner is no worker, so it never holds back a start
/// herd may make, its own included. A new card needs room among those workers and the cards
/// that already wait (`shown`), so herd shows no more cards than it could start.
///
/// A card herdd filed that waited to run by itself (stored at `auto`: a limit sent it back,
/// or pause held it) and that `decide()` no longer lets run is taken back the same way
/// (`superseded`) and filed again, as the card it now is. That is what becomes of such
/// commands when `max_workers` is lowered to nothing, and when a window for new work ends.
/// A command that was approved and about to run when its level fell needs none of that: it
/// never runs below `auto` without the owner's click, and went back as a card by itself
/// ([`waited_to_run`]).
///
/// Nothing is filed while herd is paused, while another herd acts on this herdr, or while
/// herdr is not connected ([`Herdr`]). Every waiting `dispatch.next` herdd filed whose item
/// is not ready any more is withdrawn (`not_ready`), connected or not.
///
/// All of that only while the approved `policy.toml` has a `[dispatch]` table ([`on`]).
/// Without it nothing is filed at any level, and every waiting `dispatch.next` herdd filed
/// is withdrawn (`dispatch_off`).
pub(crate) fn due(
    view: &View<'_>,
    profile: &ActiveProfile,
    now: Ms,
    herdr: Herdr,
) -> herd_store::Result<DispatchDue> {
    let mut out = DispatchDue::default();
    let herdd = CheckCaller {
        actor: ActorKind::Herdd,
        session: None,
        role: None,
        owner_web: false,
        rule: None,
    };
    let dispatch = CommandKind::DispatchNext.as_str();
    // The `dispatch.next` commands herdd filed that wait.
    let mut waiting: Vec<Command> = Vec::new();
    for status in [CommandStatus::Suggested, CommandStatus::Approved] {
        let rows = view.commands(&CommandFilter {
            statuses: vec![status],
            ..CommandFilter::default()
        })?;
        waiting.extend(
            rows.into_iter()
                .filter(|c| c.kind == dispatch && c.actor_kind == ActorKind::Herdd.as_str()),
        );
    }
    let Some(cfg) = on(profile) else {
        // Dispatch is not switched on, or was switched off: what herdd filed is taken back.
        out.withdraw
            .extend(waiting.into_iter().map(|c| {
                DispatchWithdraw {
                    command: c.id,
                    reason: "dispatch_off".into(),
                    note:
                        "policy.toml has no [dispatch] table, so herd dispatches nothing by itself"
                            .into(),
                }
            }));
        return Ok(out);
    };
    // The rule looks at every `dispatch.next` itself; for it only another start waits.
    let skip = |c: &Command| c.kind == dispatch;
    let mut ready: Vec<(Ready, Item)> = Vec::new();
    for plan in view.plans()? {
        if plan.state != PlanState::Active || plan.id == herd_store::ADHOC_PLAN {
            continue;
        }
        for id in view.startable(&plan.id)? {
            let Some(item) = view.item(&id)? else {
                continue;
            };
            if let Ok(r) = readiness(view, &item, &skip)? {
                ready.push((r, item));
            }
        }
    }
    ready.sort_by(|a, b| (a.0.since, &a.1.id).cmp(&(b.0.since, &b.1.id)));

    // The cards herdd filed that wait: withdrawn when their item is not ready any more.
    let mut cards: BTreeMap<String, Vec<Command>> = BTreeMap::new();
    for c in waiting {
        match &c.item_id {
            Some(i) if ready.iter().any(|(_, item)| &item.id == i) => {
                cards.entry(i.clone()).or_default().push(c);
            }
            _ => out.withdraw.push(DispatchWithdraw {
                command: c.id.clone(),
                reason: "not_ready".into(),
                note: "the item is not waiting to be started any more".into(),
            }),
        }
    }
    let paused = view.paused().unwrap_or(true);
    if paused || herdr.readonly || !herdr.connected {
        return Ok(out);
    }
    // The workers that run or are about to, and with them the cards that wait for the owner.
    let mut run = Load::read(view, None)?;
    let mut shown = run.clone();
    for (_, item) in &ready {
        let held = cards.get(&item.id).is_some_and(|cs| {
            cs.iter().any(|c| c.status == CommandStatus::Suggested)
                && !cs.iter().any(|c| c.status == CommandStatus::Approved)
        });
        if held {
            shown.add(Some(&item.plan_id));
        }
    }
    for (r, item) in &ready {
        // Only a command from a caller who may send one says anything about the item. From
        // anyone else it was refused before herd looked at the item, and must not use up the
        // item's one command of this readiness.
        let all: Vec<Command> = view
            .commands(&CommandFilter {
                item: Some(item.id.clone()),
                kind: Some(CommandKind::DispatchNext),
                ..CommandFilter::default()
            })?
            .into_iter()
            .filter(counts)
            .collect();
        let prior: Vec<&Command> = all.iter().filter(|c| c.created_at >= r.since).collect();
        let recent = all
            .iter()
            .filter(|c| c.actor_kind == ActorKind::Herdd.as_str() && c.created_at > now - HOUR_MS)
            .count();
        if recent >= MAX_PER_HOUR {
            continue;
        }
        let facts = ActFacts {
            plan: Some(item.plan_id.clone()),
            item: Some(item.id.clone()),
            repo: item.repo.clone(),
            bare: r.bare(),
            ..ActFacts::default()
        };
        let d = crate::check::decide_for(
            CommandKind::DispatchNext,
            &facts,
            &herdd,
            view,
            profile,
            now,
        );
        let level = d.level.unwrap_or(Level::Suggest);
        // Whether herd would run it now without asking.
        let runs = d.as_ == DecidedAs::Approved;
        let open: Vec<&Command> = all.iter().filter(|c| !c.status.is_terminal()).collect();
        if !open.is_empty() {
            // Only a card of herdd's own that would run by itself now is taken back and filed
            // again; the owner's own request, and one that is approved or runs, are left.
            // The card already has its place among the cards; it takes one among the workers.
            let card = open.iter().all(|c| {
                c.status == CommandStatus::Suggested && c.actor_kind == ActorKind::Herdd.as_str()
            });
            if card && runs && run.full(cfg, &item.plan_id).is_none() {
                for c in &open {
                    out.withdraw.push(DispatchWithdraw {
                        command: c.id.clone(),
                        reason: "superseded".into(),
                        note: "herd may start the item itself now, and filed this again".into(),
                    });
                }
                run.add(Some(&item.plan_id));
                out.file.push(params_for(item, &r.why));
            } else if card && !runs && open.iter().any(|c| waited_to_run(c)) {
                // It waited to run by itself and may not any more (`max_workers` is gone,
                // or the level fell): it is filed again as the card it now is, so what it
                // says on the board is true. The new one is stored at `click` or lower and
                // is never taken back here again.
                for c in &open {
                    out.withdraw.push(DispatchWithdraw {
                        command: c.id.clone(),
                        reason: "superseded".into(),
                        note: "herd may not start the item by itself any more, and filed this \
                               again as a card"
                            .into(),
                    });
                }
                out.file.push(params_for(item, &r.why));
            }
            continue;
        }
        let counted: Vec<&&Command> = prior
            .iter()
            .filter(|c| {
                let not_ready =
                    matches!(c.status, CommandStatus::Dismissed | CommandStatus::Refused)
                        && c.reason
                            .as_deref()
                            .is_some_and(|why| DISPATCH_NOT_READY.contains(&why));
                !not_ready && !outage(c)
            })
            .collect();
        if counted.iter().any(|c| blocks(c, level, r.changed)) {
            continue;
        }
        let room = if runs { &run } else { &shown };
        if room.full(cfg, &item.plan_id).is_some() {
            continue;
        }
        if runs {
            run.add(Some(&item.plan_id));
        }
        shown.add(Some(&item.plan_id));
        out.file.push(params_for(item, &r.why));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    use herd_profile::files::PolicyToml;
    use herd_protocol::{EventKind, Role};
    use herd_store::model::{
        Decided, EventDraft, ImportedItem, ItemPatch, NewCommand, NewItem, NewPlan, NewSession,
        Origin, Outcome, Redecision, SessionEnd, Subject, TransitionData,
    };
    use herd_store::{Intent, IntentCheck, OpenOptions, Store};

    use super::*;

    const HOUR: Ms = 3_600_000;

    struct TestClock(AtomicI64);

    impl herd_store::inject::Clock for TestClock {
        fn now_ms(&self) -> Ms {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct Fx {
        store: Store,
        clock: Arc<TestClock>,
        profile: ActiveProfile,
        n: u32,
        /// Who files the next [`Fx::command`]; herdd again after it.
        origin: Origin,
        /// Whether herdr is connected, as [`Fx::due`] tells the rule.
        connected: bool,
        _dir: tempfile::TempDir,
    }

    /// More workers than any test here starts: with it herd may start items by itself, and
    /// nothing waits for room.
    const ROOMY: u32 = 64;

    /// A store that is not paused, with the active plan `demo`, and an acknowledged profile
    /// whose policy is the compiled one plus `[dispatch] max_workers = 64`: dispatch is on,
    /// herd may start an item by itself once the level says so, and there is room for every
    /// worker a test starts. herdr is connected.
    async fn fx() -> Fx {
        let dir = herd_testkit::test_dir();
        let clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        let (store, _) = Store::open(
            OpenOptions::new(dir.path().join("herd.db"), "7f3a9c21", "example")
                .clock(clock.clone()),
        )
        .expect("store");
        store
            .write(Origin::owner(), |tx| {
                tx.set_pause(false, None)?;
                tx.create_plan(
                    NewPlan::new("demo", "Demo"),
                    EventDraft::new(EventKind::PlanRegistered),
                )?;
                Ok::<_, herd_store::Error>(())
            })
            .await
            .unwrap();
        let mut profile = ActiveProfile::defaults("example");
        profile.acked = true;
        profile.policy = Some(PolicyToml {
            dispatch: Some(DispatchCfg {
                max_workers: ROOMY,
                max_workers_per_plan: 0,
            }),
            ..PolicyToml::default()
        });
        Fx {
            store,
            clock,
            profile,
            n: 0,
            origin: Origin::herdd(),
            connected: true,
            _dir: dir,
        }
    }

    impl Fx {
        fn tick(&self) -> Ms {
            self.clock.0.fetch_add(1000, Ordering::SeqCst) + 1000
        }

        async fn item(&self, key: &str, rule: DoneRule, deps: &[&str]) {
            self.tick();
            let mut new = NewItem::new("demo", key, rule);
            new.depends_on = deps.iter().map(|d| format!("demo/{d}")).collect();
            self.store
                .write(Origin::herdd(), move |tx| tx.create_item(new).map(drop))
                .await
                .unwrap();
        }

        /// The item becomes `done` as herdd's forge watcher makes it when it watched the
        /// item's pull request merge.
        async fn done(&self, key: &str) {
            self.done_as(key, PR_MERGED).await;
        }

        /// The item becomes `done` with the `why` given.
        async fn done_as(&self, key: &str, why: &'static str) {
            self.tick();
            let id = format!("demo/{key}");
            self.store
                .write(Origin::herdd(), move |tx| {
                    tx.transition_item(&id, ItemState::Done, why, TransitionData::default())
                        .map(drop)
                })
                .await
                .unwrap();
        }

        /// A worker session of the item, `starting`. Its id.
        async fn worker(&self, key: &str) -> String {
            self.tick();
            let item = format!("demo/{key}");
            self.store
                .write(Origin::herdd(), move |tx| {
                    let mut new = NewSession::new("claude", Some(Role::Worker));
                    new.plan_id = Some("demo".into());
                    new.item_id = Some(item);
                    tx.create_session(new).map(|s| s.id)
                })
                .await
                .unwrap()
        }

        /// Stores a command for the item as herdd's submit would, at `level`. Its id.
        async fn command(
            &mut self,
            key: &str,
            kind: CommandKind,
            decided: Decided,
            level: Option<Level>,
            reason: Option<&str>,
        ) -> String {
            self.command_with(key, kind, decided, level, reason, json!({}))
                .await
        }

        /// As [`Fx::command`], with `more` among the params.
        async fn command_with(
            &mut self,
            key: &str,
            kind: CommandKind,
            decided: Decided,
            level: Option<Level>,
            reason: Option<&str>,
            more: Value,
        ) -> String {
            self.tick();
            self.n += 1;
            let id = format!("c_dispatchtest{:08}", self.n);
            let mut params = json!({"item": format!("demo/{key}")});
            if let (Some(params), Value::Object(more)) = (params.as_object_mut(), more) {
                params.extend(more);
            }
            let mut new = NewCommand::new(id.clone(), kind, decided)
                .params(params)
                .subject(Subject {
                    plan: Some("demo".into()),
                    item: Some(format!("demo/{key}")),
                    session: None,
                })
                .expires_at(self.clock.now() + 8 * HOUR);
            new.level = level;
            new.reason = reason.map(str::to_string);
            let origin = std::mem::replace(&mut self.origin, Origin::herdd());
            self.store
                .write(origin, move |tx| tx.submit_command(new).map(drop))
                .await
                .unwrap();
            id
        }

        /// Records a branch on the item, as a start does that renders one for the worktree
        /// it makes: `cause` is that start's command. With None, as anyone else sets it.
        async fn branch(&self, key: &str, name: &str, cause: Option<&str>) {
            self.tick();
            let (id, name) = (format!("demo/{key}"), name.to_string());
            let origin = match cause {
                Some(c) => Origin::herdd().caused_by(c),
                None => Origin::herdd(),
            };
            self.store
                .write(origin, move |tx| {
                    let patch = ItemPatch {
                        branch: Some(Some(name)),
                        ..ItemPatch::default()
                    };
                    tx.set_item(&id, patch).map(drop)
                })
                .await
                .unwrap();
        }

        /// A start of the item herd approved by itself that ran and failed with `reason`
        /// after the `steps` given. Its id.
        async fn start_failed(
            &mut self,
            key: &str,
            kind: CommandKind,
            more: Value,
            reason: &str,
            steps: &[&str],
        ) -> String {
            let id = self
                .command_with(key, kind, Decided::Approved, Some(Level::Auto), None, more)
                .await;
            self.tick();
            self.ran(
                &id,
                Outcome::Failed {
                    reason: reason.into(),
                    result: Some(json!({ "steps": steps })),
                },
            )
            .await;
            id
        }

        /// An item of `demo` with `extra` as the plan source leaves it for a note's
        /// `depends_on` that made no edge.
        async fn item_with(&self, key: &str, extra: Value) {
            self.tick();
            let mut new = NewItem::new("demo", key, DoneRule::Manual);
            if let Value::Object(m) = extra {
                new.extra = m;
            }
            self.store
                .write(Origin::herdd(), move |tx| tx.create_item(new).map(drop))
                .await
                .unwrap();
        }

        async fn due(&self) -> DispatchDue {
            let (profile, now) = (self.profile.clone(), self.clock.now());
            let herdr = Herdr {
                connected: self.connected,
                readonly: false,
            };
            self.store
                .read(move |v| due(v, &profile, now, herdr))
                .await
                .unwrap()
        }

        /// The items `due` would file for, in order.
        async fn files(&self) -> Vec<String> {
            self.due()
                .await
                .file
                .iter()
                .map(|p| p["item"].as_str().unwrap().to_string())
                .collect()
        }

        fn level(&mut self, level: Level) {
            let p = self.profile.policy.as_mut().unwrap();
            p.levels.insert(CommandKind::DispatchNext, level);
        }

        /// `[dispatch]` of the policy. `max_workers` 0: herd starts nothing by itself, and
        /// the key holds nothing; `max_workers_per_plan` 0: no limit in one plan.
        fn limits(&mut self, max_workers: u32, max_workers_per_plan: u32) {
            let p = self.profile.policy.as_mut().unwrap();
            p.dispatch = Some(DispatchCfg {
                max_workers,
                max_workers_per_plan,
            });
        }

        /// The policy without a `[dispatch]` table.
        fn table_off(&mut self) {
            self.profile.policy.as_mut().unwrap().dispatch = None;
        }

        /// An item as an import or a plan note brings it: in `state`, with the times the
        /// caller gives. `at` is the row's `created_at` and `updated_at`.
        async fn imported(&self, key: &str, state: ItemState, at: Ms, deps: &[&str]) {
            self.tick();
            let mut new = NewItem::new("demo", key, DoneRule::PrMerged);
            new.depends_on = deps.iter().map(|d| format!("demo/{d}")).collect();
            let mut imported = ImportedItem::new(new, state);
            imported.created_at = Some(at);
            imported.updated_at = Some(at);
            self.store
                .write(Origin::local(herd_protocol::Channel::Socket), move |tx| {
                    tx.import_item(imported).map(drop)
                })
                .await
                .unwrap();
        }

        /// When the item became ready, as [`readiness`] says.
        async fn since(&self, key: &str) -> Ms {
            let id = format!("demo/{key}");
            self.store
                .read(move |v| {
                    let item = v.item(&id)?.expect("item");
                    Ok::<_, herd_store::Error>(
                        readiness(v, &item, &|_| false)?
                            .map(|r| r.since)
                            .unwrap_or(-1),
                    )
                })
                .await
                .unwrap()
        }

        /// Items that a watched merge leads to: each depends on `root`, a new item that
        /// is done once they are all made. Only such items may herd start itself.
        async fn led(&self, root: &str, keys: &[&str]) {
            self.item(root, DoneRule::Manual, &[]).await;
            for key in keys {
                self.item(key, DoneRule::Manual, &[root]).await;
            }
            self.done(root).await;
        }

        /// Whether a merge herd watched led to the item's readiness.
        async fn is_led(&self, key: &str) -> bool {
            let id = format!("demo/{key}");
            self.store
                .read(move |v| {
                    let item = v.item(&id)?.expect("item");
                    Ok::<_, herd_store::Error>(
                        readiness(v, &item, &|_| false)?.is_ok_and(|r| r.led),
                    )
                })
                .await
                .unwrap()
        }

        /// Whether herd may start the item by itself once its level allows: a watched merge
        /// led to it, and herd has no answer about it yet.
        async fn may_start(&self, key: &str) -> bool {
            let id = format!("demo/{key}");
            self.store
                .read(move |v| {
                    let item = v.item(&id)?.expect("item");
                    Ok::<_, herd_store::Error>(
                        readiness(v, &item, &|_| false)?.is_ok_and(|r| !r.bare()),
                    )
                })
                .await
                .unwrap()
        }

        /// Ends a command that runs with `outcome`.
        async fn ran(&self, id: &str, outcome: Outcome) {
            let run = match self
                .store
                .record_intent(id.to_string(), |_, _| Ok(IntentCheck::Go))
                .await
                .unwrap()
            {
                Intent::Started(run) => run,
                other => panic!("{id} did not start: {other:?}"),
            };
            self.store.finish(run, outcome).await.unwrap();
        }

        /// Why the item may not be dispatched now: the reason and the message. None when it
        /// is ready.
        async fn waits(&self, key: &str) -> Option<(&'static str, String)> {
            let id = format!("demo/{key}");
            self.store
                .read(move |v| {
                    let item = v.item(&id)?.expect("item");
                    Ok::<_, herd_store::Error>(
                        readiness(v, &item, &|_| false)?
                            .err()
                            .map(|n| (n.reason, n.message)),
                    )
                })
                .await
                .unwrap()
        }
    }

    /// The items `due` files for, and the commands it withdraws with their reasons.
    fn found(due: &DispatchDue) -> (Vec<&str>, Vec<(&str, &str)>) {
        (
            due.file
                .iter()
                .map(|p| p["item"].as_str().unwrap())
                .collect(),
            due.withdraw
                .iter()
                .map(|w| (w.command.as_str(), w.reason.as_str()))
                .collect(),
        )
    }

    impl TestClock {
        fn now(&self) -> Ms {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn the_reason_names_what_the_item_waited_for() {
        let f = fx().await;
        f.item("a", DoneRule::PrMerged, &[]).await;
        f.item("c", DoneRule::Manual, &[]).await;
        f.item("b", DoneRule::Manual, &["a"]).await;
        f.item("d", DoneRule::Manual, &["c"]).await;
        f.item("e", DoneRule::Manual, &["a", "c"]).await;
        f.item("g", DoneRule::Manual, &["b"]).await;
        // Nothing is done: only the two that wait for nothing are ready.
        assert_eq!(f.files().await, ["demo/a", "demo/c"]);
        f.done("a").await;
        f.done("c").await;
        let due = f.due().await;
        let why: Vec<(&str, &str)> = due
            .file
            .iter()
            .map(|p| (p["item"].as_str().unwrap(), p["why"].as_str().unwrap()))
            .collect();
        // Oldest readiness first: `b` since `a` ended, then `d` and `e` since `c` did.
        assert_eq!(
            why,
            [
                ("demo/b", "a merged; b can start"),
                ("demo/d", "c is done; d can start"),
                ("demo/e", "a and c are done; e can start"),
            ]
        );
        assert!(due.withdraw.is_empty());
        assert_eq!(names(&["a".into(), "b".into(), "c".into()]), "a, b and c");
        assert_eq!(
            names(&["a".into(), "b".into(), "c".into(), "d".into()]),
            "a, b and 2 more"
        );
    }

    #[tokio::test]
    async fn the_item_records_the_harness_the_dispatch_asks_for() {
        let f = fx().await;
        f.tick();
        f.store
            .write(Origin::herdd(), |tx| {
                let mut ok = NewItem::new("demo", "a", DoneRule::Manual);
                ok.extra.insert("harness".into(), json!("codex"));
                ok.extra.insert("perm".into(), json!("unattended"));
                ok.extra.insert("model".into(), json!("gpt-5.6-luna"));
                tx.create_item(ok)?;
                // A value no request may carry is left out, and the item is still filed.
                let mut odd = NewItem::new("demo", "b", DoneRule::Manual);
                odd.extra.insert("perm".into(), json!("whatever"));
                tx.create_item(odd).map(drop)
            })
            .await
            .unwrap();
        let due = f.due().await;
        assert_eq!(
            Value::Object(due.file[0].clone()),
            json!({"item": "demo/a", "why": "a waits for nothing; it can start",
                   "harness": "codex", "perm": "unattended", "model": "gpt-5.6-luna"})
        );
        assert_eq!(
            Value::Object(due.file[1].clone()),
            json!({"item": "demo/b", "why": "b waits for nothing; it can start"})
        );
    }

    #[tokio::test]
    async fn one_command_for_each_time_an_item_becomes_ready() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c", "d", "e"]).await;
        let k = CommandKind::DispatchNext;
        let suggest = Some(Level::Suggest);
        // A card that waits, one the owner dismissed, one that expired, one that ran and
        // failed, one the start's own check refused: none is filed again at this level.
        f.command("a", k, Decided::Suggested, suggest, None).await;
        let dismissed = f.command("b", k, Decided::Suggested, suggest, None).await;
        f.command("c", k, Decided::Suggested, suggest, None).await;
        f.command("d", k, Decided::Refused, None, Some("worktree_exists"))
            .await;
        f.command("e", k, Decided::Observed, Some(Level::Observe), None)
            .await;
        f.store
            .write(Origin::owner(), move |tx| {
                tx.dismiss_command(&dismissed).map(drop)
            })
            .await
            .unwrap();
        f.level(Level::Observe);
        assert!(f.files().await.is_empty());
        // The cards of `a` and `c` expire unanswered. Still nothing for them at `suggest`,
        // but `e`, only observed so far, gets its card once the level is `suggest`.
        f.clock.0.fetch_add(9 * HOUR, Ordering::SeqCst);
        f.store
            .write(Origin::herdd(), |tx| tx.expire_commands().map(drop))
            .await
            .unwrap();
        assert!(f.files().await.is_empty());
        f.level(Level::Suggest);
        assert_eq!(f.files().await, ["demo/e"]);
        // herd may start items itself now. What waited unanswered is filed again; what the
        // owner dismissed and what was refused for another reason than its level are not.
        f.level(Level::Auto);
        assert_eq!(f.files().await, ["demo/a", "demo/c", "demo/e"]);
        // A level that goes down again files nothing.
        f.level(Level::Suggest);
        f.command(
            "c",
            k,
            Decided::Refused,
            Some(Level::Auto),
            Some("deny_list"),
        )
        .await;
        assert_eq!(f.files().await, ["demo/e"]);
    }

    #[tokio::test]
    async fn a_card_herd_may_run_now_is_taken_back_and_one_not_ready_is_withdrawn() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c"]).await;
        let k = CommandKind::DispatchNext;
        let a = f
            .command("a", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        let b = f
            .command("b", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        // Someone else's start of `b` waits, and `c` has a worker: neither is dispatched.
        f.command(
            "b",
            CommandKind::SessionStart,
            Decided::Suggested,
            Some(Level::Click),
            None,
        )
        .await;
        let w = f.worker("c").await;
        let due = f.due().await;
        assert!(due.file.is_empty(), "{due:?}");
        assert_eq!(due.withdraw.len(), 1, "{due:?}");
        assert_eq!(
            (
                due.withdraw[0].command.as_str(),
                due.withdraw[0].reason.as_str()
            ),
            (b.as_str(), "not_ready")
        );
        // The level rises: the card of `a` is replaced by a command that runs.
        f.level(Level::Auto);
        let due = f.due().await;
        assert_eq!(
            due.withdraw
                .iter()
                .map(|w| (w.command.as_str(), w.reason.as_str()))
                .collect::<Vec<_>>(),
            [(b.as_str(), "not_ready"), (a.as_str(), "superseded")]
        );
        assert_eq!(due.file.len(), 1);
        assert_eq!(due.file[0]["item"], "demo/a");
        // The worker of `c` ends without its item starting: `c` is ready again.
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.end_session(&w, SessionEnd::Exited, "start failed")
                    .map(drop)
            })
            .await
            .unwrap();
        let files = f.files().await;
        assert!(files.contains(&"demo/c".to_string()), "{files:?}");
        // Paused, or with another herd acting on this herdr, nothing is filed.
        f.store
            .write(Origin::owner(), |tx| tx.set_pause(true, None).map(drop))
            .await
            .unwrap();
        assert!(f.files().await.is_empty());
        f.store
            .write(Origin::owner(), |tx| tx.set_pause(false, None).map(drop))
            .await
            .unwrap();
        let (profile, now) = (f.profile.clone(), f.clock.now());
        let herdr = Herdr {
            connected: true,
            readonly: true,
        };
        let readonly = f
            .store
            .read(move |v| super::due(v, &profile, now, herdr))
            .await
            .unwrap();
        assert!(readonly.file.is_empty());
    }

    #[tokio::test]
    async fn the_limits_count_running_workers_and_waiting_cards() {
        let mut f = fx().await;
        f.store
            .write(Origin::herdd(), |tx| {
                tx.create_plan(
                    NewPlan::new("other", "Other"),
                    EventDraft::new(EventKind::PlanRegistered),
                )
                .map(drop)
            })
            .await
            .unwrap();
        for key in ["a", "b", "c", "d"] {
            f.item(key, DoneRule::Manual, &[]).await;
        }
        f.tick();
        f.store
            .write(Origin::herdd(), |tx| {
                tx.create_item(NewItem::new("other", "x", DoneRule::Manual))
                    .map(drop)
            })
            .await
            .unwrap();
        // Room for all: everything ready is filed. Without `max_workers` nothing holds a
        // card back either.
        assert_eq!(f.files().await.len(), 5);
        f.limits(0, 0);
        assert_eq!(f.files().await.len(), 5);
        // Two workers in one plan, three overall.
        f.limits(3, 2);
        assert_eq!(f.files().await, ["demo/a", "demo/b", "other/x"]);
        // A running worker takes room, and so does a card that waits for the owner.
        f.worker("a").await;
        f.command(
            "b",
            CommandKind::DispatchNext,
            Decided::Suggested,
            Some(Level::Suggest),
            None,
        )
        .await;
        assert_eq!(f.files().await, ["other/x"]);
        // A worker whose item is done only waits to be closed.
        f.done("a").await;
        assert_eq!(f.files().await, ["demo/c", "other/x"]);
        // An unacknowledged profile has no limits (and herdd files nothing for it at all).
        let load = f.store.read(|v| Load::read(v, None)).await.unwrap();
        assert!(load.full(limits(&f.profile), "demo").is_none());
        f.profile.acked = false;
        assert_eq!(limits(&f.profile), DispatchCfg::default());
    }

    /// The mistake this catches: cards that wait for the owner holding the places under a
    /// limit against each other. With more cards than a limit allows and no worker running,
    /// every card saw the limit reached by the others, so a level that rose to `auto`
    /// started none of them until they expired.
    #[tokio::test]
    async fn cards_that_wait_do_not_hold_back_what_herd_may_start() {
        let mut f = fx().await;
        let k = CommandKind::DispatchNext;
        let mut cards = Vec::new();
        f.led("r", &["a", "b", "c"]).await;
        for key in ["a", "b", "c"] {
            cards.push(
                f.command(key, k, Decided::Suggested, Some(Level::Suggest), None)
                    .await,
            );
        }
        let (a, b, c) = (cards[0].as_str(), cards[1].as_str(), cards[2].as_str());
        // The cards piled up while there was no limit. Now there is one. At `suggest` they
        // stay as they are.
        f.limits(2, 0);
        assert_eq!(f.due().await, DispatchDue::default());
        // herd may start items now, and nothing runs: the two oldest cards are taken back
        // and filed again, and the third waits for room.
        f.level(Level::Auto);
        let due = f.due().await;
        assert_eq!(
            found(&due),
            (
                vec!["demo/a", "demo/b"],
                vec![(a, "superseded"), (b, "superseded")]
            )
        );
        // A worker that runs takes one of the two places.
        f.item("w", DoneRule::Manual, &[]).await;
        f.worker("w").await;
        let due = f.due().await;
        assert_eq!(found(&due), (vec!["demo/a"], vec![(a, "superseded")]));
        // The limit of one plan holds the same way.
        f.limits(ROOMY, 3);
        let due = f.due().await;
        assert_eq!(
            found(&due),
            (
                vec!["demo/a", "demo/b"],
                vec![(a, "superseded"), (b, "superseded")]
            )
        );
        // The limit of one plan alone lets herd start nothing by itself: the cards stay.
        f.limits(0, 3);
        assert_eq!(f.due().await, DispatchDue::default());
        // An item with no card yet comes after the cards, oldest readiness first, and is
        // filed while there is room to run it.
        f.led("r2", &["d"]).await;
        f.limits(4, 0);
        let due = f.due().await;
        assert_eq!(found(&due).0, ["demo/a", "demo/b", "demo/c"]);
        f.limits(5, 0);
        let due = f.due().await;
        assert_eq!(found(&due).0, ["demo/a", "demo/b", "demo/c", "demo/d"]);
        assert_eq!(
            found(&due).1,
            [(a, "superseded"), (b, "superseded"), (c, "superseded")]
        );
        // Below `auto` a card still takes room among the cards: herd shows no more of them
        // than it could start.
        f.level(Level::Suggest);
        f.limits(4, 0);
        assert_eq!(f.due().await, DispatchDue::default());
        f.limits(5, 0);
        assert_eq!(found(&f.due().await), (vec!["demo/d"], vec![]));
    }

    /// The mistake this catches: reading only the edges. A key in a note's `depends_on` that
    /// no item has yet makes no edge (the plan source keeps it in `extra.depends_on_pending`),
    /// and neither does a dependency written in words (`extra.depends_on_text`). Read as
    /// "waits for nothing", herd would start the item before what it depends on exists.
    #[tokio::test]
    async fn a_dependency_herd_cannot_see_done_keeps_the_item_waiting() {
        let f = fx().await;
        f.item_with("b", json!({"depends_on_pending": ["z", "other/y"]}))
            .await;
        f.item_with(
            "c",
            json!({"depends_on_text": "after the schema PR merges"}),
        )
        .await;
        // `none`, however it is written, and an empty value are no dependency.
        f.item_with("d", json!({"depends_on_text": " None "})).await;
        f.item_with("e", json!({"depends_on_text": ""})).await;
        // A key herd made no edge for, because the edge would close a cycle.
        f.item_with("g", json!({"depends_on_refused": ["d"]})).await;
        assert_eq!(f.files().await, ["demo/d", "demo/e"]);
        assert_eq!(
            f.waits("g").await,
            Some((
                "deps",
                "the note of item demo/g depends on d, which herd did not keep (it would \
                 close a cycle); start it with herd spawn"
                    .into()
            ))
        );
        assert_eq!(
            f.waits("b").await,
            Some((
                "deps",
                "item demo/b waits for z and other/y: no item has that key yet".into()
            ))
        );
        let (reason, message) = f.waits("c").await.expect("c waits");
        assert_eq!(reason, "deps");
        assert_eq!(
            message,
            "the note of item demo/c gives depends_on in words, which herd does not read; \
             start it with herd spawn"
        );
        assert_eq!(f.waits("d").await, None);
        // The note's text never reaches the reason: it is not herd's to repeat.
        assert!(!message.contains("schema"));
        // The key gets its item: the plan source makes the edge and drops the pending key,
        // and `b` waits for `z` as for any dependency.
        f.item("z", DoneRule::Manual, &[]).await;
        f.store
            .write(Origin::herdd(), |tx| {
                tx.add_dep("demo/b", "demo/z", Some("note"))?;
                let mut patch = herd_store::model::ItemPatch::default();
                patch
                    .extra
                    .insert("depends_on_pending".into(), json!(["other/y"]));
                tx.set_item("demo/b", patch).map(drop)
            })
            .await
            .unwrap();
        assert_eq!(f.files().await, ["demo/d", "demo/e", "demo/z"]);
        f.done("z").await;
        // One key still has no item.
        assert_eq!(
            f.waits("b").await.map(|w| w.1),
            Some("item demo/b waits for other/y: no item has that key yet".into())
        );
        f.store
            .write(Origin::herdd(), |tx| {
                let mut patch = herd_store::model::ItemPatch::default();
                patch.extra.insert("depends_on_pending".into(), Value::Null);
                tx.set_item("demo/b", patch).map(drop)
            })
            .await
            .unwrap();
        let due = f.due().await;
        let b = due
            .file
            .iter()
            .find(|p| p["item"] == "demo/b")
            .unwrap_or_else(|| panic!("{due:?}"));
        assert_eq!(b["why"], "z is done; b can start");
    }

    /// An issue handed to herd with no acceptance criteria is a card for the owner, not
    /// work (data.md section 10c): herd files no `dispatch.next` for it, and says why, until
    /// the intake sees the issue filled in and takes the mark off.
    #[tokio::test]
    async fn a_thin_issue_is_not_dispatched_until_it_is_filled_in() {
        let f = fx().await;
        f.item_with("a", json!({"intake_thin": true})).await;
        f.item_with("b", json!({"intake_ref": "example-org/app#2"}))
            .await;
        assert_eq!(f.files().await, ["demo/b"]);
        let (reason, message) = f.waits("a").await.expect("a waits");
        assert_eq!(reason, "thin");
        assert!(message.contains("herd spawn"), "{message}");
        assert!(DISPATCH_NOT_READY.contains(&"thin"));
        f.store
            .write(Origin::herdd(), |tx| {
                let mut patch = herd_store::model::ItemPatch::default();
                patch.extra.insert("intake_thin".into(), Value::Null);
                tx.set_item("demo/a", patch).map(drop)
            })
            .await
            .unwrap();
        assert_eq!(f.files().await, ["demo/a", "demo/b"]);
    }

    /// The mistake this catches: counting every `dispatch.next` that names the item. One
    /// from a caller who may not send it is refused before herd looks at the item, so it
    /// says nothing about the item. Counted, a single request on the socket stopped herd
    /// from dispatching that item for the whole readiness, with no notice.
    #[tokio::test]
    async fn a_dispatch_from_a_caller_who_may_not_send_one_does_not_count() {
        let mut f = fx().await;
        f.item("a", DoneRule::Manual, &[]).await;
        f.item("b", DoneRule::Manual, &[]).await;
        let k = CommandKind::DispatchNext;
        // More of them than herd files for one item in an hour.
        for _ in 0..=MAX_PER_HOUR {
            f.origin = Origin::local(herd_protocol::Channel::Socket);
            f.command("a", k, Decided::Refused, None, Some("not_allowed"))
                .await;
        }
        // The owner's own request counts as herd's does: `b` was refused for its repository.
        f.origin = Origin::owner();
        f.command("b", k, Decided::Refused, None, Some("deny_list"))
            .await;
        assert_eq!(f.files().await, ["demo/a"]);
    }

    /// An archived plan dispatches nothing, and a card filed before it was archived is
    /// withdrawn.
    #[tokio::test]
    async fn an_archived_plan_dispatches_nothing() {
        let mut f = fx().await;
        f.item("a", DoneRule::Manual, &[]).await;
        let card = f
            .command(
                "a",
                CommandKind::DispatchNext,
                Decided::Suggested,
                Some(Level::Suggest),
                None,
            )
            .await;
        assert_eq!(f.waits("a").await, None);
        f.store
            .write(Origin::owner(), |tx| {
                let patch = herd_store::model::PlanPatch {
                    state: Some(PlanState::Archived),
                    ..Default::default()
                };
                tx.update_plan("demo", patch, EventDraft::new(EventKind::PlanRegistered))
                    .map(drop)
            })
            .await
            .unwrap();
        assert_eq!(
            f.waits("a").await,
            Some(("plan_archived", "plan demo is not active".into()))
        );
        assert_eq!(
            found(&f.due().await),
            (vec![], vec![(card.as_str(), "not_ready")])
        );
    }

    /// The mistake this catches: filing by default. Installed over a herd whose profile never
    /// asked for dispatch, the rule filed a card for every ready item on its first look.
    /// Without `[dispatch]` in the approved policy it files nothing, at any level, and what
    /// herdd filed while the table was there is withdrawn.
    #[tokio::test]
    async fn without_the_dispatch_table_nothing_is_filed_and_what_waits_is_withdrawn() {
        let mut f = fx().await;
        f.led("r", &["a", "b"]).await;
        f.item("c", DoneRule::Manual, &[]).await;
        f.item("d", DoneRule::Manual, &[]).await;
        let k = CommandKind::DispatchNext;
        let card = f
            .command("a", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        let approved = f
            .command("b", k, Decided::Approved, Some(Level::Click), None)
            .await;
        // The owner's own request is not herdd's to take back.
        f.origin = Origin::owner();
        f.command(
            "c",
            k,
            Decided::Suggested,
            Some(Level::Auto),
            Some("paused"),
        )
        .await;
        // With the table: `d` has no command yet and gets one.
        assert_eq!(found(&f.due().await), (vec!["demo/d"], vec![]));
        f.table_off();
        for level in [Level::Suggest, Level::Click, Level::Auto] {
            f.level(level);
            assert_eq!(
                found(&f.due().await),
                (
                    vec![],
                    vec![
                        (card.as_str(), "dispatch_off"),
                        (approved.as_str(), "dispatch_off")
                    ]
                ),
                "{level}"
            );
        }
        assert_eq!(on(&f.profile), None);
        // The owner's own request needs no table, and without one no limit holds it.
        assert_eq!(limits(&f.profile), DispatchCfg::default());
        // A table in a profile that is not acknowledged switches nothing on.
        f.limits(0, 0);
        f.level(Level::Suggest);
        assert_eq!(found(&f.due().await), (vec!["demo/d"], vec![]));
        f.profile.acked = false;
        assert_eq!(on(&f.profile), None);
        assert!(f.files().await.is_empty());
    }

    /// The mistake this catches: at `auto`, starting an item because it is ready, however
    /// it became ready. An item that waits for nothing is ready the moment a shell, a
    /// planner or a note in the plan folder makes it, and so is one whose dependency someone
    /// takes away. Each was a start without the click those callers' own `session.start`
    /// needs. Only an item whose last dependency became done, in a merge herd watched, after
    /// the item and its dependencies last changed is one herd may start itself.
    #[tokio::test]
    async fn only_a_finished_dependency_leads_to_a_start_herd_makes_itself() {
        let mut f = fx().await;
        for key in ["a", "q", "r"] {
            f.item(key, DoneRule::Manual, &[]).await;
        }
        f.item("b", DoneRule::Manual, &["r"]).await;
        f.item("c", DoneRule::Manual, &["r", "q"]).await;
        f.item("d", DoneRule::Manual, &["r"]).await;
        f.done("r").await;
        // Made after `r` was done, and depending on it.
        f.item("e", DoneRule::Manual, &["r"]).await;
        // Someone takes away the dependency `c` still waited for, and changes `d`.
        f.tick();
        f.store
            .write(Origin::local(herd_protocol::Channel::Socket), |tx| {
                tx.remove_dep("demo/c", "demo/q")?;
                let mut patch = ItemPatch::default();
                patch.extra.insert("perm".into(), json!("unattended"));
                tx.set_item("demo/d", patch).map(drop)
            })
            .await
            .unwrap();
        for key in ["a", "b", "c", "d", "e"] {
            assert_eq!(f.waits(key).await, None, "{key} is ready");
            assert_eq!(f.is_led(key).await, key == "b", "{key}");
        }
        // Cards wait for `a` and `b`, and then herd may start items itself: only the card
        // of `b` is taken back to be filed again and run. The others stay cards.
        let k = CommandKind::DispatchNext;
        f.command("a", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        let b = f
            .command("b", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        f.level(Level::Auto);
        let due = f.due().await;
        assert_eq!(found(&due).1, [(b.as_str(), "superseded")]);
        assert!(!found(&due).0.contains(&"demo/a"), "{due:?}");
        // What `decide()` is asked says which is which.
        let (profile, now) = (f.profile.clone(), f.clock.now());
        let levels = f
            .store
            .read(move |v| {
                let herdd = CheckCaller {
                    actor: ActorKind::Herdd,
                    session: None,
                    role: None,
                    owner_web: false,
                    rule: None,
                };
                let mut out = Vec::new();
                for (key, bare) in [("a", true), ("b", false)] {
                    let facts = ActFacts {
                        plan: Some("demo".into()),
                        item: Some(format!("demo/{key}")),
                        bare,
                        ..ActFacts::default()
                    };
                    let d = crate::check::decide_for(
                        CommandKind::DispatchNext,
                        &facts,
                        &herdd,
                        v,
                        &profile,
                        now,
                    );
                    out.push((d.as_, d.level));
                }
                Ok::<_, herd_store::Error>(out)
            })
            .await
            .unwrap();
        assert_eq!(
            levels,
            [
                (DecidedAs::Suggested, Some(Level::Click)),
                (DecidedAs::Approved, Some(Level::Auto))
            ]
        );
    }

    /// The mistake this catches: reading when things happened from the rows of the items.
    /// An import and a plan note write an item's times themselves, and an item is `done` in
    /// more ways than a merge. So a dependency "done" in 2099, an item "made" in 1970 that
    /// depends on last week's merge, and an item recorded on a pull request that had merged
    /// long before each looked like a merge that had just led to the next item, and herd
    /// started it without a click. Only herd's own log says what led to what: the last
    /// dependency to become done did so in a merge herd watched, after the item last changed.
    #[tokio::test]
    async fn only_a_merge_herd_watched_leads_whatever_times_a_caller_wrote() {
        let f = fx().await;
        let (long_ago, far_ahead) = (1_000, f.clock.now() + 50 * 365 * 24 * HOUR);
        // A dependency that arrives `todo` dated in the future, and is then made `done` by an
        // import that overwrites it: its row says it was done in the future.
        f.imported("x", ItemState::Todo, far_ahead, &[]).await;
        f.item("after_x", DoneRule::Manual, &["x"]).await;
        f.tick();
        f.store
            .write(Origin::local(herd_protocol::Channel::Socket), |tx| {
                tx.overwrite_imported_state("demo/x", ItemState::Done, None)
                    .map(drop)
            })
            .await
            .unwrap();
        // A dependency that arrives `done` in the future, and an item made to depend on it.
        f.imported("y", ItemState::Done, far_ahead, &[]).await;
        f.item("after_y", DoneRule::Manual, &["y"]).await;
        // A merge herd watched, and an item imported afterwards that says it is older.
        f.item("a", DoneRule::PrMerged, &[]).await;
        f.item("after_a", DoneRule::Manual, &["a"]).await;
        f.done("a").await;
        f.imported("backdated", ItemState::Todo, long_ago, &["a"])
            .await;
        // A pull request herd found already merged.
        f.item("m", DoneRule::PrMerged, &[]).await;
        f.item("after_m", DoneRule::Manual, &["m"]).await;
        f.done_as("m", herd_protocol::act::PR_ALREADY_MERGED).await;
        // Two dependencies: what counts is how the last of them became done.
        f.imported("early", ItemState::Done, far_ahead, &[]).await;
        f.item("w", DoneRule::PrMerged, &[]).await;
        f.imported("late", ItemState::Todo, long_ago, &[]).await;
        f.item("merge_last", DoneRule::Manual, &["early", "w"])
            .await;
        f.item("import_last", DoneRule::Manual, &["w", "late"])
            .await;
        f.done("w").await;
        f.tick();
        f.store
            .write(Origin::local(herd_protocol::Channel::Socket), |tx| {
                tx.overwrite_imported_state("demo/late", ItemState::Done, None)
                    .map(drop)
            })
            .await
            .unwrap();
        let now = f.tick();
        for (key, led) in [
            ("after_x", false),
            ("after_y", false),
            ("after_a", true),
            ("backdated", false),
            ("after_m", false),
            ("merge_last", true),
            ("import_last", false),
        ] {
            assert_eq!(f.waits(key).await, None, "{key} is ready");
            assert_eq!(f.is_led(key).await, led, "{key}");
            // A readiness never begins in the future: the commands of it would never
            // count, and a card the owner dismissed would come back every time.
            let since = f.since(key).await;
            assert!((0..=now).contains(&since), "{key}: {since} > {now}");
        }
    }

    /// The mistake this catches: taking a merge recorded by an older herd for one herd
    /// watched. Until herd told the two apart it wrote `pr merged` for every merge, also for
    /// a pull request that had merged before herd first read it. A database that was
    /// upgraded still holds those events. Read as watched merges, each made the item behind
    /// it one herd starts with no click, as soon as the owner set `max_workers` and opened a
    /// window for new work. A watched merge has a `why` no older herd wrote, so the old one
    /// leads to a card.
    #[tokio::test]
    async fn a_merge_an_older_herd_recorded_leads_to_no_start_herd_makes_itself() {
        let f = fx().await;
        f.item("old", DoneRule::PrMerged, &[]).await;
        f.item("after_old", DoneRule::Manual, &["old"]).await;
        f.done_as("old", "pr merged").await;
        f.item("new", DoneRule::PrMerged, &[]).await;
        f.item("after_new", DoneRule::Manual, &["new"]).await;
        f.done("new").await;
        for (key, led) in [("after_old", false), ("after_new", true)] {
            assert_eq!(f.waits(key).await, None, "{key} is ready");
            assert_eq!(f.is_led(key).await, led, "{key}");
            assert_eq!(f.may_start(key).await, led, "{key}");
        }
        // Both are filed: what the old merge led to is a card.
        assert_eq!(f.files().await, ["demo/after_old", "demo/after_new"]);
    }

    /// The mistake this catches: an answer that lasted only as long as the readiness it was
    /// given in. The owner dismissed the card of an item. A caller who is not the owner then
    /// made the item depend on unfinished work, and when herd watched that work merge the
    /// item was ready anew with a watched merge behind it: at `auto` herd started what the
    /// owner had said no to, with no click. The same route started again what had failed to
    /// start and what the deny list had refused. The item still gets the one command of its
    /// new readiness, but herd does not run that one by itself.
    #[tokio::test]
    async fn an_answer_outlives_the_readiness_it_was_given_in() {
        let mut f = fx().await;
        let k = CommandKind::DispatchNext;
        let suggest = Some(Level::Suggest);
        f.item("a", DoneRule::PrMerged, &[]).await;
        let keys = ["no", "failed", "denied", "late", "taken", "lacked", "new"];
        for key in keys {
            f.item(key, DoneRule::Manual, &[]).await;
        }
        // The owner dismisses one card.
        let no = f.command("no", k, Decided::Suggested, suggest, None).await;
        f.store
            .write(Origin::owner(), move |tx| tx.dismiss_command(&no).map(drop))
            .await
            .unwrap();
        // Two endings that are no answer: a card that expires unanswered, and one herdd took
        // back itself.
        f.command("late", k, Decided::Suggested, suggest, None)
            .await;
        let taken = f
            .command("taken", k, Decided::Suggested, suggest, None)
            .await;
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.withdraw_command(&taken, "not_ready", "test").map(drop)
            })
            .await
            .unwrap();
        f.clock.0.fetch_add(9 * HOUR, Ordering::SeqCst);
        f.store
            .write(Origin::herdd(), |tx| tx.expire_commands().map(drop))
            .await
            .unwrap();
        // A start that ran and failed, a refusal by the deny list, and a refusal for
        // something the item lacked, which is no answer either.
        let failed = f
            .command("failed", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        f.ran(
            &failed,
            Outcome::Failed {
                reason: "trust".into(),
                result: None,
            },
        )
        .await;
        f.command("denied", k, Decided::Refused, None, Some("deny_list"))
            .await;
        f.command("lacked", k, Decided::Refused, None, Some("repo"))
            .await;
        f.level(Level::Auto);
        assert!(f.files().await.contains(&"demo/late".to_string()));
        // A caller who is not the owner makes each of them wait for `a`, and herd watches
        // the pull request of `a` merge.
        f.tick();
        f.store
            .write(Origin::local(herd_protocol::Channel::Socket), move |tx| {
                for key in keys {
                    tx.add_dep(&format!("demo/{key}"), "demo/a", None)?;
                }
                Ok::<_, herd_store::Error>(())
            })
            .await
            .unwrap();
        assert_eq!(f.files().await, ["demo/a"], "the others wait for a");
        f.done("a").await;
        for (key, alone) in [
            ("no", false),
            ("failed", false),
            ("denied", false),
            ("late", true),
            ("taken", true),
            ("lacked", true),
            ("new", true),
        ] {
            assert_eq!(f.waits(key).await, None, "{key} is ready");
            assert!(f.is_led(key).await, "the merge of a led to {key}");
            assert_eq!(f.may_start(key).await, alone, "{key}");
        }
        // Each gets the one command of its new readiness: a card for the first three.
        let mut files = f.files().await;
        files.sort();
        let mut all: Vec<String> = keys.iter().map(|k| format!("demo/{k}")).collect();
        all.sort();
        assert_eq!(files, all);
    }

    /// The mistake this catches: a refusal for something the item lacked counting as the
    /// item's one command of the readiness. A `pr` item made a moment before its repository
    /// was set was refused once (`repo`) and never dispatched again, with nothing on the
    /// board. Such a refusal lasts until the item changes; any other refusal stays final.
    #[tokio::test]
    async fn a_refusal_for_what_the_item_lacked_lasts_until_the_item_changes() {
        let mut f = fx().await;
        f.item("a", DoneRule::PrMerged, &[]).await;
        f.item("b", DoneRule::Manual, &[]).await;
        f.item("c", DoneRule::Manual, &[]).await;
        let k = CommandKind::DispatchNext;
        f.command("a", k, Decided::Refused, None, Some("repo"))
            .await;
        f.command("b", k, Decided::Refused, None, Some("worktree_exists"))
            .await;
        f.command("c", k, Decided::Refused, None, Some("deny_list"))
            .await;
        assert!(f.files().await.is_empty());
        let set = |key: &'static str| {
            f.tick();
            f.store.write(Origin::owner(), move |tx| {
                let patch = ItemPatch {
                    repo: Some(Some("example-org/app".into())),
                    ..ItemPatch::default()
                };
                tx.set_item(&format!("demo/{key}"), patch).map(drop)
            })
        };
        set("a").await.unwrap();
        set("c").await.unwrap();
        // `a` has what it lacked. `b` did not change, and the deny list is not the item's.
        assert_eq!(f.files().await, ["demo/a"]);
        // Refused again for the same thing: nothing until the next change.
        f.command("a", k, Decided::Refused, None, Some("worktree_exists"))
            .await;
        assert!(f.files().await.is_empty());
        // The notice herd raises for each, so none of them is silent.
        use herd_protocol::act::dispatch_notice;
        let note = |reason: &str| dispatch_notice("demo/a", "c_1", false, reason);
        assert_eq!(
            note("repo").as_deref(),
            Some(
                "herd did not start demo/a: dispatch.next c_1 was refused (repo). herd files it \
                 again when the item changes; to start it yourself, use herd spawn"
            )
        );
        // A worktree in the way stops `herd spawn` as well: the notice names the flag.
        assert_eq!(
            note("worktree_exists").as_deref(),
            Some(
                "herd did not start demo/a: dispatch.next c_1 was refused (worktree_exists). \
                 herd files it again when the item changes; to start it yourself in the \
                 worktree that is there, use herd spawn --force"
            )
        );
        assert!(note("deny_list")
            .unwrap()
            .contains("herd does not file it again while the item stays ready"));
        // A start that ran and failed may have left a pane.
        assert_eq!(
            dispatch_notice("demo/a", "c_1", true, "trust").as_deref(),
            Some(
                "the start herd made for demo/a failed: dispatch.next c_1 (trust). herd does \
                 not file it again while the item stays ready; look at its pane if one opened, \
                 or start it yourself with herd spawn"
            )
        );
        // Nothing to tell when the level is off, or the item was started some other way.
        for quiet in ["level_off", "worker_exists", "start_waiting", "superseded"] {
            assert_eq!(note(quiet), None, "{quiet}");
        }
    }

    /// The mistake this catches: dating such a refusal by when its command was made. The
    /// command waited, the item changed, and herd refused the command for what the item
    /// lacked when it would run. The change was newer than the command, so herd filed once
    /// more and was refused again, though nothing had changed since the refusal.
    #[tokio::test]
    async fn a_refusal_for_what_the_item_lacked_counts_from_when_herd_refused() {
        let mut f = fx().await;
        f.item("a", DoneRule::PrMerged, &[]).await;
        let id = f
            .command(
                "a",
                CommandKind::DispatchNext,
                Decided::Approved,
                Some(Level::Click),
                None,
            )
            .await;
        let change = |title: &'static str| {
            f.tick();
            f.store.write(Origin::owner(), move |tx| {
                let patch = ItemPatch {
                    title: Some(title.into()),
                    ..ItemPatch::default()
                };
                tx.set_item("demo/a", patch).map(drop)
            })
        };
        change("First").await.unwrap();
        f.tick();
        let ended = f
            .store
            .record_intent(id, |_, _| {
                Ok(IntentCheck::Refuse {
                    reason: "repo".into(),
                })
            })
            .await
            .unwrap();
        assert!(
            matches!(&ended, Intent::NotStarted(c) if c.status == CommandStatus::Refused),
            "{ended:?}"
        );
        assert!(f.files().await.is_empty());
        // The next change is newer than the refusal.
        change("Second").await.unwrap();
        assert_eq!(f.files().await, ["demo/a"]);
    }

    /// The mistake this catches: reading an `unknown` start as no start. herdd stopped while
    /// a planner's `session.start` ran; the command ended `unknown` and its row `lost`, so
    /// the item looked free and herd filed a second start, though an unknown outcome is
    /// never retried and the first agent may sit in its pane.
    #[tokio::test]
    async fn a_start_that_ended_unknown_keeps_the_item_waiting_for_the_owner() {
        let mut f = fx().await;
        f.led("r", &["b"]).await;
        f.level(Level::Auto);
        assert_eq!(f.files().await, ["demo/b"]);
        let start = f
            .command(
                "b",
                CommandKind::SessionStart,
                Decided::Approved,
                Some(Level::Auto),
                None,
            )
            .await;
        let w = f.worker("b").await;
        f.ran(
            &start,
            Outcome::Unknown {
                reason: "shutdown".into(),
            },
        )
        .await;
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.end_session(&w, SessionEnd::Lost, "never seen after its start")
                    .map(drop)
            })
            .await
            .unwrap();
        let (reason, message) = f.waits("b").await.expect("b waits");
        assert_eq!(reason, "start_unknown");
        assert_eq!(
            message,
            format!(
                "a start of item demo/b ended unknown (session.start {start}): look at its \
                 pane, then start the item with herd spawn"
            )
        );
        assert!(f.files().await.is_empty());
        // The owner starts it by hand. That start ran to an end herd knows (here it failed
        // cleanly), so the item is herd's to dispatch again.
        f.origin = Origin::owner();
        let again = f
            .command(
                "b",
                CommandKind::SessionStart,
                Decided::Approved,
                Some(Level::Click),
                None,
            )
            .await;
        f.ran(
            &again,
            Outcome::Failed {
                reason: "trust".into(),
                result: None,
            },
        )
        .await;
        assert_eq!(f.waits("b").await, None);
        assert_eq!(f.files().await, ["demo/b"]);
        // herd's own dispatch that ended unknown holds the item the same way.
        let own = f
            .command(
                "b",
                CommandKind::DispatchNext,
                Decided::Approved,
                Some(Level::Auto),
                None,
            )
            .await;
        f.ran(
            &own,
            Outcome::Unknown {
                reason: "shutdown".into(),
            },
        )
        .await;
        assert_eq!(f.waits("b").await.map(|w| w.0), Some("start_unknown"));
        assert!(f.files().await.is_empty());
    }

    /// The mistake this catches: taking the last start of an item by when it was asked for.
    /// A start waited as a card, a newer start ran and failed, and then the owner approved
    /// the older card, which ended `unknown`. Read by when they were made, the failed one
    /// was the last, and herd dispatched over a pane that may hold an agent.
    #[tokio::test]
    async fn the_last_start_is_the_one_that_ended_last() {
        let mut f = fx().await;
        f.led("r", &["b"]).await;
        let k = CommandKind::SessionStart;
        let card = f
            .command("b", k, Decided::Suggested, Some(Level::Click), None)
            .await;
        let newer = f
            .command("b", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        f.ran(
            &newer,
            Outcome::Failed {
                reason: "trust".into(),
                result: None,
            },
        )
        .await;
        f.tick();
        let approve = card.clone();
        f.store
            .write(Origin::owner(), move |tx| {
                tx.approve_command(&approve, Redecision::keep()).map(drop)
            })
            .await
            .unwrap();
        f.ran(
            &card,
            Outcome::Unknown {
                reason: "shutdown".into(),
            },
        )
        .await;
        assert_eq!(f.waits("b").await.map(|w| w.0), Some("start_unknown"));
        assert!(f.files().await.is_empty());
    }

    /// The mistake this catches: a bound that counted every `dispatch.next` of a readiness,
    /// the ones herdd withdrew itself included. After eight of those (a planner's start that
    /// waited and expired, a pause, a window that opened) the item got no card and no start
    /// for the rest of the readiness, though nobody had decided anything. The bound is a
    /// rate.
    #[tokio::test]
    async fn the_bound_on_the_rule_is_a_rate_and_never_stops_an_item_for_good() {
        let mut f = fx().await;
        f.item("b", DoneRule::Manual, &[]).await;
        for _ in 0..MAX_PER_HOUR {
            let id = f
                .command(
                    "b",
                    CommandKind::DispatchNext,
                    Decided::Suggested,
                    Some(Level::Suggest),
                    None,
                )
                .await;
            f.store
                .write(Origin::herdd(), move |tx| {
                    tx.withdraw_command(&id, "not_ready", "test").map(drop)
                })
                .await
                .unwrap();
        }
        assert_eq!(f.waits("b").await, None);
        // Eight in a few seconds: the rule stops, should it be chasing its own tail.
        assert!(f.files().await.is_empty());
        f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
        assert_eq!(f.files().await, ["demo/b"]);
    }

    /// The mistake this catches: an expired command that a `[dispatch]` limit had sent back
    /// to wait counting as decided at `auto`. It never reached the owner or a run, and the
    /// item was not dispatched when there was room again.
    #[tokio::test]
    async fn a_dispatch_a_limit_sent_back_is_filed_again_after_it_expired() {
        let mut f = fx().await;
        f.led("r", &["a", "b"]).await;
        f.level(Level::Auto);
        f.limits(1, 0);
        f.worker("a").await;
        // Approved at `auto`, then sent back at intent because a start slipped in.
        f.command(
            "b",
            CommandKind::DispatchNext,
            Decided::Suggested,
            Some(Level::Auto),
            Some("cap"),
        )
        .await;
        assert_eq!(f.due().await, DispatchDue::default());
        f.clock.0.fetch_add(9 * HOUR, Ordering::SeqCst);
        f.store
            .write(Origin::herdd(), |tx| tx.expire_commands().map(drop))
            .await
            .unwrap();
        assert!(f.files().await.is_empty(), "still no room");
        f.done("a").await;
        assert_eq!(f.files().await, ["demo/b"]);
    }
    /// The mistake this catches: a `[dispatch]` table with no limit meaning "start whatever
    /// is ready". Without `max_workers` herd files cards and starts nothing by itself, at
    /// `auto` from the file and inside a window alike; `max_workers_per_plan` alone changes
    /// nothing. With `max_workers` the same items start.
    #[tokio::test]
    async fn without_max_workers_herd_files_cards_and_starts_nothing_by_itself() {
        let mut f = fx().await;
        f.led("r", &["a", "b"]).await;
        f.level(Level::Auto);
        let decided = |f: &Fx, key: &str| {
            let (profile, now, id) = (f.profile.clone(), f.clock.now(), format!("demo/{key}"));
            let herdd = CheckCaller {
                actor: ActorKind::Herdd,
                session: None,
                role: None,
                owner_web: false,
                rule: None,
            };
            f.store.read(move |v| {
                let item = v.item(&id)?.expect("item");
                let ready = readiness(v, &item, &|_| false)?.ok().expect("ready");
                let facts = ActFacts {
                    plan: Some(item.plan_id.clone()),
                    item: Some(item.id.clone()),
                    bare: ready.bare(),
                    ..ActFacts::default()
                };
                let d = crate::check::decide_for(
                    CommandKind::DispatchNext,
                    &facts,
                    &herdd,
                    v,
                    &profile,
                    now,
                );
                Ok::<_, herd_store::Error>((d.as_, d.level))
            })
        };
        for (max, per_plan, starts) in
            [(0, 0, false), (0, 3, false), (1, 0, true), (ROOMY, 2, true)]
        {
            f.limits(max, per_plan);
            // Filed either way: a card, or a command that runs.
            let files = f.files().await;
            assert!(files.contains(&"demo/a".to_string()), "{max} {per_plan}");
            let (as_, level) = decided(&f, "a").await.unwrap();
            if starts {
                assert_eq!((as_, level), (DecidedAs::Approved, Some(Level::Auto)));
            } else {
                assert_eq!((as_, level), (DecidedAs::Suggested, Some(Level::Click)));
            }
        }
        // The table goes: nothing is filed at all.
        f.table_off();
        assert!(f.files().await.is_empty());
    }

    /// `max_workers` is lowered to nothing while commands wait to run by themselves: one a
    /// limit sent back, one held by pause. The mistake this catches: leaving them as they
    /// were, stored at `auto` with a reason that is no longer true ("the limit is reached";
    /// there is none), or running them. herd takes each back and files it again, and the new
    /// one is a card. A card that was a card already is left alone.
    #[tokio::test]
    async fn what_waited_to_run_by_itself_becomes_a_card_when_the_limit_goes() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c"]).await;
        f.level(Level::Auto);
        let k = CommandKind::DispatchNext;
        let sent_back = f
            .command("a", k, Decided::Suggested, Some(Level::Auto), Some("cap"))
            .await;
        let held = f
            .command(
                "b",
                k,
                Decided::Suggested,
                Some(Level::Auto),
                Some("paused"),
            )
            .await;
        let card = f
            .command("c", k, Decided::Suggested, Some(Level::Click), None)
            .await;
        // With room and the limit set, the two that waited run now, and the card with them.
        let due = f.due().await;
        assert_eq!(
            found(&due),
            (
                vec!["demo/a", "demo/b", "demo/c"],
                vec![
                    (sent_back.as_str(), "superseded"),
                    (held.as_str(), "superseded"),
                    (card.as_str(), "superseded")
                ]
            )
        );
        // The limit goes: herd may start nothing by itself. What waited at `auto` is filed
        // again (as a card: decide() says `click` now); the card stays as it is.
        f.limits(0, 0);
        let due = f.due().await;
        assert_eq!(
            found(&due),
            (
                vec!["demo/a", "demo/b"],
                vec![
                    (sent_back.as_str(), "superseded"),
                    (held.as_str(), "superseded")
                ]
            )
        );
        // The same when the level itself falls (a window for new work ended).
        f.limits(ROOMY, 0);
        f.level(Level::Suggest);
        let due = f.due().await;
        assert_eq!(found(&due).0, ["demo/a", "demo/b"]);
        // Still at `auto` with a limit that is only full, they go on waiting for room.
        f.level(Level::Auto);
        f.limits(1, 0);
        f.item("w", DoneRule::Manual, &[]).await;
        f.worker("w").await;
        assert_eq!(f.due().await, DispatchDue::default());
        // One the owner approved, or the owner's own, is not herdd's to take back.
        f.limits(0, 0);
        f.led("r2", &["d", "e"]).await;
        f.command("d", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        f.origin = Origin::owner();
        f.command(
            "e",
            k,
            Decided::Suggested,
            Some(Level::Auto),
            Some("paused"),
        )
        .await;
        let due = f.due().await;
        assert_eq!(found(&due).0, ["demo/a", "demo/b"]);
        assert_eq!(due.withdraw.len(), 2, "{due:?}");
    }

    /// herd approved a `dispatch.next` by itself at `auto`, and its level fell to `click`
    /// before herd acted: the decision right before the act sent it back as a card. The
    /// mistake this catches: the rule taking that card for one that "waited to run by
    /// itself", withdrawing it and filing it again, which the same decision would send back
    /// again, and so on with every tick. It is a card like any other: left alone while the
    /// level stays, filed again once herd may run it itself, and not filed a second time at
    /// the same level after it expired.
    #[tokio::test]
    async fn what_went_back_because_its_level_fell_is_a_card_and_is_not_filed_again() {
        let mut f = fx().await;
        f.led("r", &["a"]).await;
        f.level(Level::Auto);
        let k = CommandKind::DispatchNext;
        let id = f
            .command("a", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        // An approved start is left alone, at any level.
        assert_eq!(f.due().await, DispatchDue::default());
        // The level falls (a window for new work ended), and then herd would act.
        f.level(Level::Click);
        let (profile, now) = (f.profile.clone(), f.clock.now());
        let out = f
            .store
            .record_intent(id.clone(), move |tx, cmd| {
                let facts = ActFacts {
                    plan: Some("demo".into()),
                    item: Some("demo/a".into()),
                    ..ActFacts::default()
                };
                let herdd = CheckCaller {
                    actor: ActorKind::Herdd,
                    session: None,
                    role: None,
                    owner_web: false,
                    rule: None,
                };
                Ok(crate::check::decide_at_intent(
                    k, cmd, &facts, &herdd, tx, &profile, now,
                ))
            })
            .await
            .unwrap();
        let Intent::NotStarted(c) = out else {
            panic!("it must not start");
        };
        assert_eq!(c.status, CommandStatus::Suggested, "{c:?}");
        assert_eq!(c.level.as_deref(), Some("click"), "{c:?}");
        assert_eq!(c.approved_by, None, "{c:?}");
        assert!(
            c.reason
                .as_deref()
                .is_some_and(|r| r.starts_with(herd_profile::policy::LEVEL_FELL)),
            "{c:?}"
        );
        assert!(!waited_to_run(&c));
        // However often the rule looks, the card stays as it is: nothing filed, nothing
        // withdrawn. At a lower level too.
        for level in [Level::Click, Level::Suggest, Level::Click] {
            f.level(level);
            assert_eq!(f.due().await, DispatchDue::default(), "at {level}");
        }
        // herd may run it itself again: taken back and filed again, as any card is.
        f.level(Level::Auto);
        let due = f.due().await;
        assert_eq!(
            found(&due),
            (vec!["demo/a"], vec![(id.as_str(), "superseded")])
        );
        // Expired as a card at `click`, it is not filed again at `click`, only higher.
        f.level(Level::Click);
        f.clock.0.fetch_add(9 * HOUR, Ordering::SeqCst);
        f.store
            .write(Origin::herdd(), |tx| tx.expire_commands().map(drop))
            .await
            .unwrap();
        assert_eq!(f.due().await, DispatchDue::default());
        f.level(Level::Auto);
        assert_eq!(f.files().await, ["demo/a"]);
    }

    /// While herdr is not connected herdd files nothing, so an outage costs an item nothing:
    /// no card that expires unseen, no start that fails. The mistake this catches: filing
    /// all the same, which at `auto` was a failed start, a notice, and an answer that kept
    /// herd from ever starting the item by itself. When herdr is back the item is filed as if
    /// nothing had happened.
    #[tokio::test]
    async fn while_herdr_is_not_connected_nothing_is_filed() {
        let mut f = fx().await;
        f.led("r", &["a", "b"]).await;
        f.item("c", DoneRule::Manual, &[]).await;
        let k = CommandKind::DispatchNext;
        let card = f
            .command("b", k, Decided::Suggested, Some(Level::Suggest), None)
            .await;
        for level in [Level::Suggest, Level::Click, Level::Auto] {
            f.level(level);
            f.connected = false;
            // Nothing new, and the card that waits is not taken back to be filed again.
            assert_eq!(f.due().await, DispatchDue::default(), "{level}");
            f.connected = true;
            assert!(f.files().await.contains(&"demo/a".to_string()), "{level}");
        }
        // Withdrawing needs no herdr: what is not ready any more, or filed under a table that
        // is gone, is still taken back during an outage.
        f.connected = false;
        f.worker("b").await;
        assert_eq!(
            found(&f.due().await),
            (vec![], vec![(card.as_str(), "not_ready")])
        );
        f.table_off();
        assert_eq!(
            found(&f.due().await),
            (vec![], vec![(card.as_str(), "dispatch_off")])
        );
    }

    /// A `dispatch.next` herd had approved at `auto` whose level fell to `observe` right
    /// before herd acted ends `refused`, reason `level_observe`, and still stores `auto`. The
    /// mistake this catches: only `level_off` counting as a refusal about the level. The
    /// other one was an answer about the item: a notice, nothing filed when the level rose
    /// again, and no start by herd itself in any later readiness. A refusal that is only
    /// about the level blocks up to the level it was refused at, and is no answer.
    #[tokio::test]
    async fn a_refusal_that_is_only_about_the_level_is_no_answer_about_the_item() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c"]).await;
        let k = CommandKind::DispatchNext;
        let auto = Some(Level::Auto);
        f.command("a", k, Decided::Refused, auto, Some("level_observe"))
            .await;
        f.command("b", k, Decided::Refused, auto, Some("level_off"))
            .await;
        // Refused for more than its level: final.
        f.command("c", k, Decided::Refused, auto, Some("deny_list"))
            .await;
        // Nothing while the level is what each was refused at.
        f.level(Level::Off);
        assert!(f.files().await.is_empty());
        f.level(Level::Observe);
        assert_eq!(f.files().await, ["demo/b"]);
        // The level rises: both are filed again, and herd may still start them by itself.
        for level in [Level::Suggest, Level::Click, Level::Auto] {
            f.level(level);
            assert_eq!(f.files().await, ["demo/a", "demo/b"], "{level}");
        }
        assert!(f.may_start("a").await && f.may_start("b").await);
        assert!(!f.may_start("c").await);
        // No notice for a refusal by level; the other refusal has its notice.
        let note =
            |reason: &str| herd_protocol::act::dispatch_notice("demo/a", "c_1", false, reason);
        assert_eq!(note("level_observe"), None);
        assert_eq!(note("level_off"), None);
        assert!(note("deny_list").is_some());
    }

    /// A `dispatch.next` herdd filed reaches its moment of acting while herdr is not
    /// connected: the check refuses it (`herdr_down`), or, when herd learns of the outage only
    /// from the request it sends, the start fails (`herdr_unavailable`). The mistake this
    /// catches: counting either as the item's answer. The outage would then have used up the
    /// item's one command, capped it at `click` for good and raised a notice. Neither blocks
    /// a new filing, and herd may still start the item by itself. Any other failed start
    /// stays final, and the hourly bound still holds.
    #[tokio::test]
    async fn a_dispatch_that_met_an_outage_is_no_answer_about_its_item() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c"]).await;
        f.level(Level::Auto);
        let k = CommandKind::DispatchNext;
        // Refused at its moment of acting.
        f.command(
            "a",
            k,
            Decided::Refused,
            Some(Level::Auto),
            Some(HERDR_DOWN),
        )
        .await;
        // Began to run and could not reach herdr.
        let ran = f
            .command("b", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        f.ran(
            &ran,
            Outcome::Failed {
                reason: HERDR_UNAVAILABLE.into(),
                result: None,
            },
        )
        .await;
        // Failed for another cause: final.
        let ran = f
            .command("c", k, Decided::Approved, Some(Level::Auto), None)
            .await;
        f.ran(
            &ran,
            Outcome::Failed {
                reason: "composer_not_empty".into(),
                result: None,
            },
        )
        .await;
        // Still down: nothing. Back: `a` and `b` are filed again, and `c` is not.
        f.connected = false;
        assert!(f.files().await.is_empty());
        f.connected = true;
        assert_eq!(f.files().await, ["demo/a", "demo/b"]);
        assert!(f.may_start("a").await && f.may_start("b").await);
        assert!(!f.may_start("c").await);
        // No notice for either outage ending; the other failure has its notice.
        for (failed, reason) in [(false, HERDR_DOWN), (true, HERDR_UNAVAILABLE)] {
            assert_eq!(
                herd_protocol::act::dispatch_notice("demo/a", "c_1", failed, reason),
                None,
                "{reason}"
            );
        }
        assert!(
            herd_protocol::act::dispatch_notice("demo/c", "c_1", true, "composer_not_empty")
                .is_some()
        );
        // The same reason on a refusal is no outage: only a start that failed carries it.
        assert!(
            herd_protocol::act::dispatch_notice("demo/c", "c_1", false, HERDR_UNAVAILABLE)
                .is_some()
        );
        // A herdr that comes and goes does not make herd file without end: the bound of the
        // rule counts these commands too.
        for _ in 0..MAX_PER_HOUR {
            f.command(
                "a",
                k,
                Decided::Refused,
                Some(Level::Auto),
                Some(HERDR_DOWN),
            )
            .await;
        }
        assert_eq!(f.files().await, ["demo/b"]);
        f.clock.0.fetch_add(HOUR + 60_000, Ordering::SeqCst);
        assert_eq!(f.files().await, ["demo/a", "demo/b"]);
    }

    /// The mistake this catches: counting herd's own write as a change of the item. A start
    /// that makes the worktree renders the item's branch and records it on the item, later
    /// than the merge that led to the item. When that start then met a herdr outage, the
    /// item was filed again as one nothing had led to: a card, where the owner had been
    /// promised a start. The write of a start that met an outage is passed over, and only
    /// that: a start that failed for another cause, a write by anyone else, and a write
    /// while its start has not ended all count as the changes they are.
    #[tokio::test]
    async fn the_branch_a_start_recorded_before_its_outage_is_no_change_of_the_item() {
        let mut f = fx().await;
        f.led("r", &["a", "b", "c", "d"]).await;
        f.level(Level::Auto);
        let k = CommandKind::DispatchNext;
        let auto = Some(Level::Auto);
        // The start recorded the branch, made the worktree and then could not reach herdr.
        let id = f.command("a", k, Decided::Approved, auto, None).await;
        f.branch("a", "example-user/a-work", Some(&id)).await;
        // While the start has not ended, its write is a change like any other.
        assert!(!f.is_led("a").await);
        f.ran(
            &id,
            Outcome::Failed {
                reason: HERDR_UNAVAILABLE.into(),
                result: Some(json!({"steps": ["worktree", "cwd", "render"]})),
            },
        )
        .await;
        assert!(f.is_led("a").await && f.may_start("a").await);
        // The same from a start someone asked for by hand.
        let id = f
            .command(
                "b",
                CommandKind::SessionStart,
                Decided::Approved,
                auto,
                None,
            )
            .await;
        f.branch("b", "example-user/b-work", Some(&id)).await;
        f.ran(
            &id,
            Outcome::Failed {
                reason: HERDR_UNAVAILABLE.into(),
                result: None,
            },
        )
        .await;
        assert!(f.is_led("b").await);
        // A start that failed for another cause: its write stays a change.
        let id = f.command("c", k, Decided::Approved, auto, None).await;
        f.branch("c", "example-user/c-work", Some(&id)).await;
        f.ran(
            &id,
            Outcome::Failed {
                reason: "placement".into(),
                result: None,
            },
        )
        .await;
        assert!(!f.is_led("c").await);
        // An outage, and then a change by someone else: that one counts.
        let id = f.command("d", k, Decided::Approved, auto, None).await;
        f.branch("d", "example-user/d-work", Some(&id)).await;
        f.ran(
            &id,
            Outcome::Failed {
                reason: HERDR_UNAVAILABLE.into(),
                result: None,
            },
        )
        .await;
        assert!(f.is_led("d").await);
        f.branch("d", "example-user/other", None).await;
        assert!(!f.is_led("d").await && !f.may_start("d").await);
        // What herd may still start itself is filed again, with the others as cards.
        assert_eq!(f.files().await, ["demo/a", "demo/b", "demo/d"]);
    }

    /// The mistake this catches: refusing a start for the worktree the item's own start
    /// left behind at a herdr outage, or letting a start into any other worktree. The start
    /// that met the outage had made the worktree and started no agent in it; the next start
    /// of the item was refused (`worktree_exists`) and herd started nothing more. That one
    /// worktree is the item's to use. Every other worktree that is in the way still
    /// refuses the start: one that was there before any start, one the outage start did not
    /// make, one a forced start was let into, and one a later start ran in.
    ///
    /// And the mistake of asking only the item's last start: herdr can go away twice in a
    /// row, and the start that met the second outage before its worktree step has no
    /// `worktree` among its steps. It ran nowhere, so it says nothing of the worktree the
    /// start before it left, for or against.
    #[tokio::test]
    async fn only_the_worktree_a_start_left_at_an_outage_is_used_by_the_next_start() {
        let mut f = fx().await;
        let keys = [
            "none",
            "left",
            "unmade",
            "forced",
            "other",
            "later",
            "twice",
            "forced_twice",
            "other_twice",
        ];
        f.led("r", &keys).await;
        let k = CommandKind::DispatchNext;
        let made = ["worktree", "cwd", "render"];
        f.start_failed("left", k, json!({}), HERDR_UNAVAILABLE, &made)
            .await;
        // The outage came before the worktree step: the worktree is not that start's.
        f.start_failed("unmade", k, json!({}), HERDR_UNAVAILABLE, &[])
            .await;
        // The owner forced a start into a worktree that was there: it is not herd's to use
        // again without being asked.
        f.start_failed(
            "forced",
            CommandKind::SessionStart,
            json!({"role": "worker", "force": true}),
            HERDR_UNAVAILABLE,
            &made,
        )
        .await;
        // A start that failed for another cause is final, and so is its worktree.
        f.start_failed("other", k, json!({}), "placement", &made)
            .await;
        // An outage, and then a start that ran to another end: an agent may have worked
        // there.
        f.start_failed("later", k, json!({}), HERDR_UNAVAILABLE, &made)
            .await;
        f.start_failed(
            "later",
            CommandKind::SessionStart,
            json!({"role": "worker"}),
            "start_failed",
            &made,
        )
        .await;
        // Two outages in a row: the second start never came to its worktree step. The
        // worktree the first one left is still the item's to use.
        f.start_failed("twice", k, json!({}), HERDR_UNAVAILABLE, &made)
            .await;
        f.start_failed("twice", k, json!({}), HERDR_UNAVAILABLE, &[])
            .await;
        // Such a second start makes no worktree the item's that was not: neither the one a
        // forced start was let into, nor the one of a start that failed for another cause.
        f.start_failed(
            "forced_twice",
            CommandKind::SessionStart,
            json!({"role": "worker", "force": true}),
            HERDR_UNAVAILABLE,
            &made,
        )
        .await;
        f.start_failed("forced_twice", k, json!({}), HERDR_UNAVAILABLE, &[])
            .await;
        f.start_failed("other_twice", k, json!({}), "placement", &made)
            .await;
        f.start_failed("other_twice", k, json!({}), HERDR_UNAVAILABLE, &[])
            .await;
        let home = herd_testkit::temp_home();
        for key in keys {
            let prepared = Prepared {
                versions: BTreeMap::new(),
                worktree_exists: Some(true),
                readonly: false,
                session_id: Some("s_dispatchtest".into()),
                now: f.clock.now(),
                home: home.home.clone(),
                connected_since: Some(f.clock.now()),
                settled: true,
                terminals: Default::default(),
                live_harness_sessions: None,
                worktree_row: None,
                worktree_pr_before_head: None,
            };
            let caller = CheckCaller {
                actor: ActorKind::Herdd,
                session: None,
                role: None,
                owner_web: false,
                rule: None,
            };
            let params = match json!({"item": format!("demo/{key}")}) {
                Value::Object(m) => m,
                _ => unreachable!(),
            };
            let profile = f.profile.clone();
            let r = f
                .store
                .read(move |v| {
                    Ok::<_, herd_store::Error>(check(
                        &params,
                        &caller,
                        v,
                        &profile,
                        &crate::BuiltinComposer,
                        &prepared,
                    ))
                })
                .await
                .unwrap();
            // The worktree stops every start but the one. That one goes on to the checks
            // after it (and ends at the first prompt: this profile has no templates).
            let refused = r.as_ref().err().map(|r| r.reason.as_str());
            let in_the_way = refused == Some("worktree_exists");
            assert_eq!(
                in_the_way,
                !["left", "twice"].contains(&key),
                "{key}: {r:?}"
            );
        }
    }

    /// The act check refuses a `dispatch.next` while herdr is not connected, whoever sent it
    /// and before the start's own checks: `precondition`, reason `herdr_down`, not stored. So
    /// herdd's own filing stores nothing, the owner's approve leaves the card as it is, and
    /// at the moment of acting the command ends with a reason that is no answer.
    #[tokio::test]
    async fn the_check_refuses_a_dispatch_while_herdr_is_not_connected() {
        let f = fx().await;
        f.led("r", &["a"]).await;
        let home = herd_testkit::temp_home();
        let params = match json!({"item": "demo/a"}) {
            Value::Object(m) => m,
            _ => unreachable!(),
        };
        let run = |connected_since: Option<Ms>, actor: ActorKind, owner_web: bool| {
            let prepared = Prepared {
                versions: BTreeMap::new(),
                worktree_exists: None,
                readonly: false,
                session_id: None,
                now: f.clock.now(),
                home: home.home.clone(),
                connected_since,
                settled: connected_since.is_some(),
                terminals: Default::default(),
                live_harness_sessions: None,
                worktree_row: None,
                worktree_pr_before_head: None,
            };
            let caller = CheckCaller {
                actor,
                session: None,
                role: None,
                owner_web,
                rule: None,
            };
            let (profile, params) = (f.profile.clone(), params.clone());
            f.store.read(move |v| {
                Ok::<_, herd_store::Error>(check(
                    &params,
                    &caller,
                    v,
                    &profile,
                    &crate::BuiltinComposer,
                    &prepared,
                ))
            })
        };
        for (actor, owner_web) in [(ActorKind::Herdd, false), (ActorKind::Owner, true)] {
            let r = run(None, actor, owner_web)
                .await
                .unwrap()
                .expect_err("refused");
            assert_eq!(
                (r.code, r.reason.as_str(), r.stored),
                (ErrorCode::Precondition, HERDR_DOWN, false),
                "{actor}: {r:?}"
            );
            // Connected, the check goes on to the start's own checks: whatever they say, it
            // is not the outage.
            let r = run(Some(f.clock.now()), actor, owner_web).await.unwrap();
            assert!(
                r.as_ref().err().is_none_or(|r| r.reason != HERDR_DOWN),
                "{actor}: {r:?}"
            );
        }
        // Who may send it at all is said first.
        let r = run(None, ActorKind::Local, false)
            .await
            .unwrap()
            .expect_err("refused");
        assert_eq!(r.reason, "not_allowed");
    }
}

//! Breakers (profile.md section 3, "`[breakers]`"): when a worker loops, makes no progress or
//! meets a usage limit, or its item goes somewhere nobody approved it going while a lane's
//! switch reaches it, herd stops working the item by itself and hands it back to the owner.
//!
//! Three signals about the worker trip an item's breaker, each once per episode:
//!
//! - `session.looping`: the item's pull request failed CI with one failure signature (the
//!   failing checks' names and the first line one of them says) in `[breakers].ci_rounds`
//!   rounds, a round being a head; or a new head holds the same files as a head before the
//!   one it follows (its tree), so the work went back to where it was. Read by the forge, in
//!   the transaction of the read ([`on_pr`]).
//! - `session.no_progress`: the worker finished `[breakers].no_progress` turns (it came to
//!   rest after working) since its last progress, and herd typed into it in that stretch (a
//!   nudge or a wake). Progress is a new commit on the item's branch, read with git where the
//!   worker works or as a new head of its pull request; the session's start or a restart; the
//!   owner's hand back; and for a research item, a report ([`pass`]).
//! - `session.usage_limited`: the harness reported a usage limit: Claude Code's `StopFailure`
//!   hook with `rate_limit` or `billing_error`, or a failed model call of herd's Pi extension
//!   whose error reads as one ([`usage_limit`]). Read where the report arrives.
//!
//! Four more trip only an item a lane's switch reaches (dim or dark), so with no lane they do
//! nothing (D15). Each is read by the forge in the transaction of the read ([`on_pr`]), but
//! the last, read where the verdict arrives ([`on_fix`]):
//!
//! - `pr.foreign_commit`: a new head of the item's pull request brings a commit that the
//!   account herd's workers push as (`[forge].account`) didn't make: another person, or a
//!   tool, pushed to the branch. A commit GitHub ties to no account (and that no bot signs)
//!   is one herd can't tell about: it doesn't trip, and the PR's facts say `by: null` for it.
//! - `pr.out_of_scope`: a new head changes a file outside the paths of the lane the item was
//!   in at the head before (`match.paths`). A lane without paths never trips it.
//! - `pr.base_red`: the head of the branch the pull request merges into fails its checks, at
//!   any read: once per head of that branch.
//! - `item.fix_rounds`: reviewers gave the item a counted `fix` verdict (a `merge` without its
//!   evidence counts as one) at `[breakers].fix_rounds` heads.
//!
//! A trip ([`trip`]) opens the signal and closes it at once: what lasts is herd's own hold
//! on the item (source `breaker`), which forces it Lit, so no lane's switch reaches it, and
//! which only the owner lifts. It withdraws what herd filed for the item and its worker and
//! still waits, and raises one `breaker` notice, the owner's card, naming the signal and the
//! evidence. While the hold stands herd files nothing of its own for the item: no nudge, no
//! wake, no judge, no `dispatch.next` ([`parked`]). A breaker only takes away (D8). The item
//! budget (ledger.rs) holds an item the same way.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use herd_profile::files::BreakersCfg;
use herd_profile::paths::LanePr;
use herd_profile::ActiveProfile;
use herd_protocol::{
    ActorKind, CommandKind, CommandStatus, DoneRule, EventKind, GuardMode, HoldSource,
    IncidentKind, ItemState, Ms, Role, SessionState,
};
use herd_store::model::{
    CommandFilter, EventDraft, IncidentSource, Item, Origin, SessionFilter, Subject,
};
use herd_store::{Tx, View};
use serde_json::Value;

use crate::lanes::Lanes;
use crate::state::Shared;

/// The kinds herd types into a worker on its own: `session.no_progress` counts a stretch's
/// turns only once herd typed one of them into it.
const TURNS: [CommandKind; 5] = [
    CommandKind::NudgeCi,
    CommandKind::NudgeConflict,
    CommandKind::NudgeComments,
    CommandKind::NudgeContinue,
    CommandKind::SessionWake,
];

/// Every kind herd files on its own for a worker, withdrawn when its item's breaker trips.
const OWN: [CommandKind; 6] = [
    CommandKind::NudgeCi,
    CommandKind::NudgeConflict,
    CommandKind::NudgeComments,
    CommandKind::NudgeContinue,
    CommandKind::NudgeReport,
    CommandKind::SessionWake,
];

/// The items a breaker or the item budget holds (ledger.rs): herd files nothing of its own
/// for them.
pub(crate) fn parked(v: &View<'_>) -> herd_store::Result<HashSet<String>> {
    Ok(v.lit_holds_all()?
        .into_iter()
        .filter(|h| {
            h.source == HoldSource::Breaker.as_str() || h.source == HoldSource::Budget.as_str()
        })
        .map(|h| h.item_id)
        .collect())
}

/// One trip of a breaker.
pub(crate) struct Trip<'a> {
    /// The signal: `session.*` for what a worker did, else what happened to the item.
    pub kind: IncidentKind,
    /// The session that tripped it, or the item's live worker. A `session.*` signal needs
    /// one; the others trip an item with no live worker too.
    pub session: Option<&'a str>,
    /// Its item; a session with none (a planner) gets the signal and the card only.
    pub item: Option<&'a str>,
    /// The episode: the signal opens once per head.
    pub head: &'a str,
    /// What herd saw, in one sentence.
    pub evidence: String,
}

/// Trips a breaker: opens the signal (closed at once), forces the item Lit with herd's own
/// hold, withdraws what herd filed for the item and the session that still waits, and raises
/// the owner's card. False when the episode tripped before. An item a breaker already holds
/// gets the signal only: it is the owner's already.
///
/// A `session.*` signal is about `session:<id>`; the others about `item:<id>`, so each item
/// trips once per episode whoever works it.
pub(crate) fn trip(tx: &mut Tx<'_>, t: Trip<'_>) -> herd_store::Result<bool> {
    let subject = match (t.kind.as_str().starts_with("session."), t.session, t.item) {
        (true, Some(s), _) => format!("session:{s}"),
        (false, _, Some(i)) => format!("item:{i}"),
        _ => return Ok(false),
    };
    let about = Subject {
        plan: None,
        item: t.item.map(str::to_string),
        session: t.session.map(str::to_string),
    };
    let Some(inc) = tx.open_incident(t.kind, &subject, t.head, about, IncidentSource::Herd)? else {
        return Ok(false);
    };
    tx.close_incident(inc.id)?;
    let reason = format!("breaker on {}: {}", t.kind, t.evidence);
    let session = match t.session {
        Some(s) => tx.session(s)?,
        None => None,
    };
    let name = session
        .as_ref()
        .and_then(|s| s.name.clone())
        .or_else(|| t.session.map(str::to_string))
        .unwrap_or_default();
    let plan = match t.item {
        Some(item) => tx.item(item)?.map(|i| i.plan_id),
        None => session.and_then(|s| s.plan_id),
    };
    let text = match t.item {
        Some(item) => {
            let held = tx
                .lit_holds(item)?
                .iter()
                .any(|h| h.source == HoldSource::Breaker.as_str());
            if held {
                return Ok(true);
            }
            tx.hold_lit(item, HoldSource::Breaker, &Origin::herdd().actor, &reason)?;
            withdraw(
                tx,
                t.session.as_slice(),
                item,
                "breaker",
                "a breaker tripped on its item: herd files nothing of its own for it until the \
                 owner clears the breaker",
            )?;
            format!(
                "{item} is handed back to you: {reason}. herd files nothing of its own for it \
                 until you clear the breaker on its panel"
            )
        }
        None => format!("session {name} needs you: {reason}"),
    };
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .subject(Subject {
                plan,
                item: t.item.map(str::to_string),
                session: t.session.map(str::to_string),
            })
            .field("kind", "breaker")
            .field("signal", t.kind.as_str())
            .field("incident", inc.id)
            .field("evidence", t.evidence.as_str())
            .field("text", text),
    )?;
    Ok(true)
}

/// Withdraws what herd filed on its own and still waits: its nudges and wakes for each of
/// `sessions`, and its commands about the item (a `dispatch.next`), each with `reason` and
/// `note`.
pub(crate) fn withdraw(
    tx: &mut Tx<'_>,
    sessions: &[&str],
    item: &str,
    reason: &str,
    note: &str,
) -> herd_store::Result<()> {
    let waiting = [CommandStatus::Suggested, CommandStatus::Approved];
    let mut ids = Vec::new();
    for (session, kind) in sessions
        .iter()
        .flat_map(|s| OWN.iter().map(move |k| (*s, *k)))
    {
        ids.extend(
            tx.commands(&CommandFilter::of_session(session, kind).statuses(&waiting))?
                .into_iter()
                .filter(|c| c.actor_kind == ActorKind::Herdd.as_str())
                .map(|c| c.id),
        );
    }
    ids.extend(
        tx.commands(&CommandFilter {
            item: Some(item.to_string()),
            statuses: waiting.to_vec(),
            ..CommandFilter::default()
        })?
        .into_iter()
        .filter(|c| c.actor_kind == ActorKind::Herdd.as_str())
        .map(|c| c.id),
    );
    ids.sort();
    ids.dedup();
    for id in ids {
        tx.withdraw_command(&id, reason, note)?;
    }
    Ok(())
}

/// The live worker herd started for an item, if there is one.
fn worker_of(tx: &Tx<'_>, item: &str) -> herd_store::Result<Option<String>> {
    Ok(tx
        .sessions(&SessionFilter {
            item: Some(item.to_string()),
            states: vec![SessionState::Live],
            ..SessionFilter::default()
        })?
        .into_iter()
        .find(|s| s.role.as_deref() == Some(Role::Worker.as_str()))
        .map(|s| s.id))
}

/// The counter of the first read of each head of an item's pull request: its newest window is
/// when herd first read the current head (data.md section 3).
fn head_counter(item: &str) -> String {
    format!("head:{item}")
}

/// A CI failure's signature: the failing checks' names and the line one of them says.
fn signature(checks: &Value) -> String {
    let names: Vec<&str> = checks["failed"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut sig = names.join(", ");
    if let Some(line) = checks["error"].as_str() {
        sig.push_str(": ");
        sig.push_str(line);
    }
    sig
}

/// The counter of one failure signature of an item: how many heads failed with it.
fn ci_counter(item: &str, sig: &str) -> String {
    let hash = herd_profile::ack::content_hash(sig.as_bytes());
    let hex = hash.strip_prefix("sha256:").unwrap_or(&hash);
    format!("ci:{item}:{}", &hex[..16.min(hex.len())])
}

/// The first seven characters of a commit.
fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

/// What the breakers that read a pull request need of the profile.
#[derive(Clone, Debug)]
pub(crate) struct PrCfg {
    /// `[breakers]` of the acknowledged policy.
    pub breakers: BreakersCfg,
    /// `[forge].account`: the account herd reads GitHub as, and its workers push as.
    pub account: String,
    /// The profile the read ran on: its lanes, and whether it is acknowledged.
    pub profile: Arc<ActiveProfile>,
}

/// The lanes, read once per read of a pull request and only when a breaker needs to know
/// whether a switch reaches an item.
struct LazyLanes<'c> {
    profile: &'c ActiveProfile,
    read: Option<Lanes>,
}

impl LazyLanes<'_> {
    fn get(&mut self, tx: &Tx<'_>) -> herd_store::Result<&Lanes> {
        let lanes = match self.read.take() {
            Some(l) => l,
            None => Lanes::read(self.profile, tx, tx.now())?,
        };
        Ok(self.read.insert(lanes))
    }
}

/// What a read of a pull request tells the breakers, in the forge's transaction, after the
/// fact was stored and its episodes opened: `previous` is the snapshot before this read
/// (`None` for the first read), `ci_opened` whether this read opened `pr.ci_failed`. Called
/// for a read that changed the snapshot; [`on_base`] runs on every read.
pub(crate) fn on_pr(
    tx: &mut Tx<'_>,
    f: &herd_forge::PrFact,
    items: &[Item],
    previous: Option<&Value>,
    ci_opened: bool,
    cfg: &PrCfg,
) -> herd_store::Result<()> {
    if f.snapshot["state"] != "open" || f.head.is_empty() {
        return Ok(());
    }
    let new_head = previous.is_none_or(|p| p["head"].as_str() != Some(f.head.as_str()));
    let pr = f.pr.short();
    let mut lanes = LazyLanes {
        profile: &cfg.profile,
        read: None,
    };
    for it in items {
        if matches!(it.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        let worker = worker_of(tx, &it.id)?;
        if new_head {
            tx.count(&head_counter(&it.id), tx.now())?;
            if let Some(tree) = f.snapshot["tree"].as_str() {
                let before = previous.and_then(|p| p["tree"].as_str());
                let name = format!("tree:{}:{tree}", it.id);
                let seen = tx.counter(&name, 0)? > 0;
                tx.count(&name, 0)?;
                // The same tree as the head it follows is a new commit of the same files (an
                // amended message, a squash): no loop. The same as an earlier one is.
                if let (true, Some(sid)) = (seen && before != Some(tree), &worker) {
                    trip(
                        tx,
                        Trip {
                            kind: IncidentKind::SessionLooping,
                            session: Some(sid),
                            item: Some(&it.id),
                            head: &format!("tree:{}", f.head),
                            evidence: format!(
                                "{pr} at {} holds the same files as an earlier head (tree {}): \
                                 the work went back to where it was",
                                short(&f.head),
                                short(tree)
                            ),
                        },
                    )?;
                }
            }
        }
        // A new head after one herd read: what it brings, where a switch reached the item at
        // the head before or reaches it now.
        if let (true, Some(before)) = (new_head, previous) {
            let was = LanePr::from_snapshot(&pr, before);
            let foreign = foreign_commits(before, &f.snapshot, &cfg.account)
                .filter(|c| cfg.breakers.foreign_commits && !c.is_empty());
            if let Some(commits) = foreign {
                let l = lanes.get(tx)?;
                if l.switched_with(it, Some(&was)).is_some() || l.switched(it).is_some() {
                    let list = commits
                        .iter()
                        .map(|(sha, by)| format!("{} by {by}", short(sha)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let what = match commits.len() {
                        1 => "a commit".to_string(),
                        n => format!("{n} commits"),
                    };
                    trip(
                        tx,
                        Trip {
                            kind: IncidentKind::PrForeignCommit,
                            session: worker.as_deref(),
                            item: Some(&it.id),
                            head: &f.head,
                            evidence: format!(
                                "{pr} at {} has {what} {} didn't make: {list}",
                                short(&f.head),
                                cfg.account
                            ),
                        },
                    )?;
                }
            }
            if cfg.breakers.out_of_scope {
                let now = LanePr::from_snapshot(&pr, &f.snapshot);
                let l = lanes.get(tx)?;
                // The lane the item was in at the head before, while a switch reaches it.
                let scope = l
                    .switched_with(it, Some(&was))
                    .and_then(|(name, _)| l.lane_named(&name))
                    .and_then(|lane| Some((lane.name.clone(), lane.match_.paths.clone()?)));
                if let Some((lane, globs)) = scope {
                    let out = outside(&globs, &now);
                    if let Some(first) = out.first() {
                        let more = match out.len() {
                            1 => String::new(),
                            2 => " and 1 more file".to_string(),
                            n => format!(" and {} more files", n - 1),
                        };
                        trip(
                            tx,
                            Trip {
                                kind: IncidentKind::PrOutOfScope,
                                session: worker.as_deref(),
                                item: Some(&it.id),
                                head: &f.head,
                                evidence: format!(
                                    "{pr} changes {first}{more} at {}, outside the paths of \
                                     lane {lane} ({})",
                                    short(&f.head),
                                    globs.join(", ")
                                ),
                            },
                        )?;
                    }
                }
            }
        }
        if !ci_opened {
            continue;
        }
        let Some(sid) = &worker else { continue };
        let sig = signature(&f.snapshot["checks"]);
        let rounds = tx.count(&ci_counter(&it.id, &sig), 0)?;
        if cfg.breakers.ci_rounds == 0 || rounds < i64::from(cfg.breakers.ci_rounds) {
            continue;
        }
        trip(
            tx,
            Trip {
                kind: IncidentKind::SessionLooping,
                session: Some(sid),
                item: Some(&it.id),
                head: &format!("ci:{}", f.head),
                evidence: format!(
                    "{pr} failed CI the same way at {rounds} heads, the last {} ({sig})",
                    short(&f.head)
                ),
            },
        )?;
    }
    Ok(())
}

/// What any read of an open pull request tells the breakers, changed or not: whether the
/// head of the branch it merges into fails its checks (`pr.base_red`). Each item a switch
/// reaches trips once per head of that branch.
pub(crate) fn on_base(
    tx: &mut Tx<'_>,
    f: &herd_forge::PrFact,
    items: &[Item],
    cfg: &PrCfg,
) -> herd_store::Result<()> {
    let base = &f.snapshot["base_checks"];
    if !cfg.breakers.red_base || f.snapshot["state"] != "open" || base["state"] != "failure" {
        return Ok(());
    }
    let Some(sha) = base["sha"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let branch = f.snapshot["base"].as_str().unwrap_or("the base branch");
    let pr = f.pr.short();
    let mut lanes = LazyLanes {
        profile: &cfg.profile,
        read: None,
    };
    for it in items {
        if matches!(it.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        if lanes.get(tx)?.switched(it).is_none() {
            continue;
        }
        let worker = worker_of(tx, &it.id)?;
        trip(
            tx,
            Trip {
                kind: IncidentKind::PrBaseRed,
                session: worker.as_deref(),
                item: Some(&it.id),
                head: &format!("base:{sha}"),
                evidence: format!(
                    "{branch}, which {pr} merges into, fails its checks at {} ({})",
                    short(sha),
                    signature(base)
                ),
            },
        )?;
    }
    Ok(())
}

/// The commits `now` lists that `previous` didn't, that `account` didn't make: each with
/// who did. One GitHub ties to no account (`by: null`) is left out: herd can't tell. `None`
/// when either read has no list, so herd can't tell which commits are new.
fn foreign_commits<'a>(
    previous: &Value,
    now: &'a Value,
    account: &str,
) -> Option<Vec<(&'a str, &'a str)>> {
    let had: HashSet<&str> = previous["commits"]
        .as_array()?
        .iter()
        .filter_map(|c| c["sha"].as_str())
        .collect();
    Some(
        now["commits"]
            .as_array()?
            .iter()
            .filter_map(|c| Some((c["sha"].as_str()?, c["by"].as_str()?)))
            .filter(|(sha, by)| !had.contains(sha) && !by.eq_ignore_ascii_case(account))
            .collect(),
    )
}

/// The files `pr` changes that no glob of `globs` matches, as far as herd read them.
fn outside<'a>(globs: &[String], pr: &'a LanePr) -> Vec<&'a str> {
    pr.files
        .iter()
        .flatten()
        .filter(|f| herd_profile::paths::first_match(globs, f).is_none())
        .map(String::as_str)
        .collect()
}

/// The counter of the heads of an item that reviewers gave a counted `fix`; and of one head,
/// so each head counts once whoever says it.
fn fix_counter(item: &str) -> String {
    format!("fix:{item}")
}

fn fix_head_counter(item: &str, head: &str) -> String {
    format!("fix-head:{item}:{head}")
}

/// A reviewer's counted `fix` for `item` at `head` (a `merge` without its evidence counts as
/// one), in the transaction that records it. Counts the head once; at `[breakers].fix_rounds`
/// heads, trips `item.fix_rounds` while a switch reaches the item.
pub(crate) fn on_fix(
    tx: &mut Tx<'_>,
    item: &str,
    head: &str,
    profile: &ActiveProfile,
) -> herd_store::Result<()> {
    let n = profile
        .policy
        .as_ref()
        .filter(|_| profile.acked)
        .map(|p| p.breakers.fix_rounds)
        .unwrap_or_else(|| BreakersCfg::default().fix_rounds);
    let mark = fix_head_counter(item, head);
    if n == 0 || tx.counter(&mark, 0)? > 0 {
        return Ok(());
    }
    tx.count(&mark, 0)?;
    let rounds = tx.count(&fix_counter(item), 0)?;
    if rounds < i64::from(n) {
        return Ok(());
    }
    let Some(row) = tx.item(item)? else {
        return Ok(());
    };
    if Lanes::read(profile, tx, tx.now())?.switched(&row).is_none() {
        return Ok(());
    }
    let worker = worker_of(tx, item)?;
    let of = match (&row.repo, row.pr_number) {
        (Some(repo), Some(n)) => format!("{repo}#{n}"),
        _ => item.to_string(),
    };
    trip(
        tx,
        Trip {
            kind: IncidentKind::ItemFixRounds,
            session: worker.as_deref(),
            item: Some(item),
            head,
            evidence: format!(
                "reviewers asked for fixes at {rounds} heads of {of}, the last {}",
                short(head)
            ),
        },
    )?;
    Ok(())
}

/// Whether a failed turn's error is a usage limit: Claude Code's own name for it
/// (`rate_limit`, `billing_error`), or, from a harness that names none, an error text that
/// says so (a rate or usage limit, a quota, HTTP 429).
pub(crate) fn usage_limit(error: Option<&str>, text: Option<&str>) -> bool {
    if let Some(e) = error {
        return matches!(e, "rate_limit" | "billing_error");
    }
    let Some(t) = text else { return false };
    let t = t.to_lowercase();
    let said = [
        "rate limit",
        "rate_limit",
        "ratelimit",
        "usage limit",
        "quota",
        "too many requests",
    ]
    .iter()
    .any(|w| t.contains(w));
    said || t
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "429")
}

/// One worker that may be due a `session.no_progress` trip, as the store has it.
struct Stretch {
    session: String,
    item: String,
    /// Where the stretch starts as the store knows it: the session's start or last binding,
    /// the first read of its pull request's current head, its last hand back, and for a
    /// research item its last report.
    since: Ms,
    /// When each turn finished since then, oldest first.
    turns: Vec<Ms>,
    /// When herd typed into it since then: the nudges and wakes that ran.
    typed: Vec<Ms>,
    /// Where git shows the tip of the item's branch: the folders to look in and the revision.
    tip: Option<(Vec<PathBuf>, String)>,
    /// The branch, for the evidence.
    branch: Option<String>,
}

/// The live workers herd started that finished at least `n` turns since their last progress
/// the store knows of, in a stretch herd typed into. A worker someone holds (the owner, or
/// herd for its restart) is left out: its turns aren't herd's to count.
fn stretches(v: &View<'_>, n: u32, repos_root: Option<&str>) -> herd_store::Result<Vec<Stretch>> {
    let mut out = Vec::new();
    let parked = parked(v)?;
    for s in v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })? {
        if s.role.as_deref() != Some(Role::Worker.as_str()) || !v.bound_by_herd(&s.id)? {
            continue;
        }
        let Some(item) = s.item_id.clone() else {
            continue;
        };
        if parked.contains(&item) || v.guard(&s.id)?.is_some_and(|g| g.mode == GuardMode::Held) {
            continue;
        }
        let Some(row) = v.item(&item)? else {
            continue;
        };
        let pushed = v.counter_latest(&head_counter(&item))?.map(|(at, _)| at);
        let handed = v.session_event_at(&s.id, EventKind::SessionHandedBack)?;
        // A research item's work is its report, as a commit is a change's.
        let reported = match row.done_rule {
            DoneRule::ReportAccepted => v
                .reports(&item)?
                .iter()
                .filter(|r| r.session_id.as_deref() == Some(s.id.as_str()))
                .map(|r| r.created_at)
                .max(),
            _ => None,
        };
        let since = [s.bound_at, pushed, handed, reported]
            .into_iter()
            .flatten()
            .fold(s.created_at, Ms::max);
        let turns = v.turns_done_since(&s.id, since)?;
        if turns.len() < n as usize {
            continue;
        }
        let mut typed = Vec::new();
        for kind in TURNS {
            typed.extend(
                v.commands(
                    &CommandFilter::of_session(&s.id, kind).statuses(&[CommandStatus::Done]),
                )?
                .iter()
                .filter_map(|c| c.started_at)
                .filter(|t| *t >= since),
            );
        }
        if typed.is_empty() {
            continue;
        }
        let branch = row.branch.clone().filter(|b| branch_name(b));
        let tip = match (&branch, &s.worktree) {
            (Some(b), _) => {
                let clone = match (repos_root, &row.repo) {
                    (Some(root), Some(repo)) => {
                        let name = repo.rsplit('/').next().unwrap_or(repo);
                        Some(Path::new(root).join(name))
                    }
                    _ => None,
                };
                let dirs = [s.worktree.as_deref(), s.cwd.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(PathBuf::from)
                    .chain(clone)
                    .collect();
                Some((dirs, format!("refs/heads/{b}")))
            }
            (None, Some(w)) => Some((vec![PathBuf::from(w)], "HEAD".to_string())),
            (None, None) => None,
        };
        out.push(Stretch {
            session: s.id,
            item,
            since,
            turns,
            typed,
            tip,
            branch,
        });
    }
    Ok(out)
}

/// Whether `b` reads as a branch name herd may hand to git: one line, no space, no `..`.
fn branch_name(b: &str) -> bool {
    !b.is_empty()
        && !b.starts_with('-')
        && !b.contains("..")
        && !b.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The longest herd waits for git to name a branch's newest commit.
const TIP_TIME: Duration = Duration::from_secs(10);

/// When the newest commit of `rev` was made, read with git in the first of `dirs` that is the
/// top of a checkout and has it: its committer time, to the end of that second, so a commit
/// counts for every turn that finished in the second it was made. None when no folder has
/// it, or git fails or takes too long.
async fn tip_time(dirs: Vec<PathBuf>, rev: String) -> Option<Ms> {
    let job = tokio::task::spawn_blocking(move || {
        dirs.iter()
            .filter(|d| d.join(".git").exists())
            .find_map(|d| {
                let (ok, out) =
                    crate::review::git(d, &["log", "-1", "--format=%ct", &rev, "--"]).ok()?;
                let secs: i64 = String::from_utf8_lossy(&out).trim().parse().ok()?;
                ok.then_some(secs.saturating_mul(1000).saturating_add(999))
            })
    });
    tokio::time::timeout(TIP_TIME, job).await.ok()?.ok()?
}

/// One worker due a `session.no_progress` trip.
struct Stalled {
    session: String,
    item: String,
    since: Ms,
    turns: usize,
    branch: Option<String>,
}

/// Whether `d` is due a trip once its branch's newest commit, made at `tip`, is counted: at
/// least `n` turns finished since its last progress, and herd typed into it before the last
/// of them finished. A commit newer than the stretch's start starts it again.
fn due(d: Stretch, tip: Option<Ms>, n: u32) -> Option<Stalled> {
    let since = tip.map_or(d.since, |t| t.max(d.since));
    let turns: Vec<Ms> = d.turns.into_iter().filter(|t| *t >= since).collect();
    let last = *turns.last()?;
    if turns.len() < n as usize || !d.typed.iter().any(|t| *t >= since && *t <= last) {
        return None;
    }
    Some(Stalled {
        session: d.session,
        item: d.item,
        since,
        turns: turns.len(),
        branch: d.branch,
    })
}

/// Trips the breaker of each worker that finished `[breakers].no_progress` turns without a
/// new commit on its branch, in a stretch herd typed into, once per stretch. Runs in the rules
/// loop.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &herd_profile::ActiveProfile) {
    let n = profile
        .policy
        .as_ref()
        .map(|p| p.breakers.no_progress)
        .unwrap_or_else(|| BreakersCfg::default().no_progress);
    if n == 0 {
        return;
    }
    let root = profile.profile.as_ref().map(|p| p.paths.repos_root.clone());
    let found = shared
        .store
        .read(move |v| stretches(v, n, root.as_deref()))
        .await
        .unwrap_or_default();
    for d in found {
        let tip = match d.tip.clone() {
            Some((dirs, rev)) => tip_time(dirs, rev).await,
            None => None,
        };
        let Some(d) = due(d, tip, n) else {
            continue;
        };
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                let since = herd_protocol::format_ms(d.since);
                let turns = match d.turns {
                    1 => "1 turn".to_string(),
                    n => format!("{n} turns"),
                };
                let on = match &d.branch {
                    Some(b) => format!("on {b}"),
                    None => "on its branch".to_string(),
                };
                trip(
                    tx,
                    Trip {
                        kind: IncidentKind::SessionNoProgress,
                        session: Some(&d.session),
                        item: Some(&d.item),
                        head: &d.since.to_string(),
                        evidence: format!(
                            "the worker finished {turns} since {since} with no new commit {on}, \
                             and herd typed into it"
                        ),
                    },
                )
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_signature_is_the_failing_checks_and_their_line() {
        let a = json!({"state": "failure", "failed": ["build", "test"], "error": "error[E0308]"});
        assert_eq!(signature(&a), "build, test: error[E0308]");
        let b = json!({"state": "failure", "failed": ["build"]});
        assert_eq!(signature(&b), "build");
        // Another line is another failure, so another count.
        let c = json!({"state": "failure", "failed": ["build", "test"], "error": "error[E0599]"});
        assert_ne!(
            ci_counter("demo/3b", &signature(&a)),
            ci_counter("demo/3b", &signature(&c))
        );
        assert_ne!(
            ci_counter("demo/3b", &signature(&a)),
            ci_counter("demo/3c", &signature(&a))
        );
    }

    #[test]
    fn a_foreign_commit_is_a_new_one_the_account_did_not_make() {
        let before = json!({"commits": [{"sha": "a1", "by": "example-user"},
                                         {"sha": "a2", "by": "other-person"}]});
        let now = json!({"commits": [
            {"sha": "a1", "by": "example-user"},
            // Someone else's commit herd saw at the head before: not new, so not this push's.
            {"sha": "a2", "by": "other-person"},
            // The account herd's workers push as, in any case.
            {"sha": "a3", "by": "Example-User"},
            {"sha": "a4", "by": "other-person"},
            {"sha": "a5", "by": "ci-bot[bot]"},
            // GitHub ties it to no account: herd can't tell, so it doesn't count.
            {"sha": "a6", "by": null},
        ]});
        assert_eq!(
            foreign_commits(&before, &now, "example-user"),
            Some(vec![("a4", "other-person"), ("a5", "ci-bot[bot]")])
        );
        // A rebase rewrites every commit; the worker committed them all.
        let rebased = json!({"commits": [{"sha": "b1", "by": "example-user"},
                                          {"sha": "b2", "by": "example-user"}]});
        assert_eq!(
            foreign_commits(&now, &rebased, "example-user"),
            Some(vec![])
        );
        // Without the list on both reads herd can't tell what is new.
        assert_eq!(foreign_commits(&json!({}), &now, "example-user"), None);
        assert_eq!(foreign_commits(&before, &json!({}), "example-user"), None);
    }

    #[test]
    fn out_of_scope_is_a_file_no_glob_of_the_lane_matches() {
        let globs = vec!["docs/**".to_string(), "*.md".to_string()];
        let pr = LanePr {
            files: Some(vec![
                "docs/guide.md".into(),
                "README.md".into(),
                "src/main.rs".into(),
                "src/docs/x.rs".into(),
            ]),
            files_total: 4,
            ..LanePr::default()
        };
        assert_eq!(outside(&globs, &pr), ["src/main.rs", "src/docs/x.rs"]);
        let inside = LanePr {
            files: Some(vec!["docs/a.md".into()]),
            files_total: 1,
            ..LanePr::default()
        };
        assert!(outside(&globs, &inside).is_empty());
        // Files herd didn't read are none it can name.
        assert!(outside(&globs, &LanePr::default()).is_empty());
    }

    fn stretch(turns: &[Ms], typed: &[Ms]) -> Stretch {
        Stretch {
            session: "s1".into(),
            item: "demo/3b".into(),
            since: 1_000,
            turns: turns.to_vec(),
            typed: typed.to_vec(),
            tip: None,
            branch: Some("example-user/widget".into()),
        }
    }

    #[test]
    fn no_progress_counts_turns_since_the_newest_commit_once_herd_typed() {
        // Three turns since the start; herd typed before the third: due at 3.
        let d = due(stretch(&[2_000, 3_000, 4_000], &[2_500]), None, 3).unwrap();
        assert_eq!((d.since, d.turns), (1_000, 3));
        assert!(due(stretch(&[2_000, 3_000, 4_000], &[2_500]), None, 4).is_none());
        // A commit made after the first turn starts the stretch again: two turns are left.
        assert!(due(stretch(&[2_000, 3_000, 4_000], &[2_500]), Some(2_200), 3).is_none());
        let d = due(stretch(&[2_000, 3_000, 4_000], &[2_500]), Some(2_200), 2).unwrap();
        assert_eq!((d.since, d.turns), (2_200, 2));
        // A commit older than the stretch changes nothing.
        let d = due(stretch(&[2_000, 3_000, 4_000], &[2_500]), Some(500), 3).unwrap();
        assert_eq!(d.since, 1_000);
        // Turns the owner drove alone, or herd typing only after the last turn: not herd's.
        assert!(due(stretch(&[2_000, 3_000, 4_000], &[]), None, 3).is_none());
        assert!(due(stretch(&[2_000, 3_000, 4_000], &[4_500]), None, 3).is_none());
        // Herd typed before the commit only: the new stretch is the owner's.
        assert!(due(stretch(&[2_000, 3_000, 4_000], &[1_500]), Some(2_200), 2).is_none());
    }

    #[test]
    fn a_branch_herd_reads_is_one_word_git_takes_as_a_name() {
        assert!(branch_name("example-user/acme-12-widget"));
        for b in ["", "-x", "a..b", "a b", "a\nb"] {
            assert!(!branch_name(b), "{b:?}");
        }
    }

    #[test]
    fn a_usage_limit_is_the_harness_word_or_the_error_text() {
        // Claude names its error; only its limit errors count, whatever the text says.
        assert!(usage_limit(
            Some("rate_limit"),
            Some("API Error: Rate limit reached")
        ));
        assert!(usage_limit(Some("billing_error"), None));
        assert!(!usage_limit(Some("server_error"), Some("rate limit")));
        // Pi gives the text only.
        for t in [
            "429 Too Many Requests",
            "You exceeded your current quota",
            "Usage limit reached for this plan",
            "rate_limit_error: slow down",
        ] {
            assert!(usage_limit(None, Some(t)), "{t}");
        }
        for t in ["OpenAI API error (400)", "line 4290 failed", "overloaded"] {
            assert!(!usage_limit(None, Some(t)), "{t}");
        }
        assert!(!usage_limit(None, None));
    }
}

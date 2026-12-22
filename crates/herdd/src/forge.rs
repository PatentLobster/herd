//! The forge watcher (data.md section 6): one GraphQL call per poll,
//! every `forge.poll_active_s` while herd is active (a session herd started is live, or the
//! owner has the board open) and every `forge.poll_quiet_s` otherwise, through
//! [`herd_forge::GitHub`] with the profile's account passed explicitly.
//!
//! Each poll reads the owner's open PRs in `[forge].owners` (briefly) and the PRs of herd's
//! items (in full). In one store transaction it stores each PR's snapshot as a `forge` fact
//! (`fact.changed` when it differs), finds the PR an item's worker opened by its branch, and
//! opens the episodes the snapshot holds (CI failed, conflict, behind after another item merged
//! into the same base, review threads that count after `comments_quiet_min` of quiet, changes
//! requested) and closes the ones it no longer holds; an episode is about the item that tracks
//! the PR, if any.
//! A merged PR makes its item `done` (done rule `pr_merged`), a PR closed without merging makes
//! it `closed` with a notice, and a merge that makes another item of the plan startable opens
//! `plan.batch_done`. The `item.state` event says whether herd watched the merge (the stored
//! snapshot said open: `why` `pr merged while herd watched`) or found the PR already merged
//! (`pr already merged`); only the first leads to a start herd makes itself (data.md section
//! 4). No LLM, no write to GitHub.
//!
//! While the acknowledged `policy.toml` grades lanes, a poll also reads the newest commits of
//! the base branches the graded runs' merged PRs went into, and counts a revert of one
//! against its lane (`crate::reverts`).
//!
//! While the acknowledged `policy.toml` has a lane and `[hard_stops]`, an open item whose PR
//! changes a file a hard stop matches is forced Lit by herd's own hold, with a notice, once
//! for each head the PR has (profile.md section 3, "Lanes"): each poll checks every PR it
//! read in full, so a push is checked at the first read after it. A read that went past the
//! band of the item's lane (a label above it, more files or lines than it takes) holds the
//! item the same way, so the drop stays after the label comes back.
//!
//! A failed read keeps the last snapshots and appends `forge.failed` once; the next good read
//! appends `forge.ok`. Without an acknowledged profile, with `forge.kind = "none"`, an empty
//! `forge.account` or `forge.owners`, or no `gh` program, the forge is `off`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_forge::{episodes, Ask, PrRef, Rules, PR_KINDS};
use herd_profile::paths::LanePr;
use herd_protocol::act::{PR_ALREADY_MERGED, PR_MERGED};
use herd_protocol::{
    DoneRule, EventKind, FactSource, HoldSource, IncidentKind, ItemState, Ms, SessionState,
};
use herd_store::model::{
    EventDraft, FactOutcome, IncidentSource, Item, ItemFilter, ItemPatch, Origin, SessionFilter,
    Subject, TransitionData,
};
use herd_store::Tx;
use serde_json::Value;

use crate::state::{lock, Shared};

/// How herdd reaches the forge (a field of [`crate::DaemonConfig`]).
#[derive(Clone, Default)]
pub struct ForgeSetup {
    /// The GitHub client: `gh` found on herdd's `PATH`, a fake in tests; None = no forge.
    pub client: Option<Arc<dyn herd_forge::GitHub>>,
    /// Overrides both poll intervals (tests).
    pub poll_override: Option<Duration>,
}

/// The watcher's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Off(String),
    Ok,
    Failed(String),
}

pub(crate) struct ForgeState {
    pub(crate) setup: ForgeSetup,
    pub(crate) status: Mutex<Status>,
    pub(crate) wake: tokio::sync::Notify,
    /// `facts.refresh` per subject: when it last read.
    pub(crate) refreshed: Mutex<HashMap<String, Ms>>,
    /// One read at a time.
    pub(crate) reading: tokio::sync::Mutex<()>,
    /// The owner's PRs the last search stopped listing while their fact says open: read in
    /// full by the next poll, so their merge or close reaches the fact.
    pub(crate) left: Mutex<BTreeSet<PrRef>>,
}

impl ForgeState {
    pub(crate) fn new(setup: ForgeSetup) -> ForgeState {
        ForgeState {
            setup,
            status: Mutex::new(Status::Off("not started".into())),
            wake: tokio::sync::Notify::new(),
            refreshed: Mutex::new(HashMap::new()),
            reading: tokio::sync::Mutex::new(()),
            left: Mutex::new(BTreeSet::new()),
        }
    }
}

/// What a poll needs from the acknowledged profile.
#[derive(Clone, Debug)]
pub(crate) struct Cfg {
    host: String,
    account: String,
    owners: Vec<String>,
    rules: Rules,
    quiet_ms: i64,
    pub(crate) max_age_ms: i64,
    active: Duration,
    quiet: Duration,
    /// `[hard_stops].paths` while the acknowledged policy has a lane; empty otherwise.
    hard_stops: Vec<String>,
    /// The acknowledged policy while it has a lane, for the bands.
    lanes: Option<herd_profile::files::PolicyToml>,
    /// `[breakers]` of the acknowledged policy, the account and the lanes.
    breakers: crate::breakers::PrCfg,
}

/// The forge settings, or why the forge is off.
pub(crate) fn config(shared: &Shared) -> Result<Cfg, String> {
    let profile = shared.profile();
    if !profile.acked {
        return Err("no acknowledged profile".into());
    }
    let Some(p) = profile.profile.as_ref() else {
        return Err("no profile".into());
    };
    let f = &p.forge;
    if f.kind != "github" {
        return Err(format!("forge.kind is {:?}", f.kind));
    }
    if f.account.is_empty() {
        return Err("forge.account is empty".into());
    }
    if f.owners.is_empty() {
        return Err("forge.owners is empty".into());
    }
    if shared.forge.setup.client.is_none() {
        return Err("no gh program on herdd's PATH".into());
    }
    // A hold only matters where a switch could reach the item: without a lane there is none.
    let lanes = profile
        .policy
        .as_ref()
        .filter(|p| !p.lane.is_empty())
        .cloned();
    let hard_stops = lanes
        .as_ref()
        .map(|p| p.hard_stops.paths.clone())
        .unwrap_or_default();
    Ok(Cfg {
        host: f.host.clone(),
        account: f.account.clone(),
        owners: f.owners.clone(),
        rules: Rules {
            anyone: p.review.thread_authors == "anyone",
            allow_bots: p.review.allow_bots.clone(),
        },
        quiet_ms: i64::from(p.review.comments_quiet_min) * 60_000,
        max_age_ms: i64::from(p.watch.facts_max_age_s) * 1000,
        active: Duration::from_secs(f.poll_active_s.max(10)),
        quiet: Duration::from_secs(f.poll_quiet_s.max(10)),
        hard_stops,
        lanes,
        breakers: crate::breakers::PrCfg {
            breakers: profile
                .policy
                .as_ref()
                .map(|p| p.breakers)
                .unwrap_or_default(),
            account: f.account.clone(),
            profile: profile.clone(),
        },
    })
}

/// `ok`, `failed` or `off`, and why (board.get).
pub(crate) fn text(shared: &Shared) -> (String, Option<String>) {
    match &*lock(&shared.forge.status) {
        Status::Ok => ("ok".into(), None),
        Status::Failed(w) => ("failed".into(), Some(w.clone())),
        Status::Off(w) => ("off".into(), Some(w.clone())),
    }
}

/// The `hello` capability: the forge is configured and its last read answered.
pub(crate) fn capability(shared: &Shared) -> Option<&'static str> {
    (*lock(&shared.forge.status) == Status::Ok).then_some("forge.github")
}

const ACTIVE_STATES: [ItemState; 5] = [
    ItemState::Todo,
    ItemState::Running,
    ItemState::Draft,
    ItemState::Blocked,
    ItemState::Ready,
];

/// The PRs herd's open items track, in the owners the profile reads.
fn item_prs(v: &herd_store::View<'_>, owners: &[String]) -> herd_store::Result<Vec<PrRef>> {
    let items = v.items(&ItemFilter {
        plan: None,
        states: ACTIVE_STATES.to_vec(),
    })?;
    let set: BTreeSet<PrRef> = items
        .iter()
        .filter_map(|i| PrRef::new(i.repo.as_deref()?, i.pr_number?))
        .filter(|p| owners.iter().any(|o| o == &p.owner))
        .collect();
    Ok(set.into_iter().collect())
}

/// herd is active: a session herd started is live, or the owner has the board open.
async fn active(shared: &Shared) -> bool {
    if !lock(&shared.web).sessions.is_empty() {
        return true;
    }
    shared
        .store
        .read(|v| {
            Ok::<_, herd_store::Error>(
                v.sessions(&SessionFilter {
                    states: vec![SessionState::Live],
                    ..SessionFilter::default()
                })?
                .iter()
                .any(|s| s.role.is_some()),
            )
        })
        .await
        .unwrap_or(false)
}

/// Runs the watcher while herdd runs.
pub(crate) async fn run(shared: Arc<Shared>) {
    let mut wait = Duration::ZERO;
    // A newly acknowledged profile (the forge's settings, or the first acknowledgement) is
    // read at once.
    let mut profile = shared.profile_tx.subscribe();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shared.forge.wake.notified() => {}
            _ = profile.changed() => {}
        }
        if shared.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let cfg = match config(&shared) {
            Ok(c) => c,
            Err(why) => {
                *lock(&shared.forge.status) = Status::Off(why);
                wait = Duration::from_secs(60);
                continue;
            }
        };
        let _ = read(&shared, &cfg, None).await;
        wait = match shared.forge.setup.poll_override {
            Some(d) => d,
            None if active(&shared).await => cfg.active,
            None => cfg.quiet,
        };
    }
}

/// Reads `only` (or, with None, a whole poll: the search and every item PR) and applies the
/// answer. Err: why the read failed (the facts stay as they were).
pub(crate) async fn read(
    shared: &Arc<Shared>,
    cfg: &Cfg,
    only: Option<Vec<PrRef>>,
) -> Result<(), String> {
    let _one = shared.forge.reading.lock().await;
    let Some(client) = shared.forge.setup.client.clone() else {
        return Err("no gh program".into());
    };
    let owners = cfg.owners.clone();
    let mut watch = Vec::new();
    let ask = match only {
        Some(prs) => Ask {
            account: cfg.account.clone(),
            owners: owners.clone(),
            search: false,
            prs: prs
                .into_iter()
                .filter(|p| owners.iter().any(|o| o == &p.owner))
                .collect(),
            bases: Vec::new(),
        },
        None => {
            let mut prs = shared
                .store
                .read(move |v| item_prs(v, &owners))
                .await
                .unwrap_or_default();
            for p in std::mem::take(&mut *lock(&shared.forge.left)) {
                if !prs.contains(&p) {
                    prs.push(p);
                }
            }
            // The graded runs whose merged pull request a commit on its base may revert.
            let (profile, now) = (shared.profile(), shared.now());
            watch = shared
                .store
                .read(move |v| crate::reverts::watched(&profile, v, now))
                .await
                .unwrap_or_default();
            watch.retain(|w| cfg.owners.iter().any(|o| o == &w.pr.owner));
            Ask {
                account: cfg.account.clone(),
                owners: cfg.owners.clone(),
                search: true,
                prs,
                bases: crate::reverts::bases(&watch),
            }
        }
    };
    if !ask.search && ask.prs.is_empty() {
        return Ok(());
    }
    let body = herd_forge::query::request(&ask);
    let (host, account) = (cfg.host.clone(), cfg.account.clone());
    let res = tokio::task::spawn_blocking(move || client.graphql(&host, &account, &body))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.message));
    let answer = match res {
        Ok(v) => v,
        Err(why) => {
            let first = {
                let mut st = lock(&shared.forge.status);
                let first = !matches!(&*st, Status::Failed(w) if *w == why);
                *st = Status::Failed(why.clone());
                first
            };
            if first {
                let w = why.clone();
                let _ = shared
                    .store
                    .write(Origin::herdd(), move |tx| {
                        tx.append_event(EventDraft::new(EventKind::ForgeFailed).field("why", w))
                            .map(drop)
                    })
                    .await;
            }
            return Err(why);
        }
    };
    let ans = herd_forge::read(&answer, &ask, &cfg.rules);
    let was_ok = {
        let mut st = lock(&shared.forge.status);
        let was = *st == Status::Ok;
        *st = Status::Ok;
        was
    };
    let now = shared.now();
    let quiet_ms = cfg.quiet_ms;
    let stops = cfg.hard_stops.clone();
    let lanes = cfg.lanes.clone();
    let breakers = cfg.breakers.clone();
    // What this answer named: the owner's PRs whose fact still says open and that it did not
    // name have left the search (merged or closed): the next poll reads them in full.
    let named: BTreeSet<String> = ans
        .facts
        .iter()
        .map(|f| f.pr.subject())
        .chain(ask.prs.iter().map(PrRef::subject))
        .collect();
    let searched = ask.search;
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            if !was_ok {
                let why = if ans.errors.is_empty() {
                    "GitHub answered".to_string()
                } else {
                    format!("GitHub answered, with errors: {}", ans.errors.join("; "))
                };
                tx.append_event(EventDraft::new(EventKind::ForgeOk).field("why", why))?;
            }
            apply(tx, &ans, now, quiet_ms, &stops, lanes.as_ref(), &breakers)?;
            crate::reverts::record(tx, &watch, &ans.histories, now)
        })
        .await;
    if searched {
        let (owners, account) = (cfg.owners.clone(), cfg.account.clone());
        let left = shared
            .store
            .read(move |v| {
                Ok::<_, herd_store::Error>(
                    v.facts(FactSource::Forge)?
                        .into_iter()
                        .filter(|f| !named.contains(&f.subject))
                        .filter(|f| {
                            let s = f.snapshot.to_value();
                            s["state"] == "open"
                                && s["author"]
                                    .as_str()
                                    .is_some_and(|a| a.eq_ignore_ascii_case(&account))
                        })
                        .filter_map(|f| PrRef::from_subject(&f.subject))
                        .filter(|p| owners.iter().any(|o| o == &p.owner))
                        .collect::<BTreeSet<PrRef>>(),
                )
            })
            .await
            .unwrap_or_default();
        lock(&shared.forge.left).extend(left);
    }
    Ok(())
}

/// The item that tracks a PR: an open one first, a plan's before `adhoc`'s.
fn tracking(tx: &Tx<'_>, pr: &PrRef) -> herd_store::Result<Vec<Item>> {
    let mut items = tx.items_by_pr(&pr.repo(), pr.number)?;
    items.sort_by_key(|i| {
        (
            matches!(i.state, ItemState::Done | ItemState::Closed),
            i.plan_id == "adhoc",
            i.created_at,
        )
    });
    Ok(items)
}

/// Another item's PR on the same repository and base merged after this item started: the
/// rebase cascade that makes `behind` a signal.
fn cascade(tx: &Tx<'_>, item: &Item, repo: &str, base: &str) -> herd_store::Result<bool> {
    let since = item.started_at.unwrap_or(item.created_at);
    for other in tx.items(&ItemFilter {
        plan: None,
        states: vec![ItemState::Done],
    })? {
        if other.id == item.id || other.repo.as_deref() != Some(repo) {
            continue;
        }
        if other.done_at.is_none_or(|d| d < since) {
            continue;
        }
        let Some(n) = other.pr_number else { continue };
        if let Some(f) = tx.fact(FactSource::Forge, &format!("pr:{repo}#{n}"))? {
            if f.snapshot.to_value()["base"].as_str() == Some(base) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Forces Lit every open item of `items` when the pull request of `f`, read in full, changes
/// a file of `stops` at its head: herd's own hold, made once for each head, so a hold the
/// owner lifted is not made again until the next push. A new hold raises a notice.
fn hard_stop(
    tx: &mut Tx<'_>,
    f: &herd_forge::PrFact,
    items: &[Item],
    stops: &[String],
) -> herd_store::Result<()> {
    if stops.is_empty() || f.snapshot["state"] != "open" || f.head.is_empty() {
        return Ok(());
    }
    let pr = LanePr::from_snapshot(&f.pr.short(), &f.snapshot);
    let Some(reason) = pr.hard_stop(stops) else {
        return Ok(());
    };
    let herd = Origin::herdd().actor;
    for it in items {
        if matches!(it.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        let made = tx.hold_lit_at_head(&it.id, HoldSource::HardStop, &herd, &reason, &f.head)?;
        if !matches!(made, Some((_, true))) {
            continue;
        }
        tx.append_event(
            EventDraft::new(EventKind::NoticeRaised)
                .subject(Subject {
                    plan: Some(it.plan_id.clone()),
                    item: Some(it.id.clone()),
                    session: None,
                })
                .field("kind", "hard_stop")
                .field(
                    "text",
                    format!(
                        "{} is forced Lit: {reason}. No lane's switch reaches it until you clear \
                         it on its panel",
                        it.id
                    ),
                ),
        )?;
    }
    Ok(())
}

/// Forces Lit every open item of `items` whose pull request, read at the head of `f`, went
/// past the band of the item's lane: a label above it, or more files or lines than it takes.
/// herd's own hold (source `band`), made once for each head, so the drop stays when the label
/// comes back inside the band, until the owner clears it. A label or a size herd hasn't read
/// keeps the item Lit without a hold (`LaneCfg::outside_band`). A new hold raises a notice.
fn band(
    tx: &mut Tx<'_>,
    f: &herd_forge::PrFact,
    items: &[Item],
    policy: Option<&herd_profile::files::PolicyToml>,
) -> herd_store::Result<()> {
    let Some(policy) = policy else {
        return Ok(());
    };
    if f.snapshot["state"] != "open" || f.head.is_empty() {
        return Ok(());
    }
    let pr = LanePr::from_snapshot(&f.pr.short(), &f.snapshot);
    let herd = Origin::herdd().actor;
    for it in items {
        if matches!(it.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        let item = herd_profile::files::LaneItem {
            plan: &it.plan_id,
            repo: it.repo.as_deref(),
            done_rule: it.done_rule,
            holds: &[],
            holds_unread: false,
            pr: Some(&pr),
        };
        let Some(reason) = policy
            .lane_of(&item)
            .and_then(|lane| lane.over_band(&pr, &policy.band_labels))
        else {
            continue;
        };
        let made = tx.hold_lit_at_head(&it.id, HoldSource::Band, &herd, &reason, &f.head)?;
        if !matches!(made, Some((_, true))) {
            continue;
        }
        tx.append_event(
            EventDraft::new(EventKind::NoticeRaised)
                .subject(Subject {
                    plan: Some(it.plan_id.clone()),
                    item: Some(it.id.clone()),
                    session: None,
                })
                .field("kind", "band")
                .field(
                    "text",
                    format!(
                        "{} is forced Lit: {reason}. No lane's switch reaches it until you clear \
                         it on its panel",
                        it.id
                    ),
                ),
        )?;
    }
    Ok(())
}

/// One answer into the store (one transaction).
fn apply(
    tx: &mut Tx<'_>,
    ans: &herd_forge::Answer,
    now: Ms,
    quiet_ms: i64,
    stops: &[String],
    lanes: Option<&herd_profile::files::PolicyToml>,
    breakers: &crate::breakers::PrCfg,
) -> herd_store::Result<()> {
    let open_all = tx.open_incidents()?;
    // Branch → PR for open PRs, to find the PR an item's worker opened.
    let mut by_branch: BTreeMap<(String, String), i64> = BTreeMap::new();
    for f in &ans.facts {
        let s = &f.snapshot;
        if s["state"] == "open" {
            if let Some(b) = s["branch"].as_str() {
                by_branch.insert((f.pr.repo(), b.to_string()), f.pr.number);
            }
        }
    }
    for item in tx.items(&ItemFilter {
        plan: None,
        states: vec![
            ItemState::Running,
            ItemState::Draft,
            ItemState::Blocked,
            ItemState::Ready,
        ],
    })? {
        if item.pr_number.is_some() {
            continue;
        }
        let (Some(repo), Some(branch)) = (&item.repo, &item.branch) else {
            continue;
        };
        if let Some(n) = by_branch.get(&(repo.clone(), branch.clone())) {
            tx.set_item(
                &item.id,
                ItemPatch {
                    pr_number: Some(Some(*n)),
                    ..ItemPatch::default()
                },
            )?;
        }
    }
    for f in &ans.facts {
        let subject = f.pr.subject();
        let items = tracking(tx, &f.pr)?;
        let about = match items.first() {
            Some(i) => Subject {
                plan: Some(i.plan_id.clone()),
                item: Some(i.id.clone()),
                session: None,
            },
            None => Subject::default(),
        };
        let stored = tx.put_fact(
            FactSource::Forge,
            &subject,
            &f.head,
            &f.snapshot,
            EventDraft::new(EventKind::FactChanged).subject(about.clone()),
        )?;
        // herd watched this pull request merge: what it had stored said open, and this read
        // says merged. One it never read open, or already knew as merged (an item recorded
        // on an old pull request), was merged before herd looked.
        let was_open = match &stored {
            FactOutcome::Changed {
                previous: Some(p), ..
            } => p.snapshot.to_value()["state"] == "open",
            _ => false,
        };
        hard_stop(tx, f, &items, stops)?;
        band(tx, f, &items, lanes)?;
        // The owner's PRs no item tracks get their episodes too, with no item: when a PR
        // session later starts on one, the episode it starts for is already open and nudges
        // nobody (rules.rs); a new head is a new episode, about the item by then.
        let snap = &f.snapshot;
        let base = snap["base"].as_str().unwrap_or_default();
        let casc = match items.first() {
            Some(item) => snap["behind"] == true && cascade(tx, item, &f.pr.repo(), base)?,
            None => false,
        };
        let eps = episodes(snap, now, quiet_ms, casc);
        let mut ci_opened = false;
        for ep in &eps {
            let opened = tx.open_incident(
                ep.kind,
                &subject,
                &ep.head,
                about.clone(),
                IncidentSource::Herd,
            )?;
            ci_opened |= ep.kind == IncidentKind::PrCiFailed && opened.is_some();
            match ep.kind {
                IncidentKind::PrMerged | IncidentKind::PrClosed => {
                    if let Some(i) = &opened {
                        tx.close_incident(i.id)?;
                    }
                }
                _ => {}
            }
        }
        // Episodes the snapshot no longer holds end (a new head, checks green, no conflict…).
        for i in open_all.iter().filter(|i| i.subject == subject) {
            let Ok(kind) = IncidentKind::parse(&i.kind) else {
                continue;
            };
            if !PR_KINDS.contains(&kind) {
                continue;
            }
            if !eps.iter().any(|e| e.kind == kind && e.head == i.head) {
                tx.close_incident(i.id)?;
            }
        }
        // A new read of the pull request tells the breakers about loops and what a new head
        // brings; any read, about the branch it merges into (breakers.rs).
        if let FactOutcome::Changed { previous, .. } = &stored {
            let before = previous.as_ref().map(|p| p.snapshot.to_value());
            crate::breakers::on_pr(tx, f, &items, before.as_ref(), ci_opened, breakers)?;
        }
        crate::breakers::on_base(tx, f, &items, breakers)?;
        match snap["state"].as_str() {
            Some("merged") => {
                let sha = snap["merged_sha"].as_str().unwrap_or(&f.head).to_string();
                for it in items.iter().filter(|i| i.done_rule == DoneRule::PrMerged) {
                    if matches!(it.state, ItemState::Done | ItemState::Closed) {
                        continue;
                    }
                    let before: BTreeSet<String> = tx.startable(&it.plan_id)?.into_iter().collect();
                    tx.transition_item(
                        &it.id,
                        ItemState::Done,
                        if was_open {
                            PR_MERGED
                        } else {
                            PR_ALREADY_MERGED
                        },
                        TransitionData {
                            base_sha: None,
                            done_ref: Some(sha.clone()),
                        },
                    )?;
                    let after: Vec<String> = tx
                        .startable(&it.plan_id)?
                        .into_iter()
                        .filter(|s| !before.contains(s))
                        .collect();
                    if !after.is_empty() && it.plan_id != "adhoc" {
                        let head = tx.head()?.seq.to_string();
                        let plan = it.plan_id.clone();
                        if let Some(inc) = tx.open_incident(
                            IncidentKind::PlanBatchDone,
                            &format!("plan:{plan}"),
                            &head,
                            Subject {
                                plan: Some(plan.clone()),
                                item: None,
                                session: None,
                            },
                            IncidentSource::Herd,
                        )? {
                            tx.close_incident(inc.id)?;
                        }
                    }
                }
            }
            Some("closed") => {
                for it in &items {
                    if matches!(it.state, ItemState::Done | ItemState::Closed) {
                        continue;
                    }
                    tx.transition_item(
                        &it.id,
                        ItemState::Closed,
                        "pr closed",
                        TransitionData::default(),
                    )?;
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .subject(Subject {
                                plan: Some(it.plan_id.clone()),
                                item: Some(it.id.clone()),
                                session: None,
                            })
                            .field("kind", "pr_closed")
                            .field(
                                "text",
                                format!(
                                    "{} was closed without merging, so item {} is closed",
                                    f.pr.short(),
                                    it.id
                                ),
                            ),
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The forge snapshot of an item's PR, when the forge read one.
pub(crate) fn pr_fact(
    v: &herd_store::View<'_>,
    item: &Item,
) -> herd_store::Result<Option<(PrRef, Value, Ms)>> {
    let Some(pr) = item
        .repo
        .as_deref()
        .and_then(|r| PrRef::new(r, item.pr_number?))
    else {
        return Ok(None);
    };
    Ok(v.fact(FactSource::Forge, &pr.subject())?
        .map(|f| (pr, f.snapshot.to_value(), f.fetched_at)))
}

/// Reads `prs` now, whatever the age of their facts (the ready gate, `pr.merge`): what they
/// decide on is the head GitHub has now, not the one a recent poll saw. Err: the forge is
/// off, does not read the owner of one of them (`[forge].owners`), or GitHub did not return
/// one of them.
pub(crate) async fn read_now(shared: &Arc<Shared>, prs: Vec<PrRef>) -> Result<(), String> {
    let cfg = config(shared)?;
    if let Some(p) = prs.iter().find(|p| !cfg.owners.contains(&p.owner)) {
        return Err(format!(
            "[forge].owners does not name {}, so herd does not read {}",
            p.owner,
            p.short()
        ));
    }
    let since = shared.now();
    read(shared, &cfg, Some(prs.clone())).await?;
    let subjects: Vec<String> = prs.iter().map(PrRef::subject).collect();
    let missing = shared
        .store
        .read(move |v| {
            for s in &subjects {
                if v.fact(FactSource::Forge, s)?
                    .is_none_or(|f| f.fetched_at < since)
                {
                    return Ok::<_, herd_store::Error>(Some(s.clone()));
                }
            }
            Ok(None)
        })
        .await
        .unwrap_or_else(|_| Some("the store".into()));
    match missing {
        Some(s) => Err(format!(
            "GitHub did not return {}",
            s.trim_start_matches("pr:")
        )),
        None => Ok(()),
    }
}

/// Reads `prs` now when their facts are missing or older than `facts_max_age_s`
/// (`pr_session.start`). Err: the forge is off or the read failed.
pub(crate) async fn ensure_fresh(shared: &Arc<Shared>, prs: Vec<PrRef>) -> Result<(), String> {
    let cfg = config(shared)?;
    let now = shared.now();
    let max_age = cfg.max_age_ms;
    let subjects: Vec<String> = prs.iter().map(PrRef::subject).collect();
    let stale = shared
        .store
        .read(move |v| {
            let mut stale = false;
            for s in &subjects {
                match v.fact(FactSource::Forge, s)? {
                    Some(f) if now - f.fetched_at <= max_age => {}
                    _ => stale = true,
                }
            }
            Ok::<_, herd_store::Error>(stale)
        })
        .await
        .unwrap_or(true);
    if !stale {
        return Ok(());
    }
    read(shared, &cfg, Some(prs)).await
}

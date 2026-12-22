//! Lane grades (profile.md section 3, "`[grades]`"): how each lane's work went over its last
//! runs, held to the owner's bar. A lane below the bar that is switched loses its switch; a
//! lane that meets it gets one card. Nothing here raises a level or sets a light darker.
//!
//! A run is an item of the lane that is `done` or `closed` and that a reviewer gave at least
//! one counted verdict (agents.md, "An independent review"). Its lane is the one it is in
//! now, and it counts from the event that finished it. Of a lane's runs the newest
//! [`GRADE_WINDOW`] are graded:
//!
//! - passed: the first counted verdict of a reviewer was `merge`, which with X3's evidence
//!   rule means every "Done when" bullet had a passing row;
//! - false positive: the owner gave a counted `fix` for a head a reviewer had passed;
//! - override: the owner dismissed a command about the item that herd, a rule or a session
//!   filed, forced the item Lit, or took over one of its sessions;
//! - revert: a commit on the base branch reverted the item's merged pull request
//!   (`crate::reverts`). A reverted run is a false positive too.
//!
//! Every one of these is read from herd's own event log. Only the revert notice comes from
//! GitHub, which the forge's poll reads.

use std::collections::BTreeMap;
use std::sync::Arc;

use herd_profile::files::{GradeCounts, GradeStanding, GradesCfg, PolicyToml, GRADE_WINDOW};
use herd_profile::ActiveProfile;
use herd_protocol::{ActorKind, EventKind, ItemState, Light, Ms, Role};
use herd_store::model::{
    CommandStatus, Event, EventDraft, ItemFilter, Origin, SessionFilter, Subject,
};
use serde_json::{json, Value};

use crate::lanes::Lanes;
use crate::state::Shared;

/// How many of a lane's newest commands in shadow its summary covers.
const SHADOW_WINDOW: usize = GRADE_WINDOW;

/// One lane's grade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Grade {
    pub(crate) lane: String,
    /// The window's counts.
    pub(crate) counts: GradeCounts,
    pub(crate) standing: GradeStanding,
    /// How many of the lane's items are `done`: what the audit counts.
    pub(crate) done: u32,
    /// The items of the window's runs, newest first.
    pub(crate) runs: Vec<String>,
}

impl Grade {
    /// One sentence on where the lane stands.
    pub(crate) fn why(&self, bar: &GradesCfg) -> String {
        let c = &self.counts;
        match &self.standing {
            GradeStanding::Few => format!(
                "lane {} has {} graded {}; herd grades a lane from {}",
                self.lane,
                c.runs,
                if c.runs == 1 { "run" } else { "runs" },
                bar.runs
            ),
            GradeStanding::Meets => format!(
                "lane {} meets the bar over its last {} runs: independent review passed {} \
                 ({}%), {} false {} ({}%{}), {} {} ({}%)",
                self.lane,
                c.runs,
                c.passed,
                pct(c.passed, c.runs),
                c.false_positives,
                if c.false_positives == 1 {
                    "positive"
                } else {
                    "positives"
                },
                pct(c.false_positives, c.runs),
                herd_profile::files::reverted_words(c.reverts),
                c.overrides,
                if c.overrides == 1 {
                    "override"
                } else {
                    "overrides"
                },
                pct(c.overrides, c.runs),
            ),
            GradeStanding::Below(short) => format!(
                "lane {} is below the bar over its last {} runs: {}",
                self.lane,
                c.runs,
                short.join("; ")
            ),
        }
    }

    /// The lane's `grade` on the wire (`policy.show`).
    pub(crate) fn wire(&self, bar: &GradesCfg) -> Value {
        json!({
            "runs": self.counts.runs,
            "passed": self.counts.passed,
            "false_positives": self.counts.false_positives,
            "overrides": self.counts.overrides,
            "reverts": self.counts.reverts,
            "standing": self.standing.as_str(),
            "why": self.why(bar),
            "done": self.done,
        })
    }
}

fn pct(n: u32, of: u32) -> u32 {
    herd_profile::files::percent(n, of)
}

/// What one finished item counts for, when it is a run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Run {
    /// The seq of the event that finished it.
    finished: i64,
    passed: bool,
    false_positive: bool,
    overridden: bool,
    /// A commit on its base branch reverted its merged pull request.
    reverted: bool,
}

/// The acknowledged policy, when it grades lanes: it has `[grades]` and a lane.
pub(crate) fn graded(profile: &ActiveProfile) -> Option<(&PolicyToml, GradesCfg)> {
    let p = profile
        .policy
        .as_ref()
        .filter(|p| profile.acked && !p.lane.is_empty())?;
    Some((p, p.grades?))
}

/// The bar on the wire (`policy.show`'s `grades`), while the acknowledged policy has one.
pub(crate) fn bar_wire(profile: &ActiveProfile) -> Option<Value> {
    let (_, g) = graded(profile)?;
    Some(json!({
        "runs": g.runs,
        "pass": g.pass,
        "false_positives": g.false_positives,
        "overrides": g.overrides,
        "audit": g.audit,
        "window": GRADE_WINDOW,
    }))
}

/// Every lane's grade, in file order. Empty while the acknowledged policy grades no lane.
pub(crate) fn read(
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
    now: Ms,
) -> herd_store::Result<Vec<Grade>> {
    let Some((policy, bar)) = graded(profile) else {
        return Ok(Vec::new());
    };
    let lanes = Lanes::read(profile, v, now)?;
    let finished = v.items(&ItemFilter {
        states: vec![ItemState::Done, ItemState::Closed],
        ..ItemFilter::default()
    })?;
    let reviewers: std::collections::BTreeSet<String> = v
        .sessions(&SessionFilter::default())?
        .into_iter()
        .filter(|s| s.role.as_deref() == Some(Role::Reviewer.as_str()))
        .map(|s| s.id)
        .collect();
    let mut trails: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    for e in v.graded_events()? {
        if let Some(item) = e.item_id.clone() {
            trails.entry(item).or_default().push(e);
        }
    }
    let mut runs: BTreeMap<String, Vec<(Run, String)>> = BTreeMap::new();
    let mut done: BTreeMap<String, u32> = BTreeMap::new();
    for item in &finished {
        let Some(lane) = lanes.name_of(item) else {
            continue;
        };
        if item.state == ItemState::Done {
            *done.entry(lane.clone()).or_default() += 1;
        }
        let trail = trails.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(run) = run_of(v, trail, &reviewers)? {
            runs.entry(lane).or_default().push((run, item.id.clone()));
        }
    }
    let mut out = Vec::new();
    for lane in &policy.lane {
        let mut list = runs.remove(&lane.name).unwrap_or_default();
        list.sort_by_key(|a| std::cmp::Reverse(a.0.finished));
        list.truncate(GRADE_WINDOW);
        let count = |f: fn(&Run) -> bool| list.iter().filter(|(r, _)| f(r)).count() as u32;
        let counts = GradeCounts {
            runs: list.len() as u32,
            passed: count(|r| r.passed),
            false_positives: count(|r| r.false_positive || r.reverted),
            overrides: count(|r| r.overridden),
            reverts: count(|r| r.reverted),
        };
        out.push(Grade {
            lane: lane.name.clone(),
            standing: bar.judge(&counts),
            counts,
            done: done.get(&lane.name).copied().unwrap_or(0),
            runs: list.into_iter().map(|(_, id)| id).collect(),
        });
    }
    Ok(out)
}

/// The run a finished item's trail makes, oldest event first; `None` when no reviewer gave
/// it a counted verdict, or herd has no event that finished it.
fn run_of(
    v: &herd_store::View<'_>,
    trail: &[Event],
    reviewers: &std::collections::BTreeSet<String>,
) -> herd_store::Result<Option<Run>> {
    let payload = |e: &Event| e.payload.to_value();
    let finished = trail
        .iter()
        .filter(|e| e.kind == EventKind::ItemState.as_str())
        .filter(|e| matches!(payload(e)["to"].as_str(), Some("done" | "closed")))
        .map(|e| e.seq)
        .next_back();
    // A verdict counts for a run only when it was for the head the item had then.
    let verdicts: Vec<(&Event, Value)> = trail
        .iter()
        .filter(|e| e.kind == EventKind::ItemVerdict.as_str())
        .map(|e| (e, payload(e)))
        .filter(|(_, p)| p["counted"] == true)
        .collect();
    let by_reviewer =
        |e: &Event| e.actor_kind == ActorKind::Session.as_str() && reviewers.contains(&e.actor_id);
    let owners = |e: &Event| e.actor_kind == ActorKind::Owner.as_str();
    let Some((_, first)) = verdicts.iter().find(|(e, _)| by_reviewer(e)) else {
        return Ok(None);
    };
    let Some(finished) = finished else {
        return Ok(None);
    };
    let passed = first["verdict"] == "merge";
    // The owner's `fix` for a head a reviewer had passed before it.
    let same =
        |a: &str, b: &str| !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a));
    let false_positive = verdicts.iter().enumerate().any(|(i, (e, p))| {
        owners(e)
            && p["verdict"] == "fix"
            && verdicts[..i].iter().any(|(r, rp)| {
                by_reviewer(r)
                    && rp["verdict"] == "merge"
                    && same(
                        rp["sha"].as_str().unwrap_or_default(),
                        p["sha"].as_str().unwrap_or_default(),
                    )
            })
    });
    let mut overridden = false;
    for e in trail.iter().filter(|e| owners(e)) {
        let p = payload(e);
        overridden |= match e.kind.as_str() {
            // The owner dismissed a command herd, a rule or a session filed.
            "cmd.finished" if p["status"] == CommandStatus::Dismissed.as_str() => {
                match p["command"].as_str() {
                    Some(id) => v
                        .command(id)?
                        .is_some_and(|c| !matches!(c.actor_kind.as_str(), "owner" | "local")),
                    None => false,
                }
            }
            _ => false,
        };
    }
    // Holds and take-overs name the owner in `by`, whoever's transaction made them.
    for e in trail {
        let p = payload(e);
        let by_owner = p["by"]["kind"] == ActorKind::Owner.as_str();
        overridden |= match e.kind.as_str() {
            "policy.tightened" => p["what"] == "lit" && p["source"] == "force" && by_owner,
            "session.taken_over" => by_owner,
            // The owner closed the item by hand (`item.close`, on the board or from a shell):
            // the lane's work was dropped, whatever the reviewer said of it.
            "item.state" => p["to"] == "closed" && by_hand(e),
            _ => false,
        };
    }
    // herd found a commit that reverted the item's merged pull request.
    let reverted = trail.iter().any(|e| {
        e.kind == EventKind::NoticeRaised.as_str() && payload(e)["kind"] == crate::reverts::KIND
    });
    Ok(Some(Run {
        finished,
        passed,
        false_positive,
        overridden,
        reverted,
    }))
}

/// An event the owner made by hand: on the board, or from a shell. Only these two close an
/// item with `item.close`; a closed pull request or a Linear issue closes one as herdd.
fn by_hand(e: &Event) -> bool {
    e.actor_kind == ActorKind::Owner.as_str() || e.actor_kind == ActorKind::Local.as_str()
}

/// What the owner did with the lane's newest commands that dark would have run by itself:
/// `policy.show`'s `shadow` of each lane with `shadow = true`.
pub(crate) fn shadow(
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
) -> herd_store::Result<BTreeMap<String, Value>> {
    let Some(p) = profile
        .policy
        .as_ref()
        .filter(|p| profile.acked && p.lane.iter().any(|l| l.shadow))
    else {
        return Ok(BTreeMap::new());
    };
    let mut tally: BTreeMap<String, [u32; 4]> = p
        .lane
        .iter()
        .filter(|l| l.shadow)
        .map(|l| (l.name.clone(), [0; 4]))
        .collect();
    for c in v.commands_in_shadow(SHADOW_WINDOW * tally.len() * 4)? {
        let trace = c
            .trace
            .as_ref()
            .map(|t| t.to_value())
            .unwrap_or(Value::Null);
        let Some(layer) = trace
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["layer"] == "shadow" && l["run"] == true)
        else {
            continue;
        };
        let Some(t) = layer["lane"].as_str().and_then(|l| tally.get_mut(l)) else {
            continue;
        };
        if t[0] as usize >= SHADOW_WINDOW {
            continue;
        }
        t[0] += 1;
        let owner_ran = c.approved_by.as_deref() == Some("owner");
        // Dismissed by the owner, not withdrawn by herd: the owner's `cmd.finished`.
        let dismissed = c.status == CommandStatus::Dismissed
            && match c.item_id.as_deref() {
                Some(item) => v.ended_by_owner(item, &c.id)?,
                None => false,
            };
        if owner_ran {
            t[1] += 1;
        } else if dismissed {
            t[2] += 1;
        } else if c.status == CommandStatus::Suggested {
            t[3] += 1;
        }
    }
    Ok(tally
        .into_iter()
        .map(|(lane, [n, ran, dismissed, waiting])| {
            (
                lane,
                json!({"would_run": n, "approved": ran, "dismissed": dismissed,
                       "waiting": waiting}),
            )
        })
        .collect())
}

/// Adds each lane's `grade` and, in shadow, its `shadow` to `policy.show`'s `lanes`.
pub(crate) fn annotate(
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
    now: Ms,
    lanes: &mut Option<Value>,
) -> herd_store::Result<()> {
    let Some(list) = lanes.as_mut().and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let bar = graded(profile).map(|(_, b)| b);
    let grades = read(profile, v, now)?;
    let mut shadows = shadow(profile, v)?;
    for lane in list.iter_mut() {
        let Some(name) = lane["name"].as_str().map(str::to_string) else {
            continue;
        };
        if let (Some(bar), Some(g)) = (bar, grades.iter().find(|g| g.lane == name)) {
            lane["grade"] = g.wire(&bar);
        }
        if let Some(s) = shadows.remove(&name) {
            lane["shadow"] = s;
        }
    }
    Ok(())
}

/// The counters that remember what herd last told the owner of a lane's grades: one row
/// each time, its window the time it told (data.md section 3).
fn meets_counter(lane: &str) -> String {
    format!("grades-meets:{lane}")
}
fn below_counter(lane: &str) -> String {
    format!("grades-below:{lane}")
}

pub(crate) async fn run(shared: Arc<Shared>) {
    // What the last look saw: the newest event and the profile. Grades change only with an
    // event or a new profile, so a look that would see the same does nothing.
    let mut last: Option<(i64, usize)> = None;
    loop {
        tokio::time::sleep(shared.timings.grades_scan).await;
        let profile = shared.profile();
        if graded(&profile).is_none() {
            last = None;
            continue;
        }
        let head = shared
            .store
            .read(|v| Ok::<_, herd_store::Error>(v.head()?.seq))
            .await;
        let Ok(head) = head else { continue };
        let seen = (head, Arc::as_ptr(&profile) as usize);
        if last == Some(seen) {
            continue;
        }
        if pass(&shared, profile).await.is_ok() {
            last = Some(seen);
        }
    }
}

/// One look at every lane: a switched lane below the bar is set Lit, with one notice; a lane
/// that meets the bar and is lighter than its darkest table gets one card, until it falls
/// below the bar again.
pub(crate) async fn pass(
    shared: &Arc<Shared>,
    profile: Arc<ActiveProfile>,
) -> Result<(), herd_store::Error> {
    let now = shared.now();
    shared
        .store
        .write(Origin::herdd(), move |tx| {
            let Some((policy, bar)) = graded(&profile) else {
                return Ok(());
            };
            let grades = read(&profile, tx, now)?;
            let switches: Vec<herd_store::model::Grant> = tx
                .live_grants(now)?
                .into_iter()
                .filter(|g| g.is_switch())
                .collect();
            for g in &grades {
                let mine: Vec<&herd_store::model::Grant> = switches
                    .iter()
                    .filter(|s| s.switch().is_some_and(|(lane, _)| lane == g.lane))
                    .collect();
                // The darkest light the lane has a table for, which a card names, and whether
                // the lane is lighter than that now.
                let earned = policy.lane_named(&g.lane).and_then(|l| {
                    match (l.dark.is_empty(), l.dim.is_empty()) {
                        (false, _) => Some(Light::Dark),
                        (true, false) => Some(Light::Dim),
                        (true, true) => None,
                    }
                });
                let light = mine.iter().filter_map(|s| s.switch().map(|(_, l)| l)).max();
                let lighter = earned.filter(|e| light.is_none_or(|l| l < *e));
                let told = |name: String| -> herd_store::Result<i64> {
                    Ok(tx.counter_latest(&name)?.map_or(0, |(at, _)| at))
                };
                let told_meets = told(meets_counter(&g.lane))? > told(below_counter(&g.lane))?;
                // The light a card that the lane meets the bar offers to set.
                let mut offer = None;
                let (counter, text, ended) = match (&g.standing, mine.is_empty()) {
                    (GradeStanding::Below(_), false) => {
                        let mut ended = Vec::new();
                        let mut lights = Vec::new();
                        for s in &mine {
                            if tx.end_grant(&s.id, "demoted")? {
                                ended.push(s.id.clone());
                                if let Some((_, l)) = s.switch() {
                                    lights.push(l.as_str());
                                }
                            }
                        }
                        lights.sort();
                        lights.dedup();
                        let text = format!(
                            "Lane {} is Lit again: {}. herd ended its {} switch, and ends any \
                             switch of it while its grades stay below the bar [grades] sets",
                            g.lane,
                            strip_lane(&g.why(&bar), &g.lane),
                            lights.join(" and ")
                        );
                        (below_counter(&g.lane), text, Some(ended))
                    }
                    (GradeStanding::Below(_), true) if told_meets => (
                        below_counter(&g.lane),
                        format!(
                            "Lane {} no longer meets the bar: {}",
                            g.lane,
                            strip_lane(&g.why(&bar), &g.lane)
                        ),
                        None,
                    ),
                    (GradeStanding::Meets, _) if !told_meets => {
                        let Some(to) = lighter else { continue };
                        offer = Some(to);
                        (
                            meets_counter(&g.lane),
                            format!(
                                "Lane {} has earned a darker light: it {}. herd changes nothing: \
                                 set its light with the button here, under Settings, Autopilot, \
                                 Lanes, or with herd lane {} {} --until HH:MM",
                                g.lane,
                                g.why(&bar)
                                    .strip_prefix(&format!("lane {} ", g.lane))
                                    .unwrap_or_default(),
                                g.lane,
                                to.as_str()
                            ),
                            None,
                        )
                    }
                    _ => continue,
                };
                tx.count(&counter, now)?;
                let mut draft = EventDraft::new(EventKind::NoticeRaised)
                    .subject(Subject::none())
                    .field("kind", "grades")
                    .field("lane", g.lane.as_str())
                    .field("standing", g.standing.as_str())
                    .field("text", text);
                if let Some(ended) = ended {
                    draft = draft.field("ended", json!(ended));
                }
                if let Some(to) = offer {
                    draft = draft.field("light", to.as_str());
                }
                tx.append_event(draft)?;
            }
            Ok(())
        })
        .await
}

/// `why` without its leading "lane NAME is " or "lane NAME ", for a sentence that names the
/// lane already.
fn strip_lane(why: &str, lane: &str) -> String {
    let head = format!("lane {lane} is ");
    why.strip_prefix(&head)
        .or_else(|| why.strip_prefix(&format!("lane {lane} ")))
        .unwrap_or(why)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use herd_profile::files::parse_policy;
    use herd_protocol::{Channel, CommandKind, DoneRule, Verdict};
    use herd_store::model::{
        Actor, Decided, FactSource, HoldSource, NewCommand, NewItem, NewPlan, NewSession,
    };
    use herd_store::{OpenOptions, Store};

    const POLICY: &str = r#"schema = 0

[grades]
runs = 3
audit = 0

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

    fn profile() -> ActiveProfile {
        ActiveProfile {
            acked: true,
            policy: Some(parse_policy(POLICY).unwrap()),
            ..ActiveProfile::defaults("example")
        }
    }

    struct Rig {
        /// The scratch directory, removed when the rig goes.
        _dir: Box<dyn std::any::Any>,
        store: Store,
        reviewer: String,
        n: u32,
    }

    /// Who gives a verdict.
    #[derive(Clone, Copy)]
    enum By {
        Reviewer,
        Owner,
    }

    impl Rig {
        fn new() -> Rig {
            let dir = herd_testkit::test_dir();
            let (store, _) = Store::open(OpenOptions::new(
                dir.path().join("herd.db"),
                "7f3a9c21",
                "example",
            ))
            .unwrap();
            let reviewer = store
                .write(Origin::owner(), |tx| {
                    tx.create_plan(
                        NewPlan::new("demo", "Demo plan"),
                        EventDraft::new(EventKind::PlanRegistered),
                    )?;
                    tx.create_session(NewSession::new("claude", Some(Role::Reviewer)))
                })
                .wait()
                .unwrap()
                .id;
            Rig {
                _dir: Box::new(dir),
                store,
                reviewer,
                n: 0,
            }
        }

        /// A ready item of `repo` whose branch is at a head of its own; its id and head.
        fn ready(&mut self, repo: &str) -> (String, String) {
            self.n += 1;
            let key = format!("i{}", self.n);
            let head = format!("{:07x}", 0xabc_0000 + self.n);
            let (repo, h) = (repo.to_string(), head.clone());
            let id = self
                .store
                .write(Origin::herdd(), move |tx| {
                    let mut new = NewItem::new("demo", key.as_str(), DoneRule::PrMerged);
                    new.repo = Some(repo.clone());
                    new.branch = Some(key.clone());
                    let item = tx.create_item(new)?;
                    tx.put_fact(
                        FactSource::Git,
                        &format!("ref:{repo}@{key}"),
                        &h,
                        &json!({"head": h}),
                        EventDraft::new(EventKind::FactChanged),
                    )?;
                    tx.transition_item(&item.id, ItemState::Running, "t", Default::default())?;
                    tx.transition_item(&item.id, ItemState::Ready, "t", Default::default())?;
                    Ok::<_, herd_store::Error>(item.id)
                })
                .wait()
                .unwrap();
            (id, head)
        }

        fn verdict(&self, item: &str, by: By, v: Verdict, sha: &str) {
            let origin = match by {
                By::Reviewer => Origin::session(self.reviewer.as_str(), Channel::Socket),
                By::Owner => Origin::owner(),
            };
            let (item, sha) = (item.to_string(), sha.to_string());
            self.store
                .write(origin, move |tx| {
                    tx.item_verdict(&item, v, &sha, None).map(drop)
                })
                .wait()
                .unwrap();
        }

        /// Moves the item to `to` (done or closed), as herd does when its pull request merges
        /// or closes.
        fn finish(&self, item: &str, to: ItemState) {
            self.finish_as(item, to, Origin::herdd());
        }

        /// Moves the item to `to` as `origin`.
        fn finish_as(&self, item: &str, to: ItemState, origin: Origin) {
            let item = item.to_string();
            self.store
                .write(origin, move |tx| {
                    // A fix verdict sent it back to draft; done and closed are from anywhere.
                    tx.transition_item(&item, to, "t", Default::default())
                        .map(drop)
                })
                .wait()
                .unwrap();
        }

        /// A finished run of `repo`: the reviewer's first verdict, then `then` on it.
        fn run(
            &mut self,
            repo: &str,
            first: Verdict,
            then: impl FnOnce(&Rig, &str, &str),
        ) -> String {
            let (id, head) = self.ready(repo);
            self.verdict(&id, By::Reviewer, first, &head);
            then(self, &id, &head);
            self.finish(&id, ItemState::Done);
            id
        }

        fn grades(&self) -> Vec<Grade> {
            let p = profile();
            self.store
                .read(move |v| read(&p, v, i64::MAX / 2))
                .wait()
                .unwrap()
        }

        fn lane(&self, name: &str) -> Grade {
            self.grades().into_iter().find(|g| g.lane == name).unwrap()
        }
    }

    fn counts(runs: u32, passed: u32, false_positives: u32, overrides: u32) -> GradeCounts {
        GradeCounts {
            runs,
            passed,
            false_positives,
            overrides,
            reverts: 0,
        }
    }

    #[test]
    fn a_run_is_a_finished_item_a_reviewer_gave_a_counted_verdict() {
        let mut r = Rig::new();
        assert_eq!(r.lane("docs").counts, counts(0, 0, 0, 0));
        assert_eq!(r.lane("docs").standing, GradeStanding::Few);
        let a = r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        // Closed counts as well as done.
        let (b, head) = r.ready("example-org/docs");
        r.verdict(&b, By::Reviewer, Verdict::Merge, &head);
        r.finish(&b, ItemState::Closed);
        // Not runs: no reviewer verdict (only the owner's), a verdict for an older head (not
        // counted), and an item that is not finished.
        let (c, head) = r.ready("example-org/docs");
        r.verdict(&c, By::Owner, Verdict::Merge, &head);
        r.finish(&c, ItemState::Done);
        let (d, _) = r.ready("example-org/docs");
        r.verdict(&d, By::Reviewer, Verdict::Merge, "0000000");
        r.finish(&d, ItemState::Done);
        let (e, head) = r.ready("example-org/docs");
        r.verdict(&e, By::Reviewer, Verdict::Merge, &head);
        // Another lane's run is that lane's.
        r.run("example-org/app", Verdict::Merge, |_, _, _| {});
        let docs = r.lane("docs");
        assert_eq!(docs.counts, counts(2, 2, 0, 0));
        assert_eq!(docs.runs, [b, a], "newest first");
        assert_eq!(docs.done, 3, "a, c and d are done");
        assert_eq!(r.lane("app").counts, counts(1, 1, 0, 0));
    }

    #[test]
    fn a_revert_of_a_runs_merged_pull_request_counts_once_as_a_false_positive() {
        use herd_forge::{BaseCommit, BaseRef, PrRef};
        const MERGED: &str = "4f1c2b9a7d3e5f60718293a4b5c6d7e8f9a0b1c2";
        let mut r = Rig::new();
        // Three passed runs; the first two merged into main as example-org/docs#1 and #2.
        let a = r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        let b = r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        for (id, n, sha) in [(&a, 1, MERGED), (&b, 2, "b0b0b0b0b0")] {
            let id = id.clone();
            r.store
                .write(Origin::herdd(), move |tx| {
                    tx.set_item(
                        &id,
                        herd_store::model::ItemPatch {
                            pr_number: Some(Some(n)),
                            ..Default::default()
                        },
                    )?;
                    tx.put_fact(
                        FactSource::Forge,
                        &format!("pr:example-org/docs#{n}"),
                        "h",
                        &json!({"state": "merged", "base": "main", "merged_sha": sha}),
                        EventDraft::new(EventKind::FactChanged),
                    )
                    .map(drop)
                })
                .wait()
                .unwrap();
        }
        assert_eq!(r.lane("docs").standing, GradeStanding::Meets);
        let p = profile();
        let watch = r
            .store
            .read(move |v| crate::reverts::watched(&p, v, i64::MAX / 2))
            .wait()
            .unwrap();
        let main = BaseRef::of(&PrRef::new("example-org/docs", 1).unwrap(), "main");
        assert_eq!(crate::reverts::bases(&watch), std::slice::from_ref(&main));
        // Newest first: a revert of #1, #2's merge, an old commit that names #2 (older than
        // its merge, so not a revert of it), and #1's merge.
        let commit = |oid: &str, message: &str| BaseCommit {
            oid: oid.into(),
            message: message.into(),
        };
        let history = vec![(
            main,
            vec![
                commit(
                    "c3",
                    &format!("Revert \"Docs 1\"\n\nThis reverts commit {MERGED}."),
                ),
                commit("b0b0b0b0b0", "Docs 2 (#2)"),
                commit("c1", "Reverts example-org/docs#2"),
                commit(MERGED, "Docs 1 (#1)"),
            ],
        )];
        for _ in 0..2 {
            let (w, h) = (watch.clone(), history.clone());
            r.store
                .write(Origin::herdd(), move |tx| {
                    crate::reverts::record(tx, &w, &h, 1)
                })
                .wait()
                .unwrap();
        }
        let docs = r.lane("docs");
        assert_eq!(docs.counts.false_positives, 1, "{docs:?}");
        assert_eq!(docs.counts.reverts, 1, "{docs:?}");
        assert_eq!(docs.standing.as_str(), "below");
        assert!(
            docs.why(&profile().policy.unwrap().grades.unwrap())
                .contains("(33%, 1 reverted)"),
            "{}",
            docs.why(&profile().policy.unwrap().grades.unwrap())
        );
        // One notice, about a, and nothing left to watch for it.
        let notices: Vec<Event> = r
            .store
            .read(|v| v.graded_events())
            .wait()
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EventKind::NoticeRaised.as_str())
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].item_id.as_deref(), Some(a.as_str()));
        let p = notices[0].payload.to_value();
        assert_eq!(p["commit"], "c3");
        assert_eq!(p["pr"], "example-org/docs#1");
        let pr = profile();
        let left = r
            .store
            .read(move |v| crate::reverts::watched(&pr, v, i64::MAX / 2))
            .wait()
            .unwrap();
        assert_eq!(left.len(), 1, "only b is still watched");
    }

    #[test]
    fn each_measure_is_counted_from_the_log() {
        let mut r = Rig::new();
        // Passed: the reviewer's first counted verdict was merge.
        r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        // Not passed: the first was fix, even with a merge after it.
        r.run("example-org/docs", Verdict::Fix, |r, id, head| {
            r.verdict(id, By::Reviewer, Verdict::Merge, head);
        });
        // A false positive: the owner's counted fix for the head the reviewer passed.
        r.run("example-org/docs", Verdict::Merge, |r, id, head| {
            r.verdict(id, By::Owner, Verdict::Fix, &head[..7]);
        });
        // Not one: the owner's fix after the reviewer's own fix.
        r.run("example-org/docs", Verdict::Fix, |r, id, head| {
            r.verdict(id, By::Owner, Verdict::Fix, head);
        });
        let docs = r.lane("docs");
        assert_eq!(docs.counts, counts(4, 2, 1, 0));
        assert_eq!(docs.standing.as_str(), "below");
    }

    #[test]
    fn an_override_is_a_dismissal_a_forced_lit_or_a_take_over() {
        let mut r = Rig::new();
        // The owner dismissed a command herd filed about the item.
        r.run("example-org/docs", Verdict::Merge, |r, id, _| {
            let item = id.to_string();
            r.store
                .write(Origin::herdd(), move |tx| {
                    tx.submit_command(
                        NewCommand::new(
                            "c_herd_01",
                            CommandKind::NudgeContinue,
                            Decided::Suggested,
                        )
                        .subject(Subject::none().with_plan("demo").with_item(item.as_str()))
                        .level(herd_protocol::Level::Suggest)
                        .expires_at(i64::MAX / 4),
                    )
                    .map(drop)
                })
                .wait()
                .unwrap();
            r.store
                .write(Origin::owner(), |tx| {
                    tx.dismiss_command("c_herd_01").map(drop)
                })
                .wait()
                .unwrap();
        });
        // The owner dismissing a card of their own is no override.
        r.run("example-org/docs", Verdict::Merge, |r, id, _| {
            let item = id.to_string();
            r.store
                .write(Origin::owner(), move |tx| {
                    let _ = tx.submit_command(
                        NewCommand::new(
                            "c_mine_01",
                            CommandKind::NudgeContinue,
                            Decided::Suggested,
                        )
                        .subject(Subject::none().with_plan("demo").with_item(item.as_str()))
                        .level(herd_protocol::Level::Suggest)
                        .expires_at(i64::MAX / 4),
                    )?;
                    tx.dismiss_command("c_mine_01").map(drop)
                })
                .wait()
                .unwrap();
        });
        // The owner forced the item Lit.
        r.run("example-org/docs", Verdict::Merge, |r, id, _| {
            let item = id.to_string();
            r.store
                .write(Origin::owner(), move |tx| {
                    let owner = Actor {
                        kind: ActorKind::Owner,
                        id: String::new(),
                    };
                    tx.hold_lit(&item, HoldSource::Force, &owner, "mine")
                        .map(drop)
                })
                .wait()
                .unwrap();
        });
        // The owner took over one of its sessions.
        r.run("example-org/docs", Verdict::Merge, |r, id, _| {
            let item = id.to_string();
            r.store
                .write(Origin::owner(), move |tx| {
                    let mut new = NewSession::new("claude", Some(Role::Worker));
                    new.plan_id = Some("demo".into());
                    new.item_id = Some(item.clone());
                    let s = tx.create_session(new)?;
                    let owner = Actor {
                        kind: ActorKind::Owner,
                        id: String::new(),
                    };
                    tx.take_over(&s.id, &owner, None).map(drop)
                })
                .wait()
                .unwrap();
        });
        let docs = r.lane("docs");
        assert_eq!(docs.counts, counts(4, 4, 0, 3));
    }

    #[test]
    fn an_item_the_owner_closed_by_hand_is_an_override() {
        let mut r = Rig::new();
        // Closed on the board and from a shell: the owner dropped the work a reviewer passed.
        for origin in [Origin::owner(), Origin::local(Channel::Socket)] {
            let (id, head) = r.ready("example-org/docs");
            r.verdict(&id, By::Reviewer, Verdict::Merge, &head);
            r.finish_as(&id, ItemState::Closed, origin);
        }
        // Closed by herd, because its pull request closed: graded by its verdicts only.
        let (id, head) = r.ready("example-org/docs");
        r.verdict(&id, By::Reviewer, Verdict::Merge, &head);
        r.finish(&id, ItemState::Closed);
        assert_eq!(r.lane("docs").counts, counts(3, 3, 0, 2));
    }

    #[test]
    fn the_newest_runs_are_graded_by_when_they_finished() {
        let mut r = Rig::new();
        // Two failing runs, then a full window of passing ones.
        let (old, head) = r.ready("example-org/docs");
        r.verdict(&old, By::Reviewer, Verdict::Fix, &head);
        r.run("example-org/docs", Verdict::Fix, |_, _, _| {});
        for _ in 0..GRADE_WINDOW {
            r.run("example-org/docs", Verdict::Merge, |_, _, _| {});
        }
        let docs = r.lane("docs");
        assert_eq!(docs.counts, counts(30, 30, 0, 0));
        assert_eq!(docs.standing, GradeStanding::Meets);
        // An item that finishes now is the newest run, however old it is.
        r.finish(&old, ItemState::Done);
        let docs = r.lane("docs");
        assert_eq!(docs.counts, counts(30, 29, 0, 0));
        assert_eq!(docs.runs[0], old);
    }

    #[test]
    fn no_bar_grades_nothing() {
        let r = Rig::new();
        let mut p = profile();
        p.policy.as_mut().unwrap().grades = None;
        let none = r.store.read(move |v| read(&p, v, 0)).wait().unwrap();
        assert!(none.is_empty());
        let mut p = profile();
        p.acked = false;
        assert!(bar_wire(&p).is_none());
        assert_eq!(
            bar_wire(&profile()).unwrap(),
            json!({"runs": 3, "pass": 90, "false_positives": 5, "overrides": 10,
                   "audit": 0, "window": 30})
        );
    }

    #[test]
    fn the_why_names_what_falls_short() {
        let bar = GradesCfg::default();
        let g = |c: GradeCounts| Grade {
            lane: "docs".into(),
            standing: bar.judge(&c),
            counts: c,
            done: 0,
            runs: Vec::new(),
        };
        assert_eq!(
            g(counts(1, 1, 0, 0)).why(&bar),
            "lane docs has 1 graded run; herd grades a lane from 20"
        );
        assert_eq!(
            g(counts(20, 20, 0, 1)).why(&bar),
            "lane docs meets the bar over its last 20 runs: independent review passed 20 \
             (100%), 0 false positives (0%), 1 override (5%)"
        );
        assert_eq!(
            g(counts(20, 20, 0, 2)).why(&bar),
            "lane docs is below the bar over its last 20 runs: you overrode 2 of 20 runs \
             (10%), not fewer than 10%"
        );
    }
}

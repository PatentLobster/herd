//! The cost ledger (data.md section 3, "The cost ledger"; profile.md sections 2 and 3).
//!
//! Every `ledger_scan` herdd reads the transcript of each session herd started, by the
//! harness's own session id, from the folders `[transcripts]` names ([`crate::transcript`]),
//! and stores its tokens per model and local day. A file that did not change since the last
//! read is not read again; a session that ended a while before its last good read is settled
//! and not looked for again. What a session's files say replaces what the ledger held for it,
//! and a transcript that goes missing keeps what was read.
//!
//! Prices come from the owner's `[prices]` only: herd asks no service. A model the table
//! does not name is counted in tokens and shown as unpriced, never as free. A session herd
//! could not read is listed as not counted, with why.
//!
//! herd's own calls, the judge's and the supervisor's, cost what their programs report. They
//! are counted per local day in counters ([`Own`]), and a call that reports no cost is counted
//! as one of unknown cost, never as free. They are in the day's total and in their role, in no
//! lane, plan or item.
//!
//! With `[budget]` herdd then writes what each budgeted lane spent today, and with a `total`
//! what everything spent today (`lane_spend`, the row [`TOTAL_SPEND`]): the rows `decide()`
//! holds a start of new work on. It tells the owner once a day per lane, and for the total,
//! when it reaches `warn_percent` of its budget, when it reaches the budget, and when some of
//! the day's spend could not be counted. With an `item` budget it holds an item each time its
//! sessions spent another whole budget ([`item_holds`]), as a breaker holds it. Nothing here
//! touches a running session.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use herd_profile::files::{PolicyToml, PriceCfg, TranscriptsCfg, Usd};
use herd_profile::{schedule, ActiveProfile};
use herd_protocol::{EventKind, HoldSource, ItemState, Ms};
use herd_store::inject::LocalZone;
use herd_store::model::{
    EventDraft, Item, Json, LaneSpend, LedgerRead, LedgerRow, Origin, Session, SessionFilter,
    SessionState, Subject, TOTAL_SPEND,
};
use serde_json::{json, Value};

use crate::lanes::Lanes;
use crate::state::Shared;
use crate::supervisor;
use crate::transcript::{self, Miss, Seen, Tokens, Wanted};

const HOUR: Ms = 3_600_000;

/// How long after a session ended herd still reads its transcript: the harness may write
/// its last lines after herd saw the pane go.
const SETTLE: Ms = 10 * 60_000;

/// How long herd keeps looking for the transcript of an ended session it could not read.
const GIVE_UP: Ms = 24 * HOUR;

/// How long a session herd started may have no transcript before a budget notice says so:
/// a harness writes its file once the first prompt is in.
const FIRST_WRITE: Ms = 10 * 60_000;

/// The counters of the budget notices, one row a lane a local day (data.md section 3).
fn warn_counter(lane: &str) -> String {
    format!("budget-warn:{lane}")
}
fn over_counter(lane: &str) -> String {
    format!("budget-over:{lane}")
}
fn uncounted_counter(lane: &str) -> String {
    format!("budget-uncounted:{lane}")
}

/// A program herd runs itself and pays for. Each counts what its calls cost per local day, as
/// the program reported it, in `<role>-usd` (millionths of a dollar), and the calls that
/// reported no cost in `<role>-unpriced` (data.md section 3). `supervisor-usd` is the
/// supervisor's own meter too (supervisor.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Own {
    Judge,
    Supervisor,
}

impl Own {
    const ALL: [Own; 2] = [Own::Judge, Own::Supervisor];

    /// Its role in the ledger.
    pub(crate) fn role(self) -> &'static str {
        match self {
            Own::Judge => "judge",
            Own::Supervisor => "supervisor",
        }
    }

    /// The counter of what its calls cost.
    pub(crate) fn usd(self) -> &'static str {
        match self {
            Own::Judge => "judge-usd",
            Own::Supervisor => "supervisor-usd",
        }
    }

    /// The counter of its calls that reported no cost.
    fn unpriced(self) -> &'static str {
        match self {
            Own::Judge => "judge-unpriced",
            Own::Supervisor => "supervisor-unpriced",
        }
    }
}

/// Whether a call that ended with `error` ran the program: herd pays for nothing when it did
/// not ask (`no_pane`) or could not start the program (`argv0`, `spawn`, `log`).
pub(crate) fn ran(error: Option<&str>) -> bool {
    !matches!(error, Some("no_pane" | "argv0" | "spawn" | "log"))
}

/// Counts one call of `own` on the local day starting at `day`: what the program reported it
/// cost, in US dollars, or one call of unknown cost when it reported none. A call that did not
/// run the program ([`ran`]) is not counted.
pub(crate) fn count_call(
    tx: &mut herd_store::Tx<'_>,
    own: Own,
    day: Ms,
    ran: bool,
    cost_usd: Option<f64>,
) -> herd_store::Result<()> {
    if !ran {
        return Ok(());
    }
    match cost_usd {
        Some(c) => {
            let micros = (c * 1_000_000.0).round() as i64;
            if micros > 0 {
                tx.count_by(own.usd(), day, micros)?;
            }
        }
        None => {
            tx.count(own.unpriced(), day)?;
        }
    }
    Ok(())
}

pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        pass(&shared).await;
        tokio::time::sleep(shared.timings.ledger_scan).await;
    }
}

/// The local midnight `t` falls after.
fn day_of(zone: &Arc<dyn LocalZone>, t: Ms) -> Ms {
    schedule::latest_at(0, &[true; 7], t, &|x| zone.offset_s(x))
        .unwrap_or(t - t.rem_euclid(24 * HOUR))
}

/// One pass: reads what changed, then writes the lanes' spend and the notices.
pub(crate) async fn pass(shared: &Arc<Shared>) {
    let profile = shared.profile();
    let Some(cfg) = profile.profile.as_ref().filter(|_| profile.acked) else {
        return;
    };
    let transcripts = cfg.transcripts.clone();
    let reading = is_reading(&transcripts);
    let budgeted = profile.policy.as_ref().is_some_and(|p| {
        budgets(p).next().is_some()
            || p.budget
                .as_ref()
                .is_some_and(|b| b.total.is_some() || b.item.is_some())
    });
    // No folder and no budget: the ledger is off and stays as it was.
    if !reading && !budgeted {
        return;
    }
    let now = shared.now();
    let zone = shared.zone.clone();
    let today = day_of(&zone, now);
    let until = day_of(&zone, today + 36 * HOUR);
    let found = shared
        .store
        .read(|v| {
            Ok::<_, herd_store::Error>((v.sessions(&SessionFilter::default())?, v.ledger_reads()?))
        })
        .await;
    let Ok((sessions, reads)) = found else {
        return;
    };
    let mut reads: BTreeMap<String, LedgerRead> = reads
        .into_iter()
        .map(|r| (r.session_id.clone(), r))
        .collect();
    let todo: Vec<(Session, Option<LedgerRead>)> = sessions
        .into_iter()
        .filter(|s| s.role.is_some())
        .map(|s| {
            let prev = reads.remove(&s.id);
            (s, prev)
        })
        .filter(|(s, prev)| reading && !settled(s, prev.as_ref()))
        .collect();
    let looked = tokio::task::spawn_blocking(move || {
        todo.iter()
            .filter_map(|(s, prev)| look(s, prev.as_ref(), &transcripts, &zone, now))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    if looked.is_empty() && !budgeted {
        return;
    }
    let p = profile.clone();
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            for (read, rows) in &looked {
                tx.put_ledger(read, rows.as_deref())?;
            }
            let t = Tally::read(tx, &p, today, now)?;
            let Some(policy) = p.policy.as_ref() else {
                return tx.put_lane_spend(&[]);
            };
            let row = |lane: &str, micros: u64| LaneSpend {
                lane: lane.to_string(),
                day: today,
                until,
                micros: micros as i64,
                read_at: now,
            };
            let mut spend: Vec<LaneSpend> = budgets(policy)
                .map(|(lane, _)| row(lane, t.lanes.get(lane).map_or(0, |s| s.today)))
                .collect();
            if policy.budget.as_ref().is_some_and(|b| b.total.is_some()) {
                spend.push(row(TOTAL_SPEND, t.all.today));
            }
            tx.put_lane_spend(&spend)?;
            notices(tx, policy, &t, today, now, reading)?;
            item_holds(tx, policy, &t)
        })
        .await;
}

/// Whether a session needs no more looking at: it ended a while before a good read, or a
/// day before the last failed one.
fn settled(s: &Session, prev: Option<&LedgerRead>) -> bool {
    match (s.state, s.ended_at, prev) {
        (SessionState::Exited | SessionState::Lost, Some(end), Some(r)) => {
            let wait = if r.status == "ok" { SETTLE } else { GIVE_UP };
            r.read_at > end + wait
        }
        _ => false,
    }
}

/// Looks at one session's files: `None` when nothing changed since the last read, else the
/// read to store and, after a good read, its rows.
fn look(
    s: &Session,
    prev: Option<&LedgerRead>,
    transcripts: &TranscriptsCfg,
    zone: &Arc<dyn LocalZone>,
    now: Ms,
) -> Option<(LedgerRead, Option<Vec<LedgerRow>>)> {
    let before: Vec<Seen> = prev
        .and_then(|r| serde_json::from_str(r.files.as_str()).ok())
        .unwrap_or_default();
    let w = Wanted {
        harness: &s.harness,
        id: s.harness_session_id.as_deref(),
        path: s.harness_session_path.as_deref(),
        created_at: s.created_at,
    };
    let miss = |m: Miss| {
        // The same miss as last time is nothing new to write.
        let same =
            prev.is_some_and(|r| r.status == m.status() && r.why.as_deref() == Some(m.why()));
        (!same).then(|| {
            let read = LedgerRead {
                session_id: s.id.clone(),
                status: m.status().to_string(),
                why: Some(m.why().to_string()),
                files: prev
                    .map(|r| r.files.clone())
                    .unwrap_or_else(|| Json::from_value(&json!([]))),
                read_at: now,
            };
            (read, None)
        })
    };
    // The files read before stay the session's while they are there: a Claude session's id
    // changes on `/clear`, and its earlier file is still what it spent.
    let mut files = match transcript::find(&w, transcripts.folder(&s.harness)) {
        Ok(f) => f,
        Err(Miss::Missing(_)) if !before.is_empty() => Vec::new(),
        Err(m) => return miss(m),
    };
    for f in &before {
        let p = PathBuf::from(&f.path);
        if !files.contains(&p) && p.is_file() {
            files.push(p);
        }
    }
    if files.is_empty() {
        return miss(Miss::Missing("its transcript is gone".into()));
    }
    let seen = match transcript::stat(&files) {
        Ok(seen) => seen,
        Err(m) => return miss(m),
    };
    if prev.is_some_and(|r| r.status == "ok") && seen == before {
        return None;
    }
    let usages = match transcript::read(&s.harness, &files) {
        Ok(u) => u,
        Err(m) => return miss(m),
    };
    let mut by: BTreeMap<(Ms, String), Tokens> = BTreeMap::new();
    for u in usages {
        let day = day_of(zone, u.at.unwrap_or(s.created_at));
        by.entry((day, u.model)).or_default().add(u.tokens);
    }
    let rows = by
        .into_iter()
        .map(|((day, model), t)| LedgerRow {
            session_id: s.id.clone(),
            day,
            model,
            input: t.input as i64,
            output: t.output as i64,
            cache_read: t.cache_read as i64,
            cache_write: t.cache_write as i64,
        })
        .collect();
    let read = LedgerRead {
        session_id: s.id.clone(),
        status: "ok".into(),
        why: None,
        files: Json::from_value(&serde_json::to_value(&seen).unwrap_or(Value::Null)),
        read_at: now,
    };
    Some((read, Some(rows)))
}

/// Whether `[transcripts]` names a folder of any harness: without one the ledger reads
/// nothing.
fn is_reading(t: &TranscriptsCfg) -> bool {
    [&t.claude, &t.codex, &t.pi].iter().any(|f| !f.is_empty())
}

/// The lanes with a budget, in file order.
fn budgets(policy: &PolicyToml) -> impl Iterator<Item = (&str, Usd)> {
    let b = policy.budget.as_ref();
    policy
        .lane
        .iter()
        .filter_map(move |l| Some((l.name.as_str(), b?.lane(&l.name)?)))
}

/// The first lane, in file order, whose sessions spent at least its `[budget]` today, or the
/// day's total when everything spent at least `[budget] total`, as one line; `None` when none
/// did. A lane or total herd has not read today is not over. The supervisor on shift goes back
/// on call while one is (supervisor.rs).
pub(crate) fn budget_over(
    v: &herd_store::View<'_>,
    policy: Option<&PolicyToml>,
    now: Ms,
) -> herd_store::Result<Option<String>> {
    let Some(policy) = policy else {
        return Ok(None);
    };
    for (name, cap) in budgets(policy) {
        let Some(row) = v.lane_spend(name)? else {
            continue;
        };
        let spent = row.micros.max(0) as u64;
        if now < row.until && spent >= cap.micros() {
            return Ok(Some(format!(
                "lane {name} spent {} today, at least its {cap} [budget]",
                Usd(spent)
            )));
        }
    }
    if let Some(total) = policy.budget.as_ref().and_then(|b| b.total) {
        if let Some(row) = v.lane_spend(TOTAL_SPEND)? {
            let spent = row.micros.max(0) as u64;
            if now < row.until && spent >= total.micros() {
                return Ok(Some(format!(
                    "herd counted {} today, at least the {total} total [budget]",
                    Usd(spent)
                )));
            }
        }
    }
    Ok(None)
}

/// Today's spend and the total of one group, in millionths of a dollar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    today: u64,
    total: u64,
}

impl Sum {
    fn add(&mut self, micros: u64, today: bool) {
        self.total += micros;
        if today {
            self.today += micros;
        }
    }
}

/// A session herd could not count, as the board lists it.
struct Uncounted {
    session: Session,
    lane: Option<String>,
    status: String,
    why: String,
}

/// The ledger rolled up: per lane, role, plan and item, and per model in tokens.
#[derive(Default)]
struct Tally {
    all: Sum,
    lanes: BTreeMap<String, Sum>,
    roles: BTreeMap<String, Sum>,
    plans: BTreeMap<String, Sum>,
    /// By item: its plan and lane, and its sum.
    items: BTreeMap<String, (Option<String>, Option<String>, Sum)>,
    /// By model: its tokens, and what they cost when `[prices]` names it.
    models: BTreeMap<String, (Tokens, Option<u64>)>,
    /// The lanes with tokens today of a model `[prices]` does not name.
    unpriced_today: BTreeMap<String, BTreeSet<String>>,
    /// Every model with tokens today that `[prices]` does not name, in a lane or not.
    unpriced_any: BTreeSet<String>,
    /// The sessions of herd's whose last read failed and that ran today.
    uncounted: Vec<Uncounted>,
    /// Every session whose last read failed.
    uncounted_all: usize,
    /// herd's own calls with spend or calls of unknown cost: what they cost, and how many
    /// calls today reported no cost.
    own: Vec<(Own, Sum, u64)>,
}

impl Tally {
    fn read(
        v: &herd_store::View<'_>,
        profile: &ActiveProfile,
        today: Ms,
        now: Ms,
    ) -> herd_store::Result<Tally> {
        let empty = BTreeMap::new();
        let prices: &BTreeMap<String, PriceCfg> =
            profile.profile.as_ref().map_or(&empty, |p| &p.prices);
        let sessions: BTreeMap<String, Session> = v
            .sessions(&SessionFilter::default())?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        let lanes = Lanes::read(profile, v, now)?;
        let mut items: BTreeMap<String, Option<Item>> = BTreeMap::new();
        let mut lane_of = |item: Option<&String>| -> herd_store::Result<Option<String>> {
            let Some(id) = item else { return Ok(None) };
            if !items.contains_key(id) {
                items.insert(id.clone(), v.item(id)?);
            }
            Ok(items[id].as_ref().and_then(|i| lanes.name_of(i)))
        };
        let mut t = Tally::default();
        for r in v.ledger()? {
            let Some(s) = sessions.get(&r.session_id) else {
                continue;
            };
            let tokens = Tokens {
                input: r.input.max(0) as u64,
                output: r.output.max(0) as u64,
                cache_read: r.cache_read.max(0) as u64,
                cache_write: r.cache_write.max(0) as u64,
            };
            let price = prices.get(&r.model);
            let cost = price.map(|p| {
                p.micros(
                    tokens.input,
                    tokens.output,
                    tokens.cache_read,
                    tokens.cache_write,
                )
            });
            let m = t
                .models
                .entry(r.model.clone())
                .or_insert((Tokens::default(), Some(0)));
            m.0.add(tokens);
            m.1 = m.1.zip(cost).map(|(a, b)| a + b);
            let is_today = r.day >= today;
            let lane = lane_of(s.item_id.as_ref())?;
            let Some(cost) = cost else {
                if is_today {
                    t.unpriced_any.insert(r.model.clone());
                }
                if let (true, Some(lane)) = (is_today, &lane) {
                    t.unpriced_today
                        .entry(lane.clone())
                        .or_default()
                        .insert(r.model.clone());
                }
                continue;
            };
            t.all.add(cost, is_today);
            if let Some(lane) = &lane {
                t.lanes.entry(lane.clone()).or_default().add(cost, is_today);
            }
            if let Some(role) = &s.role {
                t.roles.entry(role.clone()).or_default().add(cost, is_today);
            }
            if let Some(plan) = &s.plan_id {
                t.plans.entry(plan.clone()).or_default().add(cost, is_today);
            }
            if let Some(item) = &s.item_id {
                let e = t.items.entry(item.clone()).or_insert((
                    s.plan_id.clone(),
                    lane.clone(),
                    Sum::default(),
                ));
                e.2.add(cost, is_today);
            }
        }
        for r in v.ledger_reads()? {
            if r.status == "ok" {
                continue;
            }
            let Some(s) = sessions.get(&r.session_id) else {
                continue;
            };
            t.uncounted_all += 1;
            if s.ended_at.is_some_and(|e| e < today) {
                continue;
            }
            let lane = lane_of(s.item_id.as_ref())?;
            t.uncounted.push(Uncounted {
                session: s.clone(),
                lane,
                status: r.status,
                why: r.why.unwrap_or_default(),
            });
        }
        // herd's own calls: in the day's total and their role, in no lane, plan or item.
        for own in Own::ALL {
            let sum = Sum {
                today: v.counter(own.usd(), today)?.max(0) as u64,
                total: v.counter_sum(own.usd())?.max(0) as u64,
            };
            let unknown = v.counter(own.unpriced(), today)?.max(0) as u64;
            if sum == Sum::default() && v.counter_sum(own.unpriced())? == 0 {
                continue;
            }
            t.all.today += sum.today;
            t.all.total += sum.total;
            let r = t.roles.entry(own.role().to_string()).or_default();
            r.today += sum.today;
            r.total += sum.total;
            t.own.push((own, sum, unknown));
        }
        Ok(t)
    }

    /// What the day's total can't see: the sessions not counted, the models with no price
    /// and herd's own calls of unknown cost today.
    fn missing_today(&self, now: Ms) -> Vec<String> {
        let mut out: Vec<String> = self
            .uncounted
            .iter()
            .filter(|u| u.status != "missing" || now - u.session.created_at > FIRST_WRITE)
            .map(|u| {
                format!(
                    "{} ({})",
                    u.session.name.as_deref().unwrap_or(&u.session.id),
                    u.why
                )
            })
            .collect();
        out.extend(
            self.unpriced_any
                .iter()
                .map(|m| format!("model {m} has no line in [prices]")),
        );
        out.extend(
            self.own
                .iter()
                .filter(|(_, _, n)| *n > 0)
                .map(|(own, _, n)| {
                    let calls = if *n == 1 { "call" } else { "calls" };
                    format!("{n} {calls} of herd's {} reported no cost", own.role())
                }),
        );
        out
    }
}

/// The once-a-day notices of each budgeted lane and of the day's total: at the warning share,
/// at the budget, and when some of its spend today could not be counted. Each is counted with
/// its window the local day, so a restart does not raise it again.
fn notices(
    tx: &mut herd_store::Tx<'_>,
    policy: &PolicyToml,
    t: &Tally,
    today: Ms,
    now: Ms,
    reading: bool,
) -> herd_store::Result<()> {
    let Some(b) = policy.budget.as_ref() else {
        return Ok(());
    };
    for (lane, budget) in budgets(policy) {
        let spent = Usd(t.lanes.get(lane).map_or(0, |s| s.today));
        let text = if spent >= budget {
            Some((
                over_counter(lane),
                format!(
                    "Lane {lane} spent {spent} today, its whole {budget} budget. herd starts no \
                     new work there until midnight; sessions already running go on"
                ),
            ))
        } else if spent >= b.warn_at(budget) {
            Some((
                warn_counter(lane),
                format!(
                    "Lane {lane} spent {spent} of its {budget} budget today ({}%). At {budget} \
                     herd starts no new work there until midnight",
                    spent.micros() * 100 / budget.micros().max(1)
                ),
            ))
        } else {
            None
        };
        let mut said: Vec<(String, String)> = text.into_iter().collect();
        let mut missing: Vec<String> = t
            .uncounted
            .iter()
            .filter(|u| u.lane.as_deref() == Some(lane))
            .filter(|u| u.status != "missing" || now - u.session.created_at > FIRST_WRITE)
            .map(|u| {
                format!(
                    "{} ({})",
                    u.session.name.as_deref().unwrap_or(&u.session.id),
                    u.why
                )
            })
            .collect();
        missing.extend(
            t.unpriced_today
                .get(lane)
                .into_iter()
                .flatten()
                .map(|m| format!("model {m} has no line in [prices]")),
        );
        if !reading {
            said.push((
                uncounted_counter(lane),
                format!(
                    "Lane {lane} has a budget of {budget} a day, but [transcripts] names no \
                     folder, so herd reads no transcript and counts nothing against it"
                ),
            ));
        } else if !missing.is_empty() {
            said.push((
                uncounted_counter(lane),
                format!(
                    "herd could not count all of lane {lane}'s spend today, so its {budget} \
                     budget sees less than was spent: {}",
                    missing.join("; ")
                ),
            ));
        }
        for (counter, text) in said {
            say(tx, &counter, Some(lane), &text, today)?;
        }
    }
    let Some(total) = b.total else {
        return Ok(());
    };
    let spent = Usd(t.all.today);
    if spent >= total {
        let text = format!(
            "herd counted {spent} today, its whole {total} total budget. It starts no new work \
             until midnight; sessions already running go on"
        );
        say(tx, &over_counter(TOTAL_SPEND), None, &text, today)?;
    } else if spent >= b.warn_at(total) {
        let text = format!(
            "herd counted {spent} of its {total} total budget today ({}%). At {total} it \
             starts no new work until midnight",
            spent.micros() * 100 / total.micros().max(1)
        );
        say(tx, &warn_counter(TOTAL_SPEND), None, &text, today)?;
    }
    let missing = t.missing_today(now);
    let text = if !reading {
        Some(format!(
            "herd has a total budget of {total} a day, but [transcripts] names no folder, so it \
             reads no transcript and counts only its own calls against it"
        ))
    } else if !missing.is_empty() {
        Some(format!(
            "herd could not count all of today's spend, so its {total} total budget sees less \
             than was spent: {}",
            missing.join("; ")
        ))
    } else {
        None
    };
    if let Some(text) = text {
        say(tx, &uncounted_counter(TOTAL_SPEND), None, &text, today)?;
    }
    Ok(())
}

/// Raises one `budget` notice, about `lane` or the day's total, unless `counter` says it was
/// raised today.
fn say(
    tx: &mut herd_store::Tx<'_>,
    counter: &str,
    lane: Option<&str>,
    text: &str,
    today: Ms,
) -> herd_store::Result<()> {
    if tx.counter(counter, today)? > 0 {
        return Ok(());
    }
    tx.count(counter, today)?;
    let mut e = EventDraft::new(EventKind::NoticeRaised)
        .subject(Subject::none())
        .field("kind", "budget");
    e = match lane {
        Some(lane) => e.field("lane", lane),
        None => e.field("total", true),
    };
    tx.append_event(e.field("text", text)).map(drop)
}

/// Holds each item whose sessions spent another whole `[budget] item`, as a breaker holds it
/// (breakers.rs): a hold of source `budget` forces it Lit, herd withdraws what it filed of its
/// own for the item and its sessions and still waits, and files nothing more for it until the
/// owner lifts the hold. One notice with each hold. An item is held once at each whole budget
/// its spend passes ($10, $20, … for $10): the hold's `head` names it, so a hold the owner
/// lifted is not made again until the next one. While a hold stands, passing the next one
/// only updates it, with no notice. A done or closed item is not held.
fn item_holds(
    tx: &mut herd_store::Tx<'_>,
    policy: &PolicyToml,
    t: &Tally,
) -> herd_store::Result<()> {
    let Some(budget) = policy.budget.as_ref().and_then(|b| b.item) else {
        return Ok(());
    };
    let step = budget.micros().max(1);
    for (id, (_, _, sum)) in &t.items {
        let n = sum.total / step;
        if n == 0 {
            continue;
        }
        let Some(item) = tx.item(id)? else { continue };
        if matches!(item.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        let at = Usd(n * step);
        let held = tx
            .lit_holds(id)?
            .iter()
            .any(|h| h.source == HoldSource::Budget.as_str());
        let reason = format!(
            "budget: {id} spent {} in all, past {at} at {budget} [budget] per item",
            Usd(sum.total)
        );
        let made = tx.hold_lit_at_head(
            id,
            HoldSource::Budget,
            &Origin::herdd().actor,
            &reason,
            &at.to_string(),
        )?;
        if made.is_none() || held {
            continue;
        }
        let note = "its item spent its [budget] per item: herd files nothing of its own for it \
                    until the owner lifts the hold";
        let live: Vec<String> = tx
            .sessions(&SessionFilter {
                item: Some(id.clone()),
                states: vec![SessionState::Live],
                ..SessionFilter::default()
            })?
            .into_iter()
            .map(|s| s.id)
            .collect();
        let live: Vec<&str> = live.iter().map(String::as_str).collect();
        crate::breakers::withdraw(tx, &live, id, "budget", note)?;
        tx.append_event(
            EventDraft::new(EventKind::NoticeRaised)
                .subject(Subject {
                    plan: Some(item.plan_id.clone()),
                    item: Some(id.clone()),
                    session: None,
                })
                .field("kind", "budget")
                .field("item", id.as_str())
                .field(
                    "text",
                    format!(
                        "{id} spent {} in all, past {at} at its {budget} [budget] per item. herd \
                         starts, restarts, nudges and wakes nothing for it until you lift its \
                         hold on its panel; sessions already running go on",
                        Usd(sum.total)
                    ),
                ),
        )?;
    }
    Ok(())
}

fn usd(micros: u64) -> f64 {
    Usd(micros).dollars()
}

/// The board's `costs` (wire.md section 7): the ledger rolled up per lane, role, plan, item
/// and model, herd's own calls, the day's total against its budget, the sessions herd could
/// not count, and the supervisor's spend today. `None` while the ledger is empty and no
/// budget or supervisor is set.
pub(crate) fn board_field(
    v: &herd_store::View<'_>,
    profile: &ActiveProfile,
    today: Ms,
    now: Ms,
) -> herd_store::Result<Option<Value>> {
    if !profile.acked {
        return Ok(None);
    }
    let t = Tally::read(v, profile, today, now)?;
    let budget = profile.policy.as_ref().and_then(|p| p.budget.as_ref());
    let sup = supervisor::configured(profile);
    let sup_today = supervisor::today(v, today)?.micros.max(0) as u64;
    if t.models.is_empty()
        && t.uncounted_all == 0
        && t.own.is_empty()
        && budget.is_none()
        && sup.is_none()
        && sup_today == 0
    {
        return Ok(None);
    }
    let mut lanes = Vec::new();
    let mut names: Vec<String> = profile
        .policy
        .as_ref()
        .map(|p| p.lane.iter().map(|l| l.name.clone()).collect())
        .unwrap_or_default();
    names.extend(
        t.lanes
            .keys()
            .filter(|k| !names.contains(k))
            .cloned()
            .collect::<Vec<_>>(),
    );
    for name in names {
        let sum = t.lanes.get(&name).copied().unwrap_or_default();
        let cap = budget.and_then(|b| b.lane(&name));
        let state = match (cap, budget) {
            (Some(cap), Some(b)) => {
                let row = v.lane_spend(&name)?;
                let spent = match &row {
                    Some(r) if now >= r.until => Some(0),
                    Some(r) => Some(r.micros.max(0) as u64),
                    None => None,
                };
                match spent {
                    None => "unread",
                    Some(s) if s >= cap.micros() => "over",
                    Some(s) if s >= b.warn_at(cap).micros() => "warn",
                    Some(_) => "ok",
                }
            }
            _ => "ok",
        };
        if cap.is_none() && sum == Sum::default() {
            continue;
        }
        lanes.push(json!({
            "lane": name,
            "today_usd": usd(sum.today),
            "total_usd": usd(sum.total),
            "budget_usd": cap.map(Usd::dollars),
            "warn_usd": cap.zip(budget).map(|(c, b)| b.warn_at(c).dollars()),
            "state": state,
            "unpriced": t.unpriced_today.get(&name).map(|m| m.iter().collect::<Vec<_>>()).unwrap_or_default(),
        }));
    }
    let sums = |m: &BTreeMap<String, Sum>, key: &str| -> Vec<Value> {
        m.iter()
            .map(|(k, s)| json!({key: k, "today_usd": usd(s.today), "total_usd": usd(s.total)}))
            .collect()
    };
    // herd's own roles say so, with their calls of unknown cost today.
    let mut roles = sums(&t.roles, "role");
    for r in &mut roles {
        if let Some((_, _, unknown)) = t.own.iter().find(|(o, _, _)| r["role"] == o.role()) {
            r["own"] = json!(true);
            r["unknown_calls"] = json!(unknown);
        }
    }
    // An item's budget: where herd holds it next, and whether a budget hold stands.
    let step = budget.and_then(|b| b.item).map(|u| u.micros().max(1));
    let mut items: Vec<Value> = Vec::new();
    for (id, (plan, lane, s)) in &t.items {
        let held = step.is_some()
            && v.lit_holds(id)?
                .iter()
                .any(|h| h.source == HoldSource::Budget.as_str());
        items.push(json!({"item": id, "plan": plan, "lane": lane,
                          "today_usd": usd(s.today), "total_usd": usd(s.total),
                          "hold_at_usd": step.map(|m| usd((s.total / m + 1) * m)),
                          "held": held}));
    }
    // The day's total against `[budget] total`, as decide() reads it.
    let total = match budget.and_then(|b| b.total.map(|u| (b, u))) {
        Some((b, cap)) => {
            let spent = match v.lane_spend(TOTAL_SPEND)? {
                Some(r) if now >= r.until => Some(0),
                Some(r) => Some(r.micros.max(0) as u64),
                None => None,
            };
            let state = match spent {
                None => "unread",
                Some(s) if s >= cap.micros() => "over",
                Some(s) if s >= b.warn_at(cap).micros() => "warn",
                Some(_) => "ok",
            };
            json!({"budget_usd": cap.dollars(), "warn_usd": b.warn_at(cap).dollars(),
                   "state": state})
        }
        None => Value::Null,
    };
    let models: Vec<Value> = t
        .models
        .iter()
        .map(|(m, (tk, cost))| {
            json!({"model": m, "input": tk.input, "output": tk.output,
                   "cache_read": tk.cache_read, "cache_write": tk.cache_write,
                   "usd": cost.map(usd)})
        })
        .collect();
    let uncounted: Vec<Value> = t
        .uncounted
        .iter()
        .map(|u| {
            json!({"session": u.session.id, "name": u.session.name, "role": u.session.role,
                   "harness": u.session.harness, "item": u.session.item_id, "lane": u.lane,
                   "status": u.status, "why": u.why})
        })
        .collect();
    let supervisor = (sup.is_some() || sup_today > 0)
        .then(|| json!({"today_usd": usd(sup_today), "budget_usd": sup.map(|s| s.budget())}));
    let reading = profile
        .profile
        .as_ref()
        .is_some_and(|p| is_reading(&p.transcripts));
    Ok(Some(json!({
        "reading": reading,
        "today_usd": usd(t.all.today),
        "total_usd": usd(t.all.total),
        "lanes": lanes,
        "total": total,
        "item_budget_usd": budget.and_then(|b| b.item).map(Usd::dollars),
        "roles": roles,
        "plans": sums(&t.plans, "plan"),
        "items": items,
        "models": models,
        "uncounted": uncounted,
        "uncounted_total": t.uncounted_all,
        "supervisor": supervisor,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use herd_profile::files::parse_policy;
    use herd_protocol::DoneRule;
    use herd_store::model::{EventQuery, NewItem, NewPlan};
    use herd_store::{OpenOptions, Store};

    const MICROS: u64 = 1_000_000;

    struct Rig {
        /// The scratch directory, removed when the rig goes.
        _dir: Box<dyn std::any::Any>,
        store: Store,
    }

    impl Rig {
        /// A store with plan `demo` and its running items `demo/a` and `demo/b`.
        fn new() -> Rig {
            let dir = herd_testkit::test_dir();
            let (store, _) = Store::open(OpenOptions::new(
                dir.path().join("herd.db"),
                "7f3a9c21",
                "example",
            ))
            .unwrap();
            store
                .write(Origin::owner(), |tx| {
                    tx.create_plan(
                        NewPlan::new("demo", "Demo plan"),
                        EventDraft::new(EventKind::PlanRegistered),
                    )?;
                    for key in ["a", "b"] {
                        let item = tx.create_item(NewItem::new("demo", key, DoneRule::Manual))?;
                        tx.transition_item(&item.id, ItemState::Running, "t", Default::default())?;
                    }
                    Ok::<_, herd_store::Error>(())
                })
                .wait()
                .unwrap();
            Rig {
                _dir: Box::new(dir),
                store,
            }
        }

        /// One pass of [`item_holds`] with item a's spend in all at `a` and b's at `b`.
        fn pass(&self, a: u64, b: u64) {
            let policy = parse_policy("schema = 0\n[budget]\nitem = 0.5\n").unwrap();
            let mut t = Tally::default();
            for (id, total) in [("demo/a", a), ("demo/b", b)] {
                let sum = Sum { today: 0, total };
                t.items.insert(id.into(), (Some("demo".into()), None, sum));
            }
            self.store
                .write(Origin::herdd(), move |tx| item_holds(tx, &policy, &t))
                .wait()
                .unwrap();
        }

        fn parked(&self) -> std::collections::HashSet<String> {
            self.store.read(crate::breakers::parked).wait().unwrap()
        }

        /// The texts of the `budget` notices, oldest first.
        fn notices(&self) -> Vec<String> {
            let q = EventQuery::since(herd_protocol::Since::Zero).limit(EventQuery::MAX_LIMIT);
            self.store
                .read(move |v| v.events(&q))
                .wait()
                .unwrap()
                .events
                .into_iter()
                .map(|e| e.payload.to_value())
                .filter(|p| p["kind"] == "budget")
                .map(|p| p["text"].as_str().unwrap_or_default().to_string())
                .collect()
        }

        /// The owner lifts every hold of item a.
        fn lift(&self) {
            self.store
                .write(Origin::owner(), |tx| {
                    let ids: Vec<String> = tx.lit_holds("demo/a")?.iter().map(|h| h.id()).collect();
                    tx.clear_lit("demo/a", &ids).map(drop)
                })
                .wait()
                .unwrap();
        }
    }

    /// An item past its budget is held as a breaker holds it, so herd files nothing of its own
    /// for it (`parked`), with one notice; another item is not. A hold the owner lifted is
    /// not made again for the same whole budget, the next one holds it again, and passing one
    /// while it is held only says so in the hold. Without `parked` knowing the hold, herd
    /// would go on nudging and waking the item's worker.
    #[test]
    fn an_item_past_its_budget_is_held_once_per_whole_budget() {
        let r = Rig::new();
        r.pass(MICROS * 4 / 10, 0);
        assert!(r.parked().is_empty());
        r.pass(MICROS * 6 / 10, MICROS * 3 / 10);
        assert_eq!(r.parked(), ["demo/a".to_string()].into());
        assert_eq!(
            r.notices(),
            ["demo/a spent $0.60 in all, past $0.50 at its $0.50 [budget] per item. herd starts, \
              restarts, nudges and wakes nothing for it until you lift its hold on its panel; \
              sessions already running go on"]
        );
        // Again, and past the next whole budget while held: no second notice.
        r.pass(MICROS * 6 / 10, 0);
        r.pass(MICROS * 11 / 10, 0);
        assert_eq!(r.notices().len(), 1);
        // Lifted at $1.10: the item is not held again until $1.50.
        r.lift();
        r.pass(MICROS * 12 / 10, 0);
        assert!(r.parked().is_empty());
        r.pass(MICROS * 15 / 10, 0);
        assert_eq!(r.parked(), ["demo/a".to_string()].into());
        let notices = r.notices();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(
            notices[1].starts_with("demo/a spent $1.50 in all, past $1.50"),
            "{notices:?}"
        );
        // A done item is never held.
        r.lift();
        r.store
            .write(Origin::owner(), |tx| {
                tx.transition_item("demo/a", ItemState::Done, "t", Default::default())
                    .map(drop)
            })
            .wait()
            .unwrap();
        r.pass(MICROS * 25 / 10, 0);
        assert!(r.parked().is_empty());
    }

    #[test]
    fn a_call_that_never_ran_the_program_costs_nothing() {
        for e in ["no_pane", "argv0", "spawn", "log"] {
            assert!(!ran(Some(e)), "{e}");
        }
        for e in ["timeout", "exit", "malformed"] {
            assert!(ran(Some(e)), "{e}");
        }
        assert!(ran(None));
    }
}

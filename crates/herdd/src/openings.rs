//! A lane that opens by itself (profile.md section 3, "Schedules" and "A later start"): the
//! schedule of a lane in the approved `policy.toml`, and the later starts the owner set with
//! `lane.switch` and `starts_at` (`policy_state` rows `start:<lane>`).
//!
//! - **An opening** sets the lane's light as a switch the owner makes does: the lane's live
//!   switches end, and a `dim` or `dark` lane gets a switch of its light's whole table, until
//!   the opening's end and at most the lane's `max_hours`. It appends `lane.opened` and raises
//!   one notice.
//! - **The owner's hand wins**: a schedule's opening never replaces a live switch of the lane
//!   that an opening of its schedule didn't make (the owner's own, one they approved, or a
//!   later start's). It is skipped (`lane.skipped`, why `owner`) with a notice that the
//!   owner's switch stands.
//! - **Only from the approved, trusted profile** (profile.md section 9): nothing opens without
//!   an acknowledged `policy.toml` whose acknowledgement checks out.
//! - **Nothing opens while herd is paused** (I5): an opening due while paused is skipped
//!   (`lane.skipped`, why `paused`) with a notice, and resuming opens nothing.
//! - **Once per opening**: a counters row `lane-open:<lane>` per opening of a schedule (its
//!   start, UTC), written with `lane.opened`; one the owner skipped (`lane.skip`) is
//!   `lane-skipped:<lane>`. After the machine slept through openings only the newest opens,
//!   late, while its window lasts; `missed` counts the older ones. One whose window ended is
//!   skipped (why `missed`) with a notice. A schedule opens first at its first opening after
//!   the owner approved it.
//! - **No length**: an opening the clock jumps over whole (daylight saving time, `from` and
//!   `until` both in the skipped hour) doesn't open; it is skipped (`lane.skipped`, why
//!   `clock`) with a notice.
//! - **A later start** opens at `starts_at` once, and its row goes with it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use herd_profile::files::{LaneCfg, ScheduleCfg};
use herd_profile::schedule::{self, Due, Trigger};
use herd_profile::zone::Zone;
use herd_profile::ActiveProfile;
use herd_protocol::{format_ms, EventKind, LaneLight, Level, Ms};
use herd_store::inject::LocalZone;
use herd_store::model::{EventDraft, LaneStart, NewGrant, Origin};
use serde_json::{json, Value};

use crate::state::{lock, Shared};

/// The counter of a lane's openings that opened or were missed or paused.
pub(crate) fn opened_counter(lane: &str) -> String {
    format!("lane-open:{lane}")
}

/// The counter of a lane's openings the owner skipped.
pub(crate) fn skipped_counter(lane: &str) -> String {
    format!("lane-skipped:{lane}")
}

/// The clock a schedule reads: its own time zone, or the owner's.
#[derive(Clone)]
pub(crate) enum Clock {
    Local(Arc<dyn LocalZone>),
    Named(Arc<Zone>),
}

impl Clock {
    pub(crate) fn offset_s(&self, t: Ms) -> i32 {
        match self {
            Clock::Local(z) => z.offset_s(t),
            Clock::Named(z) => z.offset_s(t),
        }
    }
}

/// The zones read so far, by name: a zone's file is read once while herdd runs.
fn zones() -> &'static Mutex<BTreeMap<String, Arc<Zone>>> {
    static ZONES: OnceLock<Mutex<BTreeMap<String, Arc<Zone>>>> = OnceLock::new();
    ZONES.get_or_init(Mutex::default)
}

/// The clock of a schedule; `None` when its zone can't be read (the profile's check
/// refuses such a schedule, so only a zone file removed since does that).
pub(crate) fn clock_of(local: &Arc<dyn LocalZone>, s: &ScheduleCfg) -> Option<Clock> {
    let Some(name) = &s.timezone else {
        return Some(Clock::Local(local.clone()));
    };
    if let Some(z) = lock(zones()).get(name) {
        return Some(Clock::Named(z.clone()));
    }
    let z = Arc::new(Zone::load(name).ok()?);
    lock(zones()).insert(name.clone(), z.clone());
    Some(Clock::Named(z))
}

/// A lane's schedule as numbers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sched {
    minute: u32,
    days: [bool; 7],
    until: u32,
    light: LaneLight,
}

impl Sched {
    pub(crate) fn of(s: &ScheduleCfg) -> Option<Sched> {
        let (minute, days) = s.opens()?;
        Some(Sched {
            minute,
            days,
            until: schedule::hhmm_minutes(&s.until)?,
            light: s.light.into(),
        })
    }

    /// When the opening that starts at `window` ends: at `window` itself when the clock jumps
    /// over the whole of it that night (daylight saving time), an opening with no length.
    fn end(&self, window: Ms, offset: &dyn Fn(Ms) -> i32) -> Ms {
        schedule::opening_end(window, self.minute, self.until, offset)
    }
}

/// The newest decided opening of a lane: the latest window of either counter.
fn last_window(v: &herd_store::View<'_>, lane: &str) -> herd_store::Result<Option<Ms>> {
    let a = v.counter_latest(&opened_counter(lane))?.map(|x| x.0);
    let b = v.counter_latest(&skipped_counter(lane))?.map(|x| x.0);
    Ok(a.max(b))
}

/// When the approved `policy.toml` came into force: a schedule never opens for an opening
/// that started before.
fn known_since(v: &herd_store::View<'_>) -> herd_store::Result<Option<Ms>> {
    Ok(v.policy("ack:policy.toml")?.map(|p| p.set_at))
}

/// Whether herd has yet to decide the opening that starts at `window`.
fn undecided(window: Ms, last: Option<Ms>, known: Option<Ms>) -> bool {
    match last {
        Some(l) => l < window,
        None => known.is_none_or(|k| window >= k),
    }
}

/// The next opening herd has not decided, with its end: the one under way when it is still
/// undecided, else the next one to come with a length. A skip applies to it.
fn next_opening(
    sc: &Sched,
    last: Option<Ms>,
    known: Option<Ms>,
    now: Ms,
    offset: &dyn Fn(Ms) -> i32,
) -> Option<(Ms, Ms)> {
    if let Some(w) = schedule::latest_at(sc.minute, &sc.days, now, offset) {
        let end = sc.end(w, offset);
        if now < end && undecided(w, last, known) {
            return Some((w, end));
        }
    }
    let mut t = now;
    for _ in 0..16 {
        let w = schedule::next_at(sc.minute, &sc.days, t, offset)?;
        let end = sc.end(w, offset);
        if last.is_none_or(|l| w > l) && end > w {
            return Some((w, end));
        }
        t = w;
    }
    None
}

/// What a lane's schedule says now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Nothing,
    /// Open for the opening that starts at `window` and ends at `end`.
    Open {
        window: Ms,
        end: Ms,
        late: bool,
        missed: u32,
    },
    /// The opening that started at `window` ended before herd could open it.
    Missed {
        window: Ms,
    },
    /// The opening at `window` has no length: the clock jumped over the whole of it.
    NoLength {
        window: Ms,
    },
}

fn plan(
    sc: &Sched,
    last: Option<Ms>,
    known: Option<Ms>,
    now: Ms,
    offset: &dyn Fn(Ms) -> i32,
) -> Plan {
    let t = Trigger::At {
        minute: sc.minute,
        days: sc.days,
    };
    let (window, late, missed) = match schedule::due(&t, last, known, now, offset) {
        Due::Nothing => return Plan::Nothing,
        Due::Fire {
            window,
            late,
            missed,
        } => (window, late, missed),
        Due::Missed { window } => (window, true, 0),
    };
    let end = sc.end(window, offset);
    if end <= window {
        Plan::NoLength { window }
    } else if now < end {
        Plan::Open {
            window,
            end,
            late,
            missed,
        }
    } else {
        Plan::Missed { window }
    }
}

/// `policy.show`'s `schedule` and `start` of each lane: its schedule as written, with the
/// next opening herd hasn't decided (`next`, `ends`) and the newest one the owner skipped
/// while it is still to come or under way (`skipped`); and its later start.
pub(crate) fn annotate(
    local: &Arc<dyn LocalZone>,
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
    now: Ms,
    lanes: &mut Option<Value>,
) -> herd_store::Result<()> {
    let Some(list) = lanes.as_mut().and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let Some(policy) = profile.policy.as_ref().filter(|_| profile.acked) else {
        return Ok(());
    };
    let known = known_since(v)?;
    let starts: BTreeMap<String, LaneStart> = v
        .lane_starts()?
        .into_iter()
        .map(|s| (s.lane.clone(), s))
        .collect();
    for lane in list.iter_mut() {
        let Some(name) = lane["name"].as_str().map(str::to_string) else {
            continue;
        };
        if let Some(s) = starts.get(&name) {
            lane["start"] = json!({
                "light": s.light.as_str(),
                "from": format_ms(s.starts_at),
                "until": s.until.map(format_ms),
                "command": s.command,
            });
        }
        let Some(cfg) = policy.lane_named(&name).and_then(|l| l.schedule.as_ref()) else {
            continue;
        };
        let mut out = json!({
            "days": cfg.days,
            "from": cfg.from,
            "until": cfg.until,
            "light": cfg.light.as_str(),
            "timezone": cfg.timezone,
        });
        if let (Some(sc), Some(clock)) = (Sched::of(cfg), clock_of(local, cfg)) {
            let offset = |t| clock.offset_s(t);
            let last = last_window(v, &name)?;
            if let Some((w, end)) = next_opening(&sc, last, known, now, &offset) {
                out["next"] = json!(format_ms(w));
                out["ends"] = json!(format_ms(end));
            }
            if let Some(w) = v.counter_latest(&skipped_counter(&name))?.map(|x| x.0) {
                if now < sc.end(w, &offset) {
                    out["skipped"] = json!(format_ms(w));
                }
            }
        }
        lane["schedule"] = out;
    }
    Ok(())
}

/// `lane.skip`'s lane: its schedule in the approved `policy.toml`, and the clock it reads.
pub(crate) fn skip_schedule(
    local: &Arc<dyn LocalZone>,
    profile: &ActiveProfile,
    lane: &str,
) -> Result<(Sched, Clock), herd_protocol::ErrorBody> {
    use herd_protocol::{ErrorBody, ErrorCode};
    let Some(policy) = profile.policy.as_ref().filter(|_| profile.acked) else {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "no profile is acknowledged: no lane has a schedule (I13)",
        )
        .detail("reason", "not_acknowledged"));
    };
    let Some(l) = policy.lane_named(lane) else {
        return Err(ErrorBody::bad_param(
            "lane",
            format!("policy.toml has no lane {lane}"),
        ));
    };
    let (Some(cfg), Some(sc)) = (l.schedule.as_ref(), l.schedule.as_ref().and_then(Sched::of))
    else {
        return Err(ErrorBody::bad_param(
            "lane",
            format!("lane {lane} has no schedule in policy.toml"),
        ));
    };
    let Some(clock) = clock_of(local, cfg) else {
        return Err(ErrorBody::bad_param(
            "lane",
            format!("the time zone of lane {lane}'s schedule can't be read"),
        ));
    };
    Ok((sc, clock))
}

/// Skips the next opening of the lane's schedule that herd hasn't decided, in `lane.skip`'s
/// transaction: the counter and `lane.skipped`. It reads which opening that is in the same
/// transaction, so one herd opens meanwhile can't come between the read and the skip: the
/// skip goes to the one after. The skipped opening's window and end; `None` when the
/// schedule never opens.
pub(crate) fn record_skip(
    tx: &mut herd_store::Tx<'_>,
    lane: &str,
    (sc, clock): &(Sched, Clock),
    now: Ms,
    command: &str,
) -> herd_store::Result<Option<(Ms, Ms)>> {
    let (last, known) = (last_window(tx, lane)?, known_since(tx)?);
    let Some((window, end)) = next_opening(sc, last, known, now, &|t| clock.offset_s(t)) else {
        return Ok(None);
    };
    tx.count(&skipped_counter(lane), window)?;
    tx.append_event(
        EventDraft::new(EventKind::LaneSkipped)
            .field("lane", lane)
            .field("window", format_ms(window))
            .field("why", "skipped")
            .field("command", command),
    )?;
    Ok(Some((window, end)))
}

/// How an opening came.
#[derive(Clone, Debug)]
enum By {
    /// The lane's schedule, for the opening that starts at `window`.
    Schedule { window: Ms, late: bool, missed: u32 },
    /// A later start.
    Start(LaneStart),
}

impl By {
    fn word(&self) -> &'static str {
        match self {
            By::Schedule { .. } => "schedule",
            By::Start(_) => "start",
        }
    }
}

/// Opens a lane: ends its live switches and, for `dim` or `dark`, makes the switch of its
/// light's table under `gid`, until `until` and at most `max_hours` from now. Appends
/// `lane.opened` and a notice. A schedule's opening counts in `lane-open:<lane>`; a later
/// start's row goes. Nothing when the opening was decided meanwhile.
async fn open(shared: &Arc<Shared>, lane: LaneCfg, light: LaneLight, until: Option<Ms>, by: By) {
    let gid = shared.new_command_id();
    let now = shared.now();
    // A later start's switch is the owner's: its events name the `lane.switch` behind it, so
    // a schedule's opening tells it from one of its own (`owners_switch`).
    let origin = match &by {
        By::Start(s) => Origin {
            cause: Some(s.command.clone()),
            ..Origin::herdd()
        },
        By::Schedule { .. } => Origin::herdd(),
    };
    let _ = shared
        .store
        .write(origin, move |tx| {
            match &by {
                By::Schedule { window, .. } => {
                    if tx.counter(&opened_counter(&lane.name), *window)? > 0
                        || tx.counter(&skipped_counter(&lane.name), *window)? > 0
                    {
                        return Ok(());
                    }
                    if let Some(g) = owners_switch(tx, &lane.name, now)? {
                        return skip_in(tx, &lane.name, &by, "owner", Some(&g));
                    }
                    tx.count(&opened_counter(&lane.name), *window)?;
                }
                By::Start(s) => {
                    // Cancelled or replaced since it was read: the row now is another's.
                    match tx.lane_starts()?.into_iter().find(|x| x.lane == lane.name) {
                        Some(x) if x.command == s.command && x.starts_at == s.starts_at => {
                            tx.take_lane_start(&lane.name)?;
                        }
                        _ => return Ok(()),
                    }
                }
            }
            let mut revoked = Vec::new();
            for g in tx.live_grants(now)? {
                if g.switch().is_some_and(|(l, _)| l == lane.name) && tx.revoke_grant(&g.id)? {
                    revoked.push(g.id);
                }
            }
            let mut made = None;
            if let Some(l) = light.switched() {
                let kinds: Vec<_> = lane.table(l).keys().copied().collect();
                let max = now + i64::from(lane.max_hours) * 3_600_000;
                let ends = until.unwrap_or(max).min(max);
                if !kinds.is_empty() && ends > now {
                    tx.create_lane_grant(
                        NewGrant {
                            id: gid.clone(),
                            origin: herd_protocol::GrantOrigin::Lane,
                            plan_id: None,
                            repo: None,
                            kinds,
                            level: Level::Auto,
                            expires_at: ends,
                        },
                        &lane.name,
                        l,
                    )?;
                    made = Some(ends);
                }
            }
            let mut e = EventDraft::new(EventKind::LaneOpened)
                .field("lane", lane.name.as_str())
                .field("light", light.as_str())
                .field("grant", made.map(|_| gid.clone()))
                .field("until", made.map(format_ms))
                .field("by", by.word())
                .field("revoked", json!(revoked));
            let mut text = match made {
                Some(ends) => format!("lane {} is {light} until {}", lane.name, format_ms(ends)),
                None if light == LaneLight::Lit => format!("lane {} is Lit", lane.name),
                None => format!(
                    "lane {} is Lit: its {light} table raises nothing now",
                    lane.name
                ),
            };
            match &by {
                By::Schedule {
                    window,
                    late,
                    missed,
                } => {
                    e = e
                        .field("window", format_ms(*window))
                        .field("late", *late)
                        .field("missed", *missed);
                    text.push_str(": its schedule opened it");
                    if *late {
                        text.push_str(&format!(", late (it was due at {})", format_ms(*window)));
                    }
                    if *missed > 0 {
                        text.push_str(&format!(
                            "; {missed} earlier opening(s) passed while herd wasn't running"
                        ));
                    }
                }
                By::Start(s) => {
                    e = e
                        .field("command", s.command.as_str())
                        .field("starts_at", format_ms(s.starts_at));
                    text.push_str(&format!(": the later start {} set it", s.command));
                }
            }
            tx.append_event(e)?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "lane")
                    .field("text", text),
            )
            .map(drop)
        })
        .await;
}

/// The lane's live switch that the owner's hand made, the one ending last: any switch but
/// one an opening of its schedule made, which herd wrote by itself with no command behind it
/// (a later start's names its `lane.switch`, see [`open`]).
fn owners_switch(
    v: &herd_store::View<'_>,
    lane: &str,
    now: Ms,
) -> herd_store::Result<Option<herd_store::model::Grant>> {
    let mut found: Option<herd_store::model::Grant> = None;
    for g in v.live_grants(now)? {
        if g.switch().is_none_or(|(l, _)| l != lane) {
            continue;
        }
        let by_schedule = v
            .event_at(g.cause_seq)?
            .is_some_and(|e| e.actor_kind == "herdd" && e.cause.is_none());
        if !by_schedule && found.as_ref().is_none_or(|f| g.expires_at > f.expires_at) {
            found = Some(g);
        }
    }
    Ok(found)
}

/// An opening that doesn't happen: `lane.skipped` with `why` and one notice.
async fn pass_over(shared: &Arc<Shared>, lane: String, by: By, why: &'static str) {
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            skip_in(tx, &lane, &by, why, None)
        })
        .await;
}

/// Writes an opening that doesn't happen, in `tx`: `lane.skipped` with `why` and one notice,
/// naming the owner's switch that `stands` for `why` `owner`. A schedule's counts in
/// `lane-open:<lane>`; a later start's row goes. Nothing when it was decided meanwhile.
fn skip_in(
    tx: &mut herd_store::Tx<'_>,
    lane: &str,
    by: &By,
    why: &str,
    stands: Option<&herd_store::model::Grant>,
) -> herd_store::Result<()> {
    let mut e = EventDraft::new(EventKind::LaneSkipped)
        .field("lane", lane)
        .field("why", why)
        .field("by", by.word());
    let when = match by {
        By::Schedule { window, .. } => {
            if tx.counter(&opened_counter(lane), *window)? > 0
                || tx.counter(&skipped_counter(lane), *window)? > 0
            {
                return Ok(());
            }
            tx.count(&opened_counter(lane), *window)?;
            e = e.field("window", format_ms(*window));
            format!("its schedule's opening at {}", format_ms(*window))
        }
        By::Start(s) => {
            match tx.lane_starts()?.into_iter().find(|x| x.lane == lane) {
                Some(x) if x.command == s.command && x.starts_at == s.starts_at => {
                    tx.take_lane_start(lane)?;
                }
                _ => return Ok(()),
            }
            e = e
                .field("command", s.command.as_str())
                .field("starts_at", format_ms(s.starts_at));
            format!(
                "the later start {} at {}",
                s.command,
                format_ms(s.starts_at)
            )
        }
    };
    let reason = match (why, stands) {
        ("owner", Some(g)) => {
            e = e.field("grant", g.id.as_str());
            let light = g.switch().map(|(_, l)| l.as_str()).unwrap_or("switched");
            format!(
                "your switch stands (lane {lane} is {light} until {})",
                format_ms(g.expires_at)
            )
        }
        ("paused", _) => "herd is paused".to_string(),
        ("missed", _) => "its time passed while herd wasn't running".to_string(),
        ("clock", _) => {
            "the clock jumped over the whole of it that night (daylight saving time)".to_string()
        }
        _ => "policy.toml has no such lane now".to_string(),
    };
    tx.append_event(e)?;
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .field("kind", "lane")
            .field(
                "text",
                format!("lane {lane} did not open for {when}: {reason}"),
            ),
    )
    .map(drop)
}

/// One pass: the later starts that are due, then each lane's schedule.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let Some(policy) = profile
        .policy
        .as_ref()
        .filter(|_| profile.acked && profile.policy_trusted)
    else {
        return;
    };
    let now = shared.now();
    let read = shared
        .store
        .read(move |v| {
            let due: Vec<LaneStart> = v
                .lane_starts()?
                .into_iter()
                .filter(|s| s.starts_at <= now)
                .collect();
            Ok::<_, herd_store::Error>((v.paused()?, due, known_since(v)?))
        })
        .await;
    let Ok((paused, due, known)) = read else {
        return;
    };
    for s in due {
        let Some(lane) = policy.lane_named(&s.lane).cloned() else {
            pass_over(shared, s.lane.clone(), By::Start(s), "gone").await;
            continue;
        };
        if paused {
            pass_over(shared, lane.name, By::Start(s), "paused").await;
        } else if s.until.is_some_and(|u| u <= now) {
            pass_over(shared, lane.name, By::Start(s), "missed").await;
        } else {
            let (light, until) = (s.light, s.until);
            open(shared, lane, light, until, By::Start(s)).await;
        }
    }
    for lane in &policy.lane {
        let Some(cfg) = &lane.schedule else { continue };
        let (Some(sc), Some(clock)) = (Sched::of(cfg), clock_of(&shared.zone, cfg)) else {
            continue;
        };
        let name = lane.name.clone();
        let Ok(last) = shared.store.read(move |v| last_window(v, &name)).await else {
            continue;
        };
        match plan(&sc, last, known, now, &|t| clock.offset_s(t)) {
            Plan::Nothing => {}
            Plan::Missed { window } => {
                let by = By::Schedule {
                    window,
                    late: true,
                    missed: 0,
                };
                pass_over(shared, lane.name.clone(), by, "missed").await;
            }
            Plan::NoLength { window } => {
                let by = By::Schedule {
                    window,
                    late: false,
                    missed: 0,
                };
                pass_over(shared, lane.name.clone(), by, "clock").await;
            }
            Plan::Open {
                window,
                end,
                late,
                missed,
            } => {
                let by = By::Schedule {
                    window,
                    late,
                    missed,
                };
                if paused {
                    pass_over(shared, lane.name.clone(), by, "paused").await;
                } else {
                    open(shared, lane.clone(), sc.light, Some(end), by).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: Ms = 3_600_000;
    /// Monday 2025-12-01 00:00 UTC.
    const MON: Ms = 1_764_547_200_000;

    fn utc(_: Ms) -> i32 {
        0
    }

    /// Weeknights 22:00 to 07:00, dark.
    fn weeknights() -> Sched {
        let mut days = [true; 7];
        days[5] = false;
        days[6] = false;
        Sched {
            minute: 22 * 60,
            days,
            until: 7 * 60,
            light: LaneLight::Dark,
        }
    }

    #[test]
    fn a_schedule_opens_at_its_time_and_only_once() {
        let sc = weeknights();
        // Before Monday's opening: nothing; the next is Monday 22:00 until Tuesday 07:00.
        assert_eq!(
            plan(&sc, None, Some(MON), MON + 21 * H, &utc),
            Plan::Nothing
        );
        assert_eq!(
            next_opening(&sc, None, Some(MON), MON + 21 * H, &utc),
            Some((MON + 22 * H, MON + 31 * H))
        );
        // At 22:00 it opens, on time.
        assert_eq!(
            plan(&sc, None, Some(MON), MON + 22 * H, &utc),
            Plan::Open {
                window: MON + 22 * H,
                end: MON + 31 * H,
                late: false,
                missed: 0
            }
        );
        // Opened: nothing more that night, and the next one is Tuesday's.
        let last = Some(MON + 22 * H);
        assert_eq!(
            plan(&sc, last, Some(MON), MON + 23 * H, &utc),
            Plan::Nothing
        );
        assert_eq!(
            next_opening(&sc, last, Some(MON), MON + 23 * H, &utc).map(|x| x.0),
            Some(MON + 46 * H)
        );
    }

    #[test]
    fn an_opening_approved_after_it_started_waits_for_the_next() {
        let sc = weeknights();
        let known = Some(MON + 23 * H);
        assert_eq!(
            plan(&sc, None, known, MON + 23 * H + 1, &utc),
            Plan::Nothing
        );
        assert_eq!(
            next_opening(&sc, None, known, MON + 23 * H + 1, &utc).map(|x| x.0),
            Some(MON + 46 * H)
        );
    }

    #[test]
    fn after_a_sleep_only_the_newest_opening_opens_while_it_lasts() {
        let sc = weeknights();
        // Opened Monday; asleep until Thursday 01:00, inside Wednesday's opening.
        let last = Some(MON + 22 * H);
        let now = MON + 3 * 24 * H + H;
        assert_eq!(
            plan(&sc, last, Some(MON), now, &utc),
            Plan::Open {
                window: MON + 2 * 24 * H + 22 * H,
                end: MON + 3 * 24 * H + 7 * H,
                late: true,
                missed: 1
            }
        );
        // Asleep until Thursday 08:00: Wednesday's has ended too.
        let now = MON + 3 * 24 * H + 8 * H;
        assert_eq!(
            plan(&sc, last, Some(MON), now, &utc),
            Plan::Missed {
                window: MON + 2 * 24 * H + 22 * H
            }
        );
    }

    #[test]
    fn a_skip_applies_to_the_opening_under_way_or_the_next() {
        let sc = weeknights();
        // Monday 23:00, Monday's not opened (paused, say): the skip is Monday's.
        assert_eq!(
            next_opening(&sc, None, Some(MON), MON + 23 * H, &utc).map(|x| x.0),
            Some(MON + 22 * H)
        );
        // Skipped Tuesday's ahead of time: the next is Wednesday's, and Tuesday's doesn't open.
        let last = Some(MON + 46 * H);
        assert_eq!(
            next_opening(&sc, last, Some(MON), MON + 24 * H + 12 * H, &utc).map(|x| x.0),
            Some(MON + 70 * H)
        );
        assert_eq!(
            plan(&sc, last, Some(MON), MON + 46 * H + 1, &utc),
            Plan::Nothing
        );
    }

    /// Sundays 02:00 to 03:00, dark, on Paris time.
    fn small_hours() -> Sched {
        let mut days = [false; 7];
        days[6] = true;
        Sched {
            minute: 2 * 60,
            days,
            until: 3 * 60,
            light: LaneLight::Dark,
        }
    }

    #[test]
    fn an_opening_the_clock_jumps_over_opens_nothing() {
        let z = Zone::load("Europe/Paris").unwrap();
        let paris = |t| z.offset_s(t);
        // 2026-03-29, a Sunday: Paris goes from 02:00 to 03:00 at 01:00 UTC. The opening from
        // 02:00 to 03:00 has no length: it doesn't open, and certainly not until the lane's
        // max_hours.
        let jump: Ms = 1_774_746_000_000;
        let known = Some(jump - 7 * 24 * H);
        let last = Some(jump - 7 * 24 * H);
        assert_eq!(
            plan(&small_hours(), last, known, jump, &paris),
            Plan::NoLength { window: jump }
        );
        assert_eq!(
            plan(&small_hours(), last, known, jump + 2 * H, &paris),
            Plan::NoLength { window: jump }
        );
        // The next opening is the Sunday after, 02:00 (+2) to 03:00: a skip goes to it.
        assert_eq!(
            next_opening(&small_hours(), last, known, jump - H, &paris),
            Some((jump + 7 * 24 * H - H, jump + 7 * 24 * H))
        );
        // The Sunday before opened as usual, 02:00 (+1) to 03:00.
        assert_eq!(
            plan(&small_hours(), None, known, jump - 7 * 24 * H, &paris),
            Plan::Open {
                window: jump - 7 * 24 * H,
                end: jump - 7 * 24 * H + H,
                late: false,
                missed: 0
            }
        );
    }

    fn store() -> (herd_store::Store, impl Sized) {
        let dir = herd_testkit::test_dir();
        let (store, _) = herd_store::Store::open(herd_store::OpenOptions::new(
            dir.path().join("herd.db"),
            "7f3a9c21",
            "example",
        ))
        .unwrap();
        (store, dir)
    }

    #[test]
    fn a_skip_reads_its_opening_in_its_own_transaction() {
        let (store, _dir) = store();
        let sched = (
            weeknights(),
            Clock::Local(Arc::new(herd_store::inject::FixedZone(0))),
        );
        let skip = |now: Ms, id: &'static str| {
            let sched = sched.clone();
            store
                .write(Origin::herdd(), move |tx| {
                    record_skip(tx, "tasks", &sched, now, id)
                })
                .wait()
                .unwrap()
        };
        // Monday 22:00 is under way and herd hasn't opened it: the skip is Monday's.
        let now = MON + 22 * H + 1;
        assert_eq!(skip(now, "c_1"), Some((MON + 22 * H, MON + 31 * H)));
        // Tuesday's opened before the skip's transaction: the skip goes to Wednesday's.
        store
            .write(Origin::herdd(), |tx| {
                tx.count(&opened_counter("tasks"), MON + 46 * H)?;
                tx.append_event(EventDraft::new(EventKind::LaneOpened).field("lane", "tasks"))
                    .map(drop)
            })
            .wait()
            .unwrap();
        let now = MON + 46 * H + 1;
        assert_eq!(skip(now, "c_2"), Some((MON + 70 * H, MON + 79 * H)));
        let skipped = store
            .read(|v| {
                Ok::<_, herd_store::Error>((
                    v.counter(&skipped_counter("tasks"), MON + 22 * H)?,
                    v.counter(&skipped_counter("tasks"), MON + 46 * H)?,
                    v.counter(&skipped_counter("tasks"), MON + 70 * H)?,
                ))
            })
            .wait()
            .unwrap();
        assert_eq!(skipped, (1, 0, 1));
    }
}

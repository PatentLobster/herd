//! When a rule of `rules.toml` fires (profile.md section 6): its trigger, the periods of a
//! schedule in the owner's local time, `rate`, and the event patterns of `on`.
//!
//! Pure: the caller passes the time, the local offset at an instant (a function, so daylight
//! saving time is followed) and what the store remembers (the rule's last period, C5).
//!
//! The periods:
//! - `every = "<n><s|m|h|d>"`: the first period starts when herdd first sees the rule and fires
//!   at once; each later period starts one interval after the one before, on that grid.
//! - `at = "HH:MM"` with `days`: one period per listed day, starting at that local time. A
//!   period that started before the acknowledged `rules.toml` that holds the rule is not the
//!   rule's to fire.
//! - At most one fire per period. A period herdd sees late (it was down at the start) fires
//!   once when herdd sees it within [`LATE_LIMIT`] of its start, marked late; later than that
//!   it is skipped with a notice. Periods older than the newest are never fired: a long stop
//!   gives at most one late fire.

use herd_protocol::Ms;

use crate::files::RuleCfg;

/// How late a period may still fire after herdd was down at its start: 12 hours.
pub const LATE_LIMIT: Ms = 12 * 3600 * 1000;

/// A fire this close to its period's start is on time (rules look every second or so).
pub const ON_TIME: Ms = 60 * 1000;

const DAY: Ms = 86_400_000;

/// The days a schedule names, Monday first.
pub const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// What makes a rule fire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// An event kind or a kind prefix with `.*`.
    On(String),
    /// An interval in milliseconds.
    Every(Ms),
    /// A local time (minute of the day) on some days (`[mon, …, sun]`).
    At {
        /// Minutes after local midnight.
        minute: u32,
        /// Monday first.
        days: [bool; 7],
    },
}

/// The trigger of a valid rule; `None` for one that has none or more than one.
pub fn trigger(rule: &RuleCfg) -> Option<Trigger> {
    match (&rule.on, &rule.every, &rule.at) {
        (Some(on), None, None) => Some(Trigger::On(on.clone())),
        (None, Some(e), None) => interval_ms(e).map(Trigger::Every),
        (None, None, Some(at)) => {
            let minute = hhmm_minutes(at)?;
            let mut days = [false; 7];
            for d in &rule.days {
                let i = DAYS.iter().position(|x| x == d)?;
                days[i] = true;
            }
            days.iter()
                .any(|d| *d)
                .then_some(Trigger::At { minute, days })
        }
        _ => None,
    }
}

/// `30m`, `8h`, `7d`, `90s` in milliseconds.
pub fn interval_ms(s: &str) -> Option<Ms> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: Ms = n.parse().ok().filter(|n| *n > 0)?;
    n.checked_mul(unit_ms(unit)?)
}

fn unit_ms(unit: &str) -> Option<Ms> {
    Some(match unit {
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => DAY,
        _ => return None,
    })
}

/// `HH:MM` as minutes after midnight.
pub fn hhmm_minutes(s: &str) -> Option<u32> {
    if !crate::files::is_hhmm(s) {
        return None;
    }
    let h: u32 = s[..2].parse().ok()?;
    let m: u32 = s[3..].parse().ok()?;
    Some(h * 60 + m)
}

/// `rate = "<n>/<s|m|h|d>"`: at most `n` fires per fixed window of one unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    /// Fires per window.
    pub n: u32,
    /// The window, in milliseconds.
    pub per_ms: Ms,
}

impl Rate {
    /// Parses `6/h`.
    pub fn parse(s: &str) -> Option<Rate> {
        let (n, u) = s.split_once('/')?;
        Some(Rate {
            n: n.parse().ok().filter(|n| *n > 0)?,
            per_ms: unit_ms(u)?,
        })
    }

    /// The start of the window `now` lies in (UTC, aligned to the unit).
    pub fn window(&self, now: Ms) -> Ms {
        now.div_euclid(self.per_ms) * self.per_ms
    }
}

/// The rate of an `on` rule without one: 60 per hour. A rule that fires on every
/// event of a busy kind would otherwise run without bound.
pub const DEFAULT_RATE: Rate = Rate {
    n: 60,
    per_ms: 3_600_000,
};

/// `on` matches an event kind: the kind itself, or `<prefix>.*` for every kind under the
/// prefix (the syntax of `kinds` in `events.read`).
pub fn on_matches(pattern: &str, kind: &str) -> bool {
    match pattern.strip_suffix(".*") {
        Some(prefix) => {
            kind.len() > prefix.len()
                && kind.starts_with(prefix)
                && kind.as_bytes()[prefix.len()] == b'.'
        }
        None => pattern == kind,
    }
}

/// What a schedule says now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing to do.
    Nothing,
    /// Fire for the period that starts at `window`; `late` when herdd sees it later than
    /// [`ON_TIME`] after its start; `missed` periods before it were never fired.
    Fire {
        /// The period's start (UTC).
        window: Ms,
        /// Seen late.
        late: bool,
        /// Older periods since the last decided one that are not fired.
        missed: u32,
    },
    /// The period that starts at `window` is too old to fire: skip it with a notice.
    Missed {
        /// The period's start (UTC).
        window: Ms,
    },
}

/// What a schedule trigger says at `now`. `last` is the start of the newest period already
/// fired or skipped (the store's `rule:<id>` counters), `known_since` when the acknowledged
/// copy that holds the rule came into force, `offset` the local offset in seconds at an
/// instant. An `On` trigger is not a schedule: always [`Due::Nothing`].
pub fn due(
    t: &Trigger,
    last: Option<Ms>,
    known_since: Option<Ms>,
    now: Ms,
    offset: &dyn Fn(Ms) -> i32,
) -> Due {
    match t {
        Trigger::On(_) => Due::Nothing,
        Trigger::Every(iv) => {
            let iv = (*iv).max(1000);
            let Some(w) = last else {
                return Due::Fire {
                    window: now,
                    late: false,
                    missed: 0,
                };
            };
            if now < w + iv {
                return Due::Nothing;
            }
            let k = (now - w) / iv;
            let window = w + k * iv;
            judge(window, now, (k - 1).clamp(0, u32::MAX as Ms) as u32)
        }
        Trigger::At { minute, days } => {
            let Some(start) = latest_at(*minute, days, now, offset) else {
                return Due::Nothing;
            };
            match last {
                Some(w) if w >= start => Due::Nothing,
                Some(w) => {
                    let missed = count_at(*minute, days, w, start, offset);
                    judge(start, now, missed)
                }
                None if known_since.is_some_and(|k| start < k) => Due::Nothing,
                None => judge(start, now, 0),
            }
        }
    }
}

fn judge(window: Ms, now: Ms, missed: u32) -> Due {
    let late_by = now - window;
    if late_by > LATE_LIMIT {
        Due::Missed { window }
    } else {
        Due::Fire {
            window,
            late: late_by > ON_TIME,
            missed,
        }
    }
}

/// Monday = 0 for a day number (days since 1970-01-01, a Thursday).
fn weekday(day: Ms) -> usize {
    (day + 3).rem_euclid(7) as usize
}

/// The UTC instant of local `minute` on local day `day`.
///
/// Where daylight saving time changes the clock that night:
/// - a time the clock shows twice (it is set back) is the first of the two;
/// - a time the clock never shows (it jumps forward over it) is the instant of the jump, the
///   first minute after the gap: `02:30` in a night that goes from `02:00` to `03:00` is `03:00`.
fn instant(day: Ms, minute: u32, offset: &dyn Fn(Ms) -> i32) -> Ms {
    let local = day * DAY + Ms::from(minute) * 60_000;
    // The offsets in force a day either side hold every offset of that local time: no zone is
    // more than a day from UTC, and none changes its clock twice in two days.
    let around = [offset(local - DAY), offset(local), offset(local + DAY)];
    let first = around
        .iter()
        .map(|o| local - Ms::from(*o) * 1000)
        .filter(|t| Ms::from(offset(*t)) * 1000 == local - *t)
        .min();
    if let Some(t) = first {
        return t;
    }
    // In a gap: the clock jumps from before `local` to after it. Find the jump between the
    // instant `local` would be on the later offset and the one it would be on the earlier.
    let (lo_off, hi_off) = (
        around.iter().copied().max().unwrap_or(0),
        around.iter().copied().min().unwrap_or(0),
    );
    let (mut lo, mut hi) = (
        local - Ms::from(lo_off) * 1000,
        local - Ms::from(hi_off) * 1000,
    );
    let before = offset(lo);
    if offset(hi) == before {
        return local - Ms::from(offset(local)) * 1000;
    }
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if offset(mid) == before {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi
}

/// The newest scheduled instant at or before `now` (looking back at most 8 days).
pub fn latest_at(minute: u32, days: &[bool; 7], now: Ms, offset: &dyn Fn(Ms) -> i32) -> Option<Ms> {
    let today = (now + Ms::from(offset(now)) * 1000).div_euclid(DAY);
    (0..9)
        .map(|back| today + 1 - back)
        .filter(|d| days[weekday(*d)])
        .map(|d| instant(d, minute, offset))
        .find(|t| *t <= now)
}

/// The next scheduled instant after `now` (looking ahead at most 8 days).
pub fn next_at(minute: u32, days: &[bool; 7], now: Ms, offset: &dyn Fn(Ms) -> i32) -> Option<Ms> {
    let today = (now + Ms::from(offset(now)) * 1000).div_euclid(DAY);
    (0..9)
        .map(|ahead| today - 1 + ahead)
        .filter(|d| days[weekday(*d)])
        .map(|d| instant(d, minute, offset))
        .find(|t| *t > now)
}

/// Scheduled instants strictly between `after` and `before` (capped at 1000).
fn count_at(
    minute: u32,
    days: &[bool; 7],
    after: Ms,
    before: Ms,
    offset: &dyn Fn(Ms) -> i32,
) -> u32 {
    let mut n = 0;
    let mut t = after;
    while let Some(next) = next_at(minute, days, t, offset) {
        if next >= before || n >= 1000 {
            break;
        }
        n += 1;
        t = next;
    }
    n
}

/// When a schedule fires next after `now`, given its newest decided period (for the board and
/// the skip notice). `None` for an `on` trigger.
pub fn next_fire(t: &Trigger, last: Option<Ms>, now: Ms, offset: &dyn Fn(Ms) -> i32) -> Option<Ms> {
    match t {
        Trigger::On(_) => None,
        Trigger::Every(iv) => Some(match last {
            None => now,
            Some(w) if now < w + iv => w + iv,
            Some(w) => w + ((now - w) / iv + 1) * iv,
        }),
        Trigger::At { minute, days } => next_at(*minute, days, now, offset),
    }
}

/// When an opening of a lane's schedule ends, given its start (the instant of local `from`):
/// the local time `until`, on the same local day when `until` is later than `from`, else on
/// the next day. On a night the clock jumps over both `from` and `until` (`02:00` to `03:00`
/// on a night that goes from `02:00` to `03:00`), both are the instant of the jump: the end is
/// the start, and that opening has no length.
pub fn opening_end(start: Ms, from: u32, until: u32, offset: &dyn Fn(Ms) -> i32) -> Ms {
    let day = (start + Ms::from(offset(start)) * 1000).div_euclid(DAY);
    if until > from {
        instant(day, until, offset)
    } else {
        instant(day + 1, until, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: Ms = 3_600_000;
    const M: Ms = 60_000;
    // 2026-11-30 is a Monday. Midnight UTC.
    const MON: Ms = 1_795_996_800_000;

    fn utc(_: Ms) -> i32 {
        0
    }

    fn plus2(_: Ms) -> i32 {
        7200
    }

    fn at(minute: u32, days: &[usize]) -> Trigger {
        let mut d = [false; 7];
        for i in days {
            d[*i] = true;
        }
        Trigger::At { minute, days: d }
    }

    #[test]
    fn the_test_monday_is_a_monday() {
        assert_eq!(weekday(MON / DAY), 0);
        assert_eq!(herd_protocol::format_ms(MON), "2026-11-30T00:00:00.000Z");
    }

    #[test]
    fn intervals_rates_and_patterns_parse() {
        assert_eq!(interval_ms("30m"), Some(30 * M));
        assert_eq!(interval_ms("168h"), Some(168 * H));
        assert_eq!(interval_ms("2d"), Some(2 * DAY));
        assert_eq!(interval_ms("0h"), None);
        assert_eq!(interval_ms("h"), None);
        assert_eq!(interval_ms("5w"), None);
        assert_eq!(Rate::parse("6/h"), Some(Rate { n: 6, per_ms: H }));
        assert_eq!(Rate::parse("0/h"), None);
        assert_eq!(Rate::parse("6/w"), None);
        assert!(on_matches("notice.raised", "notice.raised"));
        assert!(on_matches("signal.*", "signal.pr.merged"));
        assert!(on_matches("signal.pr.*", "signal.pr.merged"));
        assert!(!on_matches("signal.pr.*", "signal.prx"));
        assert!(!on_matches("notice.raised", "notice.raisedx"));
        assert_eq!(hhmm_minutes("08:30"), Some(510));
        assert_eq!(hhmm_minutes("24:00"), None);
    }

    #[test]
    fn every_fires_at_first_sight_then_once_per_interval() {
        let t = Trigger::Every(H);
        assert_eq!(
            due(&t, None, None, MON, &utc),
            Due::Fire {
                window: MON,
                late: false,
                missed: 0
            }
        );
        // Within the period: nothing, also after a restart (the store remembers MON).
        assert_eq!(due(&t, Some(MON), None, MON + 59 * M, &utc), Due::Nothing);
        assert_eq!(
            due(&t, Some(MON), None, MON + H, &utc),
            Due::Fire {
                window: MON + H,
                late: false,
                missed: 0
            }
        );
        // Down for 3.5 hours: one late fire on the grid, two periods missed.
        assert_eq!(
            due(&t, Some(MON), None, MON + 3 * H + 30 * M, &utc),
            Due::Fire {
                window: MON + 3 * H,
                late: true,
                missed: 2
            }
        );
        assert_eq!(next_fire(&t, Some(MON), MON + 10 * M, &utc), Some(MON + H));
    }

    #[test]
    fn a_long_interval_seen_too_late_is_skipped() {
        let t = Trigger::Every(7 * DAY);
        assert_eq!(
            due(&t, Some(MON), None, MON + 7 * DAY + 13 * H, &utc),
            Due::Missed {
                window: MON + 7 * DAY
            }
        );
        assert_eq!(
            due(&t, Some(MON), None, MON + 7 * DAY + 11 * H, &utc),
            Due::Fire {
                window: MON + 7 * DAY,
                late: true,
                missed: 0
            }
        );
    }

    #[test]
    fn at_fires_on_its_days_in_local_time() {
        // 08:00 on Monday and Thursday, two hours east of UTC: 06:00 UTC.
        let t = at(8 * 60, &[0, 3]);
        let start = MON + 6 * H;
        assert_eq!(due(&t, None, Some(MON), start - M, &plus2), Due::Nothing);
        assert_eq!(
            due(&t, None, Some(MON), start, &plus2),
            Due::Fire {
                window: start,
                late: false,
                missed: 0
            }
        );
        assert_eq!(
            due(&t, Some(start), Some(MON), start + H, &plus2),
            Due::Nothing
        );
        // Tuesday and Wednesday: nothing; Thursday 08:00 local fires.
        assert_eq!(
            due(&t, Some(start), Some(MON), start + 2 * DAY, &plus2),
            Due::Nothing
        );
        assert_eq!(
            due(&t, Some(start), Some(MON), start + 3 * DAY, &plus2),
            Due::Fire {
                window: start + 3 * DAY,
                late: false,
                missed: 0
            }
        );
        assert_eq!(
            next_fire(&t, Some(start), start + H, &plus2),
            Some(start + 3 * DAY)
        );
    }

    #[test]
    fn at_seen_late_fires_once_or_is_skipped() {
        let t = at(8 * 60, &[0]);
        let start = MON + 8 * H;
        // herdd came back at 11:00: one late fire.
        assert_eq!(
            due(&t, Some(start - 7 * DAY), None, start + 3 * H, &utc),
            Due::Fire {
                window: start,
                late: true,
                missed: 0
            }
        );
        // At 21:00: too late, skipped.
        assert_eq!(
            due(&t, Some(start - 7 * DAY), None, start + 13 * H, &utc),
            Due::Missed { window: start }
        );
        // Down for three weeks: the newest Monday only, two missed before it.
        assert_eq!(
            due(&t, Some(start - 21 * DAY), None, start + H, &utc),
            Due::Fire {
                window: start,
                late: true,
                missed: 2
            }
        );
    }

    #[test]
    fn a_period_before_the_rule_was_acknowledged_is_not_its_own() {
        let t = at(8 * 60, &[0]);
        let start = MON + 8 * H;
        assert_eq!(
            due(&t, None, Some(start + H), start + 2 * H, &utc),
            Due::Nothing
        );
        assert_eq!(
            due(&t, None, Some(start - H), start + 2 * H, &utc),
            Due::Fire {
                window: start,
                late: true,
                missed: 0
            }
        );
    }

    #[test]
    fn an_opening_ends_at_its_until_on_the_same_day_or_the_next() {
        let start = MON + 22 * H;
        assert_eq!(opening_end(start, 22 * 60, 7 * 60, &utc), MON + DAY + 7 * H);
        assert_eq!(
            opening_end(MON + 13 * H, 13 * 60, 17 * 60, &utc),
            MON + 17 * H
        );
        // Two hours east of UTC: 22:00 local is 20:00 UTC, 07:00 local is 05:00 UTC.
        assert_eq!(
            opening_end(MON + 20 * H, 22 * 60, 7 * 60, &plus2),
            MON + DAY + 5 * H
        );
    }

    fn zone(name: &str) -> impl Fn(Ms) -> i32 {
        let z = crate::zone::Zone::load(name).unwrap();
        move |t| z.offset_s(t)
    }

    const S: Ms = 1000;
    /// 2026-03-29, a Sunday: Paris goes from 02:00 (+1) to 03:00 (+2) at 01:00 UTC.
    const PARIS_SPRING: Ms = 1_774_742_400 * S;
    /// 2026-10-25, a Sunday: Paris goes back from 03:00 (+2) to 02:00 (+1) at 01:00 UTC.
    const PARIS_FALL: Ms = 1_792_886_400 * S;
    /// 2026-03-08, a Sunday: New York goes from 02:00 (-5) to 03:00 (-4) at 07:00 UTC.
    const NY_SPRING: Ms = 1_772_928_000 * S;
    /// 2026-11-01, a Sunday: New York goes back from 02:00 (-4) to 01:00 (-5) at 06:00 UTC.
    const NY_FALL: Ms = 1_793_491_200 * S;

    #[test]
    fn a_time_the_clock_skips_is_the_first_minute_after_the_jump() {
        let paris = zone("Europe/Paris");
        let ny = zone("America/New_York");
        // 02:30 doesn't exist that night: it is 03:00, the instant of the jump, in either
        // hemisphere of UTC.
        assert_eq!(instant(PARIS_SPRING / DAY, 150, &paris), PARIS_SPRING + H);
        assert_eq!(instant(NY_SPRING / DAY, 150, &ny), NY_SPRING + 7 * H);
        // The edges of the gap: 01:59 is still the old offset, 03:00 the new.
        assert_eq!(
            instant(PARIS_SPRING / DAY, 119, &paris),
            PARIS_SPRING + 59 * M
        );
        assert_eq!(instant(PARIS_SPRING / DAY, 180, &paris), PARIS_SPRING + H);
        assert_eq!(instant(PARIS_SPRING / DAY, 120, &paris), PARIS_SPRING + H);
        // The days around it keep their own offsets.
        assert_eq!(
            instant(PARIS_SPRING / DAY - 1, 150, &paris),
            PARIS_SPRING - DAY + 90 * M
        );
        assert_eq!(
            instant(PARIS_SPRING / DAY + 1, 150, &paris),
            PARIS_SPRING + DAY + 30 * M
        );
    }

    #[test]
    fn a_time_the_clock_shows_twice_is_the_first() {
        let paris = zone("Europe/Paris");
        let ny = zone("America/New_York");
        // 02:30 comes at 00:30 UTC (+2) and again at 01:30 UTC (+1): the first.
        assert_eq!(instant(PARIS_FALL / DAY, 150, &paris), PARIS_FALL + 30 * M);
        // 01:30 comes at 05:30 UTC (-4) and again at 06:30 UTC (-5): the first.
        assert_eq!(instant(NY_FALL / DAY, 90, &ny), NY_FALL + 5 * H + 30 * M);
        // Past the doubled hour the new offset holds.
        assert_eq!(
            instant(PARIS_FALL / DAY, 4 * 60, &paris),
            PARIS_FALL + 3 * H
        );
    }

    #[test]
    fn a_daily_schedule_fires_once_each_night_across_both_changes() {
        // Every day at 02:30, Paris time.
        let paris = zone("Europe/Paris");
        let t = at(150, &[0, 1, 2, 3, 4, 5, 6]);
        // Spring: the night before at 00:30 UTC, the night of the jump at 03:00 local, once.
        let before = PARIS_SPRING - DAY + 90 * M;
        let jump = PARIS_SPRING + H;
        assert_eq!(next_fire(&t, Some(before), before + M, &paris), Some(jump));
        assert_eq!(due(&t, Some(before), None, jump - M, &paris), Due::Nothing);
        assert_eq!(
            due(&t, Some(before), None, jump, &paris),
            Due::Fire {
                window: jump,
                late: false,
                missed: 0
            }
        );
        assert_eq!(
            due(&t, Some(jump), None, jump + 2 * H, &paris),
            Due::Nothing
        );
        assert_eq!(
            next_fire(&t, Some(jump), jump + M, &paris),
            Some(PARIS_SPRING + DAY + 30 * M)
        );
        // Fall: once, at the first 02:30; the second 02:30 an hour later fires nothing.
        let first = PARIS_FALL + 30 * M;
        assert_eq!(
            due(&t, Some(first - DAY), None, first, &paris),
            Due::Fire {
                window: first,
                late: false,
                missed: 0
            }
        );
        assert_eq!(due(&t, Some(first), None, first + H, &paris), Due::Nothing);
        assert_eq!(
            due(&t, Some(first), None, first + H + M, &paris),
            Due::Nothing
        );
        assert_eq!(
            next_fire(&t, Some(first), first + H, &paris),
            Some(PARIS_FALL + DAY + 90 * M)
        );
    }

    #[test]
    fn an_opening_ends_by_the_same_rule() {
        let paris = zone("Europe/Paris");
        // From 22:00 on Saturday until 02:30: the clock skips 02:30, so it ends at the jump.
        let sat = PARIS_SPRING - DAY;
        assert_eq!(
            opening_end(sat + 21 * H, 22 * 60, 150, &paris),
            PARIS_SPRING + H
        );
        // In the fall it ends at the first 02:30.
        let sat = PARIS_FALL - DAY;
        assert_eq!(
            opening_end(sat + 20 * H, 22 * 60, 150, &paris),
            PARIS_FALL + 30 * M
        );
    }

    /// 2026-03-27, a Friday: Jerusalem goes from 02:00 (+2) to 03:00 (+3) at 00:00 UTC.
    const JERUSALEM_SPRING: Ms = 1_774_569_600 * S;

    /// Each zone's spring night, with the instant of its jump from 02:00 to 03:00.
    fn spring_nights() -> [(&'static str, Ms, Ms); 3] {
        [
            ("Europe/Paris", PARIS_SPRING, PARIS_SPRING + H),
            ("America/New_York", NY_SPRING, NY_SPRING + 7 * H),
            ("Asia/Jerusalem", JERUSALEM_SPRING, JERUSALEM_SPRING),
        ]
    }

    #[test]
    fn an_opening_the_clock_jumps_over_has_no_length() {
        for (name, night, jump) in spring_nights() {
            let z = zone(name);
            let day = night / DAY;
            // From 02:00 until 03:00, or 02:15 until 02:45: the clock never shows either, so
            // both are the jump, and the opening ends where it starts. It never runs on to the
            // next day's 03:00.
            for (from, until) in [(120, 180), (135, 165)] {
                let start = instant(day, from, &z);
                assert_eq!(start, jump, "{name} {from}");
                assert_eq!(opening_end(start, from, until, &z), start, "{name} {from}");
            }
            // Only `until` in the gap: from 01:00 it ends at the jump, an hour later.
            let start = instant(day, 60, &z);
            assert_eq!(start, jump - H, "{name}");
            assert_eq!(opening_end(start, 60, 150, &z), jump, "{name}");
            // Only `from` in the gap: it opens at the jump and ends at 04:00, an hour later.
            assert_eq!(opening_end(jump, 150, 240, &z), jump + H, "{name}");
            // `until` at or before `from` is the next morning, though both are the jump.
            assert_eq!(
                opening_end(jump, 180, 120, &z),
                instant(day + 1, 120, &z),
                "{name}"
            );
            assert_eq!(
                opening_end(jump, 150, 135, &z),
                instant(day + 1, 135, &z),
                "{name}"
            );
        }
    }

    #[test]
    fn an_on_trigger_is_no_schedule() {
        assert_eq!(
            due(&Trigger::On("notice.raised".into()), None, None, MON, &utc),
            Due::Nothing
        );
    }

    #[test]
    fn the_rate_window_is_aligned_to_its_unit() {
        let r = Rate::parse("6/h").unwrap();
        assert_eq!(r.window(MON + 30 * M), MON);
        assert_eq!(r.window(MON + H + 1), MON + H);
    }
}

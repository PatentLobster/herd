//! Time zones by IANA name (profile.md section 3, "Schedules"): the offset from UTC at an
//! instant, read from the machine's time zone database (`$TZDIR`, else `/usr/share/zoneinfo`).
//!
//! A zone's file (TZif, RFC 8536) lists its transitions. Past the last one, the POSIX TZ rule
//! in the file's footer says when daylight saving time starts and ends each year.

use std::path::PathBuf;

use herd_protocol::Ms;

/// The longest zone name herd reads.
pub const NAME_MAX: usize = 64;

/// The most transitions herd reads from one file (real files have a few hundred).
const TRANSITIONS_MAX: usize = 4096;

/// A time zone, as its file describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    /// Transition instants, seconds since the epoch, ascending.
    times: Vec<i64>,
    /// The offset (seconds east of UTC) from each transition on.
    after: Vec<i32>,
    /// The offset before the first transition.
    before: i32,
    /// The rule past the last transition, from the footer.
    rule: Option<Rule>,
}

/// Whether `name` reads as an IANA zone name: parts of letters, digits, `_`, `+` and `-`
/// joined by `/`, such as `Europe/Paris`, `America/Argentina/Buenos_Aires` or `UTC`.
pub fn valid_name(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-'))
                && part.bytes().any(|c| c.is_ascii_alphabetic())
        })
}

/// Where the machine keeps its zone files.
fn dir() -> PathBuf {
    std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/zoneinfo"))
}

impl Zone {
    /// Reads the zone `name` from the machine's time zone database.
    pub fn load(name: &str) -> Result<Zone, String> {
        if !valid_name(name) {
            return Err(format!(
                "{name:?} is not a time zone name like Europe/Paris"
            ));
        }
        let path = dir().join(name);
        let bytes = std::fs::read(&path)
            .map_err(|_| format!("this machine has no time zone named {name}"))?;
        Zone::parse(&bytes).map_err(|e| format!("time zone {name}: {e}"))
    }

    /// Reads a TZif file (versions 1 to 4).
    pub fn parse(b: &[u8]) -> Result<Zone, String> {
        let (version, counts) = header(b, 0)?;
        let v1 = block_len(&counts, 4);
        if version == 0 {
            return block(b, 44, &counts, 4).map(|(z, _)| z);
        }
        let at = 44 + v1;
        let (_, counts) = header(b, at)?;
        let (mut zone, end) = block(b, at + 44, &counts, 8)?;
        // The footer: a newline, a POSIX TZ string (maybe empty), a newline.
        let rest = b.get(end..).unwrap_or_default();
        if let Some(text) = rest
            .strip_prefix(b"\n")
            .and_then(|r| r.split(|c| *c == b'\n').next())
        {
            let text = std::str::from_utf8(text).map_err(|_| "a footer that isn't text")?;
            if !text.is_empty() {
                zone.rule = Some(
                    Rule::parse(text).ok_or_else(|| format!("a rule herd can't read: {text}"))?,
                );
            }
        }
        Ok(zone)
    }

    /// A zone at a fixed offset, with no transitions (tests).
    pub fn fixed(offset_s: i32) -> Zone {
        Zone {
            times: Vec::new(),
            after: Vec::new(),
            before: offset_s,
            rule: None,
        }
    }

    /// Seconds east of UTC at `utc_ms`.
    pub fn offset_s(&self, utc_ms: Ms) -> i32 {
        let t = utc_ms.div_euclid(1000);
        match (self.times.first(), self.times.last()) {
            (Some(first), _) if t < *first => self.before,
            (Some(_), Some(last)) if t < *last => {
                let i = self.times.partition_point(|x| *x <= t);
                self.after[i - 1]
            }
            _ => match &self.rule {
                Some(rule) => rule.offset(t),
                None => self.after.last().copied().unwrap_or(self.before),
            },
        }
    }
}

/// The version (0 for 1, else the digit) and the six counts of the header at `at`: isutcnt,
/// isstdcnt, leapcnt, timecnt, typecnt, charcnt.
fn header(b: &[u8], at: usize) -> Result<(u8, [usize; 6]), String> {
    let h = b
        .get(at..at + 44)
        .ok_or("a file too short for its header")?;
    if &h[..4] != b"TZif" {
        return Err("not a TZif file".into());
    }
    let version = match h[4] {
        0 => 0,
        v @ b'2'..=b'9' => v - b'0',
        _ => return Err("a TZif version herd doesn't know".into()),
    };
    let mut counts = [0usize; 6];
    for (i, c) in counts.iter_mut().enumerate() {
        let o = 20 + 4 * i;
        *c = u32::from_be_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]) as usize;
    }
    if counts[3] > TRANSITIONS_MAX || counts[4] == 0 || counts[4] > 256 {
        return Err("a header with counts herd doesn't take".into());
    }
    Ok((version, counts))
}

/// The bytes of a data block with times of `width` bytes.
fn block_len(c: &[usize; 6], width: usize) -> usize {
    let [isut, isstd, leap, time, types, chars] = *c;
    time * (width + 1) + types * 6 + chars + leap * (width + 4) + isstd + isut
}

/// The zone the data block at `at` describes, and where the block ends.
fn block(b: &[u8], at: usize, c: &[usize; 6], width: usize) -> Result<(Zone, usize), String> {
    let end = at + block_len(c, width);
    let d = b
        .get(at..end)
        .ok_or("a file shorter than its header says")?;
    let (time, types) = (c[3], c[4]);
    let offsets: Vec<i32> = (0..types)
        .map(|i| {
            let o = time * (width + 1) + 6 * i;
            i32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
        })
        .collect();
    let mut times = Vec::with_capacity(time);
    let mut after = Vec::with_capacity(time);
    for i in 0..time {
        let o = i * width;
        let t = match width {
            4 => i64::from(i32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])),
            _ => i64::from_be_bytes(d[o..o + 8].try_into().map_err(|_| "a short time")?),
        };
        if times.last().is_some_and(|l| *l >= t) {
            return Err("transitions out of order".into());
        }
        let idx = usize::from(d[time * width + i]);
        times.push(t);
        after.push(
            *offsets
                .get(idx)
                .ok_or("a transition to a type that isn't there")?,
        );
    }
    let zone = Zone {
        times,
        after,
        before: offsets[0],
        rule: None,
    };
    Ok((zone, end))
}

// ------------------------------------------------------------------ the POSIX TZ rule

/// A POSIX TZ string: a standard offset and, for a zone with daylight saving time, its offset
/// and the days and times it starts and ends.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    std: i32,
    dst: Option<Dst>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Dst {
    offset: i32,
    start: (Day, i32),
    end: (Day, i32),
}

/// A day of the year, as the rule writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Day {
    /// `Jn`: 1 to 365, never counting 29 February.
    Julian(u16),
    /// `n`: 0 to 365, counting 29 February.
    Zero(u16),
    /// `Mm.w.d`: day `d` (0 Sunday) of week `w` (5 the last) of month `m`.
    Month(u8, u8, u8),
}

struct Text<'a> {
    b: &'a [u8],
    at: usize,
}

impl Text<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let ok = self.peek() == Some(c);
        if ok {
            self.at += 1;
        }
        ok
    }

    fn number(&mut self, max_digits: usize) -> Option<u32> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) && self.at - start < max_digits {
            self.at += 1;
        }
        std::str::from_utf8(&self.b[start..self.at])
            .ok()?
            .parse()
            .ok()
    }

    /// A zone abbreviation: letters, or anything but `>` between `<` and `>`.
    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while self.peek().is_some_and(|c| c != b'>') {
                self.at += 1;
            }
            return self.eat(b'>').then_some(());
        }
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.at += 1;
        }
        (self.at > start).then_some(())
    }

    /// `[+-]hh[:mm[:ss]]` in seconds, with hours up to `max_h`.
    fn hms(&mut self, max_h: u32) -> Option<i32> {
        let sign = if self.eat(b'-') {
            -1
        } else {
            self.eat(b'+');
            1
        };
        let h = self.number(3).filter(|h| *h <= max_h)?;
        let mut s = h * 3600;
        if self.eat(b':') {
            s += self.number(2).filter(|m| *m < 60)? * 60;
            if self.eat(b':') {
                s += self.number(2).filter(|x| *x < 60)?;
            }
        }
        Some(sign * s as i32)
    }

    /// A day and an optional `/time` (02:00 when left out).
    fn when(&mut self) -> Option<(Day, i32)> {
        let day = if self.eat(b'M') {
            let m = self.number(2).filter(|m| (1..=12).contains(m))?;
            self.eat(b'.').then_some(())?;
            let w = self.number(1).filter(|w| (1..=5).contains(w))?;
            self.eat(b'.').then_some(())?;
            let d = self.number(1).filter(|d| *d <= 6)?;
            Day::Month(m as u8, w as u8, d as u8)
        } else if self.eat(b'J') {
            Day::Julian(self.number(3).filter(|n| (1..=365).contains(n))? as u16)
        } else {
            Day::Zero(self.number(3).filter(|n| *n <= 365)? as u16)
        };
        let time = if self.eat(b'/') { self.hms(167)? } else { 7200 };
        Some((day, time))
    }
}

impl Rule {
    fn parse(s: &str) -> Option<Rule> {
        let mut t = Text {
            b: s.as_bytes(),
            at: 0,
        };
        t.name()?;
        // POSIX offsets are west of UTC; herd keeps them east.
        let std = -t.hms(24)?;
        if t.peek().is_none() {
            return Some(Rule { std, dst: None });
        }
        t.name()?;
        let offset = match t.peek() {
            Some(b',') => std + 3600,
            _ => -t.hms(24)?,
        };
        t.eat(b',').then_some(())?;
        let start = t.when()?;
        t.eat(b',').then_some(())?;
        let end = t.when()?;
        (t.peek().is_none()).then_some(Rule {
            std,
            dst: Some(Dst { offset, start, end }),
        })
    }

    /// Seconds east of UTC at `t` (seconds since the epoch).
    fn offset(&self, t: i64) -> i32 {
        let Some(dst) = &self.dst else {
            return self.std;
        };
        let (year, _, _) = civil((t + i64::from(self.std)).div_euclid(86_400));
        // The start is in standard time, the end in daylight saving time.
        let start =
            day_of(year, dst.start.0) * 86_400 + i64::from(dst.start.1) - i64::from(self.std);
        let end = day_of(year, dst.end.0) * 86_400 + i64::from(dst.end.1) - i64::from(dst.offset);
        let summer = if start < end {
            start <= t && t < end
        } else {
            !(end <= t && t < start)
        };
        if summer {
            dst.offset
        } else {
            self.std
        }
    }
}

fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn month_days(y: i64, m: i64) -> i64 {
    match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a date (H. Hinnant's `days_from_civil`).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number (H. Hinnant's `civil_from_days`).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The day number of a rule's day in `year`.
fn day_of(year: i64, day: Day) -> i64 {
    let jan1 = days(year, 1, 1);
    match day {
        Day::Zero(n) => jan1 + i64::from(n),
        Day::Julian(n) => jan1 + i64::from(n) - 1 + i64::from(leap(year) && n >= 60),
        Day::Month(m, w, d) => {
            let first = days(year, i64::from(m), 1);
            // 1970-01-01 was a Thursday; Sunday is 0.
            let weekday = (first + 4).rem_euclid(7);
            let mut day = (i64::from(d) - weekday).rem_euclid(7) + 7 * (i64::from(w) - 1);
            if day >= month_days(year, i64::from(m)) {
                day -= 7;
            }
            first + day
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(s: &str) -> Rule {
        Rule::parse(s).unwrap_or_else(|| panic!("{s} parses"))
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1), 11_017);
        assert_eq!(civil(11_017), (2000, 3, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        // The last Sunday of March 2050 is the 27th; the second Sunday the 13th.
        assert_eq!(civil(day_of(2050, Day::Month(3, 5, 0))), (2050, 3, 27));
        assert_eq!(civil(day_of(2050, Day::Month(3, 2, 0))), (2050, 3, 13));
        // J60 is 1 March, leap year or not; 59 counts 29 February.
        assert_eq!(civil(day_of(2048, Day::Julian(60))), (2048, 3, 1));
        assert_eq!(civil(day_of(2048, Day::Zero(59))), (2048, 2, 29));
    }

    /// Known answers from the tz database for instants past every file's last transition,
    /// so only the rule decides.
    #[test]
    fn rules_give_the_offsets_of_the_tz_database() {
        let paris = rule("CET-1CEST,M3.5.0,M10.5.0/3");
        assert_eq!(paris.offset(2_531_955_540), 3600);
        assert_eq!(paris.offset(2_531_955_600), 7200);
        assert_eq!(paris.offset(2_550_704_340), 7200);
        assert_eq!(paris.offset(2_550_704_400), 3600);
        let ny = rule("EST5EDT,M3.2.0,M11.1.0");
        assert_eq!(ny.offset(2_530_767_540), -18_000);
        assert_eq!(ny.offset(2_530_767_600), -14_400);
        assert_eq!(ny.offset(2_551_327_140), -14_400);
        assert_eq!(ny.offset(2_551_327_200), -18_000);
        // The southern hemisphere: summer spans the new year.
        let sydney = rule("AEST-10AEDT,M10.1.0,M4.1.0/3");
        assert_eq!(sydney.offset(2_532_527_940), 39_600);
        assert_eq!(sydney.offset(2_532_528_000), 36_000);
        assert_eq!(sydney.offset(2_548_252_740), 36_000);
        assert_eq!(sydney.offset(2_548_252_800), 39_600);
        assert_eq!(sydney.offset(2_524_608_000), 39_600);
        assert_eq!(sydney.offset(2_540_246_400), 36_000);
        // A start after midnight of the next day (26:00) and a Thursday rule.
        let jerusalem = rule("IST-2IDT,M3.4.4/26,M10.5.0");
        assert_eq!(jerusalem.offset(2_531_779_140), 7200);
        assert_eq!(jerusalem.offset(2_531_779_200), 10_800);
        assert_eq!(jerusalem.offset(2_550_697_140), 10_800);
        assert_eq!(jerusalem.offset(2_550_697_200), 7200);
        // No daylight saving time, quoted names, half hours.
        assert_eq!(rule("<-03>3").offset(2_524_608_000), -10_800);
        assert_eq!(rule("IST-5:30").offset(2_537_654_400), 19_800);
        assert_eq!(rule("UTC0").offset(0), 0);
        for bad in [
            "",
            "CET",
            "CET-1CEST,M3.5.0",
            "CET-1CEST,M13.5.0,M10.5.0",
            "1",
        ] {
            assert_eq!(Rule::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_checked_before_any_file_is_read() {
        for good in [
            "UTC",
            "Europe/Paris",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+3",
        ] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "Europe/../../x",
            "Europe//Paris",
            "a b",
            "12",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(Zone::load("../../etc/passwd").is_err());
        assert!(Zone::load("Nowhere/Atlantis").is_err());
    }

    /// The machine's own zone files, before and past their last transition, against known
    /// answers of the tz database.
    #[test]
    fn the_machines_zone_files_read_as_the_tz_database_says() {
        let at = |name: &str, s: i64| Zone::load(name).unwrap().offset_s(s * 1000);
        assert_eq!(at("Europe/Paris", 1_774_745_940), 3600);
        assert_eq!(at("Europe/Paris", 1_774_746_000), 7200);
        assert_eq!(at("Europe/Paris", 1_792_889_940), 7200);
        assert_eq!(at("Europe/Paris", 1_792_890_000), 3600);
        assert_eq!(at("Europe/Paris", 2_550_704_340), 7200);
        assert_eq!(at("Europe/Paris", 2_550_704_400), 3600);
        assert_eq!(at("Europe/Paris", -2_208_988_800), 561);
        assert_eq!(at("America/New_York", 2_530_767_600), -14_400);
        assert_eq!(at("Australia/Sydney", 2_540_246_400), 36_000);
        assert_eq!(at("Asia/Kolkata", 2_537_654_400), 19_800);
        assert_eq!(at("UTC", 2_524_608_000), 0);
        assert!(Zone::load("Europe").is_err(), "a folder is no zone");
        assert_eq!(Zone::fixed(7200).offset_s(0), 7200);
    }
}

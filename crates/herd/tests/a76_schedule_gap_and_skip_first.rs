//! A lane's schedule on the night daylight saving time skips its hour, and Lit with a skip
//! (profile.md section 3, "Schedules"). An opening whose `from` and `until` both fall in the
//! hour the clock jumps over has no length: it doesn't open (`lane.skipped`, why `clock`), and
//! never runs on to the next day's `until` or the lane's `max_hours`. `herd lane NAME lit
//! --skip-next` skips before it turns the lane Lit, so the opening it skips can't open between
//! the two. On the fake herdr with herdd in process; the clock is the system clock moved
//! forward by the test ([`common::ShiftClock`]), and the local zone is UTC.

mod common;

use std::time::Duration;

use common::*;
use herd_profile::zone::Zone;
use herd_protocol::format_ms;
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const T: Duration = Duration::from_secs(10);

/// `HH:MM` of an instant on UTC's clock (add a zone's offset first for that zone's).
fn hhmm(local: i64) -> String {
    let m = local.div_euclid(MIN).rem_euclid(24 * 60);
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// The next instant after `after` at which `zone`'s clock jumps forward, with its offsets (in
/// seconds) before and after.
fn next_jump(zone: &Zone, after: i64) -> (i64, i32, i32) {
    let mut t = after - after.rem_euclid(HOUR) + HOUR;
    loop {
        let (a, b) = (zone.offset_s(t - HOUR), zone.offset_s(t));
        if b > a {
            let (mut lo, mut hi) = (t - HOUR, t);
            while hi - lo > 1 {
                let mid = lo + (hi - lo) / 2;
                if zone.offset_s(mid) == a {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return (hi, a, b);
        }
        t += HOUR;
    }
}

/// A rig with `lanes` added to the example `policy.toml`, started and approved.
async fn started(lanes: &str) -> Rig {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let base = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{base}\n{lanes}")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

async fn lane(r: &mut Rig, name: &str) -> Value {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"]
        .as_array()
        .unwrap_or_else(|| panic!("{shown}"))
        .iter()
        .find(|l| l["name"] == name)
        .cloned()
        .unwrap()
}

async fn payloads(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload.to_value())
        .collect()
}

/// A few passes of the rules loop.
async fn ticks(r: &Rig) {
    tokio::time::sleep(r.timings.rules_tick * 4).await;
}

/// Moves herdd's clock to `at` (never back).
fn move_to(r: &Rig, at: i64) {
    let now = r.clock.advance(0);
    if at > now {
        r.clock.advance(at - now);
    }
}

/// A dark lane that opens from 02:00 until 03:00, Paris time, on the night Paris skips that
/// hour: the opening has no length. It doesn't open, and a notice says why; the board's next
/// opening is the week after, and the lane stays Lit through the day.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a76_an_opening_the_clock_jumps_over_opens_nothing() {
    let paris = Zone::load("Europe/Paris").unwrap();
    let now = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock);
    let (jump, before, after) = next_jump(&paris, now + DAY);
    let (from, until) = (
        hhmm(jump + i64::from(before) * 1000),
        hhmm(jump + i64::from(after) * 1000),
    );
    let day = (jump + i64::from(after) * 1000).div_euclid(DAY);
    let weekday =
        ["mon", "tue", "wed", "thu", "fri", "sat", "sun"][(day + 3).rem_euclid(7) as usize];
    let mut r = started(&format!(
        r#"
[[lane]]
name = "night"
match = {{ kind = "task" }}
dark = {{ "nudge.continue" = "auto", "session.wake" = "auto" }}
max_hours = 8
schedule = {{ days = ["{weekday}"], from = "{from}", until = "{until}", light = "dark", timezone = "Europe/Paris" }}
"#
    ))
    .await;
    // An hour before the jump: the next opening isn't tonight's, which has no length, but
    // the one a week later, an hour long. The web sign-in from months ago has ended.
    move_to(&r, jump - HOUR);
    r.owner = None;
    let week = jump + 7 * DAY - i64::from(after - before) * 1000;
    let s = lane(&mut r, "night").await["schedule"].clone();
    assert_eq!(s["next"], format_ms(week), "{s}");
    assert_eq!(s["ends"], format_ms(week + HOUR), "{s}");
    // The jump: nothing opens, and herd says why.
    move_to(&r, jump + 1000);
    r.until("the opening with no length", T, || async {
        payloads(&r, "lane.skipped")
            .await
            .iter()
            .any(|p| p["why"] == "clock")
    })
    .await;
    let skipped = payloads(&r, "lane.skipped").await;
    let clock = skipped.iter().find(|p| p["why"] == "clock").unwrap();
    assert_eq!(clock["window"], format_ms(jump), "{skipped:?}");
    assert_eq!(clock["by"], "schedule");
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert!(payloads(&r, "notice.raised")
        .await
        .iter()
        .any(|p| p["kind"] == "lane"
            && p["text"]
                .as_str()
                .is_some_and(|t| t.contains("daylight saving time"))));
    // Hours later, inside what max_hours would have allowed: still Lit.
    move_to(&r, jump + 4 * HOUR);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert_eq!(lane(&mut r, "night").await["light"], "lit");
    r.shutdown().await;
}

/// `herd lane NAME lit --skip-next` sends `lane.skip` first and `lane.switch` to Lit after
/// it: once the skip is in, the opening it names can't open, and Lit then ends the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a76_lit_with_skip_next_skips_before_it_turns_the_lane_lit() {
    let now = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock);
    let opens = (now.div_euclid(MIN) + 120) * MIN;
    let mut r = started(&format!(
        r#"
[[lane]]
name = "tasks"
match = {{ kind = "task" }}
dark = {{ "nudge.continue" = "auto", "session.wake" = "auto" }}
max_hours = 8
schedule = {{ days = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], from = "{}", until = "{}", light = "dark" }}
"#,
        hhmm(opens),
        hhmm(opens + 3 * HOUR)
    ))
    .await;
    // The owner's dark, until after tonight's opening would end.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a76_dark_000000001", "kind": "lane.switch",
                   "params": {"lights": {"tasks": "dark"}, "expires_at": format_ms(opens + 4 * HOUR)}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let out = r
        .herd(
            None,
            None,
            &[
                "--id",
                "c_a76_lit_0000000001",
                "lane",
                "tasks",
                "lit",
                "--skip-next",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // Each is done at once: its own events name it as their cause.
    let events: Vec<(i64, String, Option<String>)> = r
        .events()
        .await
        .into_iter()
        .map(|e| (e.seq, e.kind, e.cause))
        .collect();
    let skip = events
        .iter()
        .find(|(_, k, _)| k == "lane.skipped")
        .expect("lane.skipped");
    let lit = events
        .iter()
        .find(|(_, _, c)| c.as_deref() == Some("c_a76_lit_0000000001"))
        .expect("Lit's events");
    assert!(skip.0 < lit.0, "the skip goes before Lit: {events:?}");
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "lit", "{tasks}");
    assert_eq!(tasks["schedule"]["skipped"], format_ms(opens), "{tasks}");
    // Tonight's opening comes and opens nothing.
    move_to(&r, opens + MIN);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    r.shutdown().await;
}

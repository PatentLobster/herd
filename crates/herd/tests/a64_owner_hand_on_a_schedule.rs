//! The owner's hand over a lane's schedule (profile.md section 3, "Schedules"): a switch the
//! owner set, approved or started later stands when the schedule's opening comes, and the
//! opening is skipped with `why: "owner"` and a notice; a switch an earlier opening made is
//! replaced as before. Lit alone doesn't stop the next opening; `herd lane NAME lit
//! --skip-next` ends the switch and skips it. On the fake herdr with herdd in process; the
//! clock is the system clock moved forward by the test ([`common::ShiftClock`]), and the local
//! zone is UTC.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::format_ms;
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const T: Duration = Duration::from_secs(10);

/// `HH:MM` of an instant, UTC.
fn hhmm(t: i64) -> String {
    let m = t.div_euclid(MIN).rem_euclid(24 * 60);
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// The `tasks` lane, which opens dark every day at `from` until `until`.
fn tasks_lane(from: i64, until: i64) -> String {
    format!(
        r#"
[[lane]]
name = "tasks"
match = {{ kind = "task" }}
dim = {{ "nudge.continue" = "click" }}
dark = {{ "nudge.continue" = "auto", "session.wake" = "auto" }}
max_hours = 8
schedule = {{ days = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], from = "{}", until = "{}", light = "dark" }}
"#,
        hhmm(from),
        hhmm(until)
    )
}

/// A rig whose `tasks` lane opens dark every day for three hours, two hours from now. Returns
/// the rig, the example `policy.toml` without the lane, and the first opening's start.
async fn started() -> (Rig, String, i64) {
    let mut r = Rig::prepared().await;
    let opens = (r.clock.advance(0).div_euclid(MIN) + 120) * MIN;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let base = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(
        &pfile,
        format!("{base}\n{}", tasks_lane(opens, opens + 3 * HOUR)),
    )
    .unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, base, opens)
}

async fn lane(r: &mut Rig) -> Value {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "tasks")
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

async fn lane_notices(r: &Rig) -> Vec<String> {
    payloads(r, "notice.raised")
        .await
        .into_iter()
        .filter(|p| p["kind"] == "lane")
        .map(|p| p["text"].as_str().unwrap_or_default().to_string())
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

/// The owner's `lane.switch` from the board.
async fn switch(r: &mut Rig, id: &str, params: Value) -> Value {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "lane.switch", "params": params}),
        )
        .await;
    let c = v["result"]["command"].clone();
    assert_eq!(c["status"], "done", "{v}");
    c
}

/// The owner set the lane dim before its opening: the opening doesn't replace that switch. It
/// is skipped with `why: "owner"`, naming the switch, and a notice says the owner's switch
/// stands. Once that switch has ended, the next opening opens. A switch an opening made is
/// replaced by the next opening, and a later start the owner set stands as their own does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a64_the_owners_switch_stands_and_an_openings_own_is_replaced() {
    let (mut r, base, opens) = started().await;
    // The owner's dim, until an hour into the opening.
    let c = switch(
        &mut r,
        "c_a64_dim_0000000001",
        json!({"lights": {"tasks": "dim"}, "expires_at": format_ms(opens + HOUR)}),
    )
    .await;
    let mine = c["result"]["lights"][0]["grant"]
        .as_str()
        .unwrap()
        .to_string();
    move_to(&r, opens + 1000);
    r.until("the skipped opening", T, || async {
        !payloads(&r, "lane.skipped").await.is_empty()
    })
    .await;
    let skipped = payloads(&r, "lane.skipped").await;
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["why"], "owner", "{skipped:?}");
    assert_eq!(skipped[0]["by"], "schedule");
    assert_eq!(skipped[0]["window"], format_ms(opens));
    assert_eq!(skipped[0]["grant"], mine.as_str());
    assert!(payloads(&r, "lane.opened").await.is_empty());
    let tasks = lane(&mut r).await;
    assert_eq!(tasks["light"], "dim", "{tasks}");
    assert_eq!(tasks["grant"], mine.as_str(), "{tasks}");
    let notices = lane_notices(&r).await;
    let last = notices.last().unwrap();
    assert!(
        last.contains("did not open") && last.contains("your switch stands"),
        "{notices:?}"
    );
    assert!(last.contains(&format_ms(opens + HOUR)), "{last}");
    // Decided once: the opening doesn't come back when the owner's switch ends inside it.
    move_to(&r, opens + 2 * HOUR);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert_eq!(payloads(&r, "lane.skipped").await.len(), 1);
    assert_eq!(lane(&mut r).await["light"], "lit");

    // The next day's opens, with no switch of the owner's live.
    move_to(&r, opens + DAY + 1000);
    r.until("the next opening", T, || async {
        !payloads(&r, "lane.opened").await.is_empty()
    })
    .await;
    let first = payloads(&r, "lane.opened").await[0].clone();
    assert_eq!(first["window"], format_ms(opens + DAY));
    let theirs = first["grant"].as_str().unwrap().to_string();

    // The schedule moves an hour later, approved while that opening's switch is live: the
    // new opening replaces the switch an opening made.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let later = opens + HOUR;
    std::fs::write(
        &pfile,
        format!("{base}\n{}", tasks_lane(later, opens + 3 * HOUR)),
    )
    .unwrap();
    let deadline = std::time::Instant::now() + T;
    loop {
        let v = r.rpc("policy.show", json!({})).await;
        if v["result"]["pending"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no change waits: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.ack_all().await;
    move_to(&r, later + DAY + 1000);
    r.until("the replacing opening", T, || async {
        payloads(&r, "lane.opened").await.len() == 2
    })
    .await;
    let second = payloads(&r, "lane.opened").await[1].clone();
    assert_eq!(second["window"], format_ms(later + DAY), "{second}");
    assert_eq!(second["revoked"], json!([theirs]), "{second}");
    assert_eq!(lane(&mut r).await["grant"], second["grant"]);

    // A later start the owner set opens first the next day, dim: the schedule's opening half
    // an hour later leaves it.
    let starts = later + 2 * DAY - 30 * MIN;
    let c = switch(
        &mut r,
        "c_a64_later_00000001",
        json!({"lights": {"tasks": "dim"}, "starts_at": format_ms(starts),
               "expires_at": format_ms(starts + 3 * HOUR)}),
    )
    .await;
    assert_eq!(c["result"]["starts_at"], format_ms(starts), "{c}");
    move_to(&r, starts + 1000);
    r.until("the later start", T, || async {
        payloads(&r, "lane.opened").await.len() == 3
    })
    .await;
    let started = payloads(&r, "lane.opened").await[2].clone();
    assert_eq!(started["by"], "start", "{started}");
    move_to(&r, later + 2 * DAY + 1000);
    r.until("the second skipped opening", T, || async {
        payloads(&r, "lane.skipped").await.len() == 2
    })
    .await;
    let s = payloads(&r, "lane.skipped").await[1].clone();
    assert_eq!(s["why"], "owner", "{s}");
    assert_eq!(s["grant"], started["grant"], "{s}");
    let tasks = lane(&mut r).await;
    assert_eq!(tasks["light"], "dim", "{tasks}");
    assert_eq!(payloads(&r, "lane.opened").await.len(), 3);
    r.shutdown().await;
}

/// Lit on an open lane ends its switch, and the schedule still opens it the next night. Lit
/// with `--skip-next`, from a shell and at once, ends the switch and skips the next opening;
/// the one after opens as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a64_lit_with_skip_next_also_skips_the_next_opening() {
    let (mut r, _, opens) = started().await;
    move_to(&r, opens + 1000);
    r.until("the opening", T, || async {
        !payloads(&r, "lane.opened").await.is_empty()
    })
    .await;
    // Lit alone: the next opening is still to come.
    let out = r.herd(None, None, &["lane", "tasks", "lit"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let tasks = lane(&mut r).await;
    assert_eq!(tasks["light"], "lit");
    assert_eq!(tasks["schedule"]["next"], format_ms(opens + DAY), "{tasks}");
    assert!(tasks["schedule"].get("skipped").is_none(), "{tasks}");
    move_to(&r, opens + DAY + 1000);
    r.until("the next opening", T, || async {
        payloads(&r, "lane.opened").await.len() == 2
    })
    .await;
    assert_eq!(lane(&mut r).await["light"], "dark");

    // Lit and skip the next opening, from a shell, at once.
    let out = r
        .herd(None, None, &["lane", "tasks", "lit", "--skip-next"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let tasks = lane(&mut r).await;
    assert_eq!(tasks["light"], "lit", "{tasks}");
    assert_eq!(
        tasks["schedule"]["skipped"],
        format_ms(opens + 2 * DAY),
        "{tasks}"
    );
    assert_eq!(
        tasks["schedule"]["next"],
        format_ms(opens + 3 * DAY),
        "{tasks}"
    );
    let skipped = payloads(&r, "lane.skipped").await;
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["why"], "skipped");
    move_to(&r, opens + 2 * DAY + 1000);
    ticks(&r).await;
    assert_eq!(payloads(&r, "lane.opened").await.len(), 2);
    assert_eq!(lane(&mut r).await["light"], "lit");
    move_to(&r, opens + 3 * DAY + 1000);
    r.until("the opening after", T, || async {
        payloads(&r, "lane.opened").await.len() == 3
    })
    .await;
    // `--skip-next` goes with lit only.
    let out = r
        .herd(
            None,
            None,
            &["lane", "tasks", "dark", "--for", "1h", "--skip-next"],
        )
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    r.shutdown().await;
}

//! A lane that opens by itself (profile.md section 3, "Schedules", "A later start" and
//! "Presets"): a schedule in the approved `policy.toml` opens its lane with an event and a
//! notice, a skipped night and a paused herd open nothing, a later start opens on time and Lit
//! cancels one, and a preset with its own length switches its lanes. On the fake herdr with
//! herdd in process; the clock is the system clock moved forward by the test
//! ([`common::ShiftClock`]), so no test waits for a schedule, and the local zone is UTC.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::format_ms;
use herd_testkit::CleanCommand;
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

/// A rig whose `tasks` lane opens dark every day for three hours, two hours from now, and
/// whose preset `evening` turns it dark for three hours. Returns the rig and the first
/// opening's start.
async fn started() -> (Rig, i64) {
    let mut r = Rig::prepared().await;
    let opens = (r.clock.advance(0).div_euclid(MIN) + 120) * MIN;
    let lanes = format!(
        r#"
[[lane]]
name = "tasks"
match = {{ kind = "task" }}
dim = {{ "nudge.continue" = "click" }}
dark = {{ "nudge.continue" = "auto", "session.wake" = "auto" }}
max_hours = 8
schedule = {{ days = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], from = "{}", until = "{}", light = "dark" }}

[[lane]]
name = "research"
match = {{ kind = "research" }}
dark = {{ "nudge.continue" = "auto" }}
max_hours = 2

[presets.evening]
lights = {{ tasks = "dark" }}
for = "3h"
"#,
        hhmm(opens),
        hhmm(opens + 3 * HOUR)
    );
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{lanes}")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, opens)
}

/// `herd` from a plain shell whose local zone is UTC, as the rig's herdd has it.
async fn shell(r: &Rig, args: &[&str]) -> herd_testkit::Output {
    let bin = herd_bin();
    let c = CleanCommand::new(&bin, &r.home.home)
        .path_prepend(bin.parent().unwrap())
        .env("TZ", "UTC");
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        c.run(&a)
    })
    .await
    .unwrap()
}

async fn lane(r: &mut Rig, name: &str) -> Value {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"]
        .as_array()
        .unwrap()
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

/// The approved schedule opens its lane at its time: a switch of the dark table until the
/// schedule's end, `lane.opened` and one notice, once. After herd slept through openings,
/// only the newest opens, late, and says how many it missed; one whose window ended opens
/// nothing and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a49_a_schedule_opens_its_lane_with_an_event_and_a_notice() {
    let (mut r, opens) = started().await;
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "lit");
    assert_eq!(tasks["schedule"]["light"], "dark");
    assert_eq!(tasks["schedule"]["next"], format_ms(opens), "{tasks}");
    assert_eq!(tasks["schedule"]["ends"], format_ms(opens + 3 * HOUR));
    // A minute before: nothing.
    move_to(&r, opens - MIN);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    // At its time it opens.
    move_to(&r, opens + 1000);
    r.until("the opening", T, || async {
        !payloads(&r, "lane.opened").await.is_empty()
    })
    .await;
    let opened = payloads(&r, "lane.opened").await;
    let o = &opened[0];
    assert_eq!(o["lane"], "tasks");
    assert_eq!(o["light"], "dark");
    assert_eq!(o["by"], "schedule");
    assert_eq!(o["window"], format_ms(opens));
    assert_eq!(o["until"], format_ms(opens + 3 * HOUR));
    assert_eq!(o["late"], false);
    assert_eq!(o["missed"], 0);
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "dark");
    assert_eq!(tasks["until"], format_ms(opens + 3 * HOUR));
    assert_eq!(tasks["grant"], o["grant"]);
    let notices = lane_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("lane tasks is dark until") && notices[0].contains("its schedule"),
        "{notices:?}"
    );
    // The switch is a loosening with its events.
    let loosened = payloads(&r, "policy.loosened").await;
    assert!(
        loosened
            .iter()
            .any(|p| p["what"] == "grant" && p["detail"] == o["grant"]),
        "{loosened:?}"
    );
    // Once per opening.
    ticks(&r).await;
    assert_eq!(payloads(&r, "lane.opened").await.len(), 1);
    // Asleep for three days, awake an hour into the third day's opening: that one opens,
    // late, and the two before it are counted as missed.
    move_to(&r, opens + 3 * DAY + HOUR);
    r.until("the late opening", T, || async {
        payloads(&r, "lane.opened").await.len() == 2
    })
    .await;
    let late = payloads(&r, "lane.opened").await[1].clone();
    assert_eq!(late["window"], format_ms(opens + 3 * DAY));
    assert_eq!(late["late"], true);
    assert_eq!(late["missed"], 2);
    assert_eq!(late["until"], format_ms(opens + 3 * DAY + 3 * HOUR));
    // Asleep past the whole of the next opening: it doesn't open, and herd says so.
    move_to(&r, opens + 4 * DAY + 4 * HOUR);
    r.until("the missed opening", T, || async {
        !payloads(&r, "lane.skipped").await.is_empty()
    })
    .await;
    let skipped = payloads(&r, "lane.skipped").await;
    assert_eq!(skipped[0]["why"], "missed", "{skipped:?}");
    assert_eq!(skipped[0]["window"], format_ms(opens + 4 * DAY));
    assert_eq!(payloads(&r, "lane.opened").await.len(), 2);
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    assert!(lane_notices(&r)
        .await
        .last()
        .unwrap()
        .contains("did not open"));
    r.shutdown().await;
}

/// The owner skips tonight's opening (a tightening, so from a shell too, at once): it doesn't
/// open. While herd is paused nothing opens, the opening due then is skipped with a notice,
/// and resuming opens nothing. The next night opens as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a49_a_skipped_night_and_a_paused_herd_open_nothing() {
    let (mut r, opens) = started().await;
    let out = r
        .herd(None, None, &["--json", "lane", "tasks", "skip"])
        .await;
    assert_eq!(out.code, 0, "a skip applies at once: {out:?}");
    let c = json_of(&out)["command"].clone();
    assert_eq!(c["status"], "done", "{c}");
    assert_eq!(c["result"]["window"], format_ms(opens));
    let s = &lane(&mut r, "tasks").await["schedule"];
    assert_eq!(s["skipped"], format_ms(opens), "{s}");
    assert_eq!(s["next"], format_ms(opens + DAY));
    let skipped = payloads(&r, "lane.skipped").await;
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["why"], "skipped");
    // The night comes and goes: nothing opens.
    move_to(&r, opens + MIN);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    // Paused: the next night's opening is skipped, with a notice.
    let out = r.herd(None, None, &["pause", "--reason", "away"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    move_to(&r, opens + DAY + MIN);
    r.until("the paused opening", T, || async {
        payloads(&r, "lane.skipped").await.len() == 2
    })
    .await;
    let paused = payloads(&r, "lane.skipped").await[1].clone();
    assert_eq!(paused["why"], "paused");
    assert_eq!(paused["window"], format_ms(opens + DAY));
    assert!(lane_notices(&r)
        .await
        .iter()
        .any(|n| n.contains("herd is paused")));
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    // Resuming opens nothing, though that opening's window lasts.
    let ok = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a49_resume_00000001", "kind": "policy.resume", "params": {}}),
        )
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    // The night after opens.
    move_to(&r, opens + 2 * DAY + 1000);
    r.until("the next opening", T, || async {
        !payloads(&r, "lane.opened").await.is_empty()
    })
    .await;
    assert_eq!(lane(&mut r, "tasks").await["light"], "dark");
    r.shutdown().await;
}

/// A switch that starts later: the owner's own is stored, changes nothing until its time,
/// then opens the lane with an event and a notice. From a shell it waits for the owner's
/// approve first. Lit on the lane, from anyone, cancels it at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a49_a_later_start_opens_on_time_and_lit_cancels_one() {
    let (mut r, _) = started().await;
    // From a shell: `--from` the next 03:00 (UTC here) for an hour. It waits.
    let out = shell(
        &r,
        &[
            "--json", "lane", "research", "dark", "--for", "1h", "--from", "03:00",
        ],
    )
    .await;
    assert_eq!(out.code, 8, "a shell's later start waits: {out:?}");
    let asked = json_of(&out)["command"].clone();
    let starts = herd_protocol::parse_ms(asked["params"]["starts_at"].as_str().unwrap()).unwrap();
    assert_eq!(hhmm(starts), "03:00");
    assert_eq!(
        asked["params"]["expires_at"],
        format_ms(starts + HOUR),
        "{asked}"
    );
    let id = asked["id"].as_str().unwrap().to_string();
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    let research = lane(&mut r, "research").await;
    assert_eq!(research["light"], "lit");
    assert_eq!(research["start"]["from"], format_ms(starts), "{research}");
    assert_eq!(research["start"]["light"], "dark");
    // Lit, from the same shell, at once: the later start is gone.
    let out = shell(&r, &["lane", "research", "lit"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(lane(&mut r, "research").await.get("start").is_none());
    let tightened = payloads(&r, "policy.tightened").await;
    assert!(
        tightened
            .iter()
            .any(|p| p["what"] == "start" && p["detail"] == "research" && p["why"] == "lit"),
        "{tightened:?}"
    );
    // The owner's own later start on the board, an hour from now for two hours.
    let now = r.clock.advance(0);
    let notices = lane_notices(&r).await.len();
    let set = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a49_later_00000001", "kind": "lane.switch", "params": {
                "lights": {"tasks": "dark"},
                "starts_at": format_ms(now + HOUR),
                "expires_at": format_ms(now + 3 * HOUR)}}),
        )
        .await;
    let c = &set["result"]["command"];
    assert_eq!(c["status"], "done", "{set}");
    assert_eq!(c["result"]["starts_at"], format_ms(now + HOUR));
    assert_eq!(lane(&mut r, "tasks").await["light"], "lit");
    // Not yet.
    move_to(&r, now + HOUR - MIN);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened").await.is_empty());
    // On time.
    move_to(&r, now + HOUR + 1000);
    r.until("the later start", T, || async {
        !payloads(&r, "lane.opened").await.is_empty()
    })
    .await;
    let o = payloads(&r, "lane.opened").await[0].clone();
    assert_eq!(o["by"], "start");
    assert_eq!(o["command"], "c_a49_later_00000001");
    assert_eq!(o["until"], format_ms(now + 3 * HOUR));
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "dark");
    assert!(tasks.get("start").is_none());
    let after = lane_notices(&r).await;
    assert_eq!(after.len(), notices + 1, "{after:?}");
    assert!(after
        .last()
        .unwrap()
        .contains("later start c_a49_later_00000001"));
    // The research start that Lit cancelled never opens.
    move_to(&r, starts + MIN);
    ticks(&r).await;
    assert!(payloads(&r, "lane.opened")
        .await
        .iter()
        .all(|p| p["lane"] != "research"));
    r.shutdown().await;
}

/// A preset the owner wrote, with its own length: from a shell it is one request that waits,
/// with no end of its own; once approved it switches its lanes for the preset's three hours,
/// and the lanes it doesn't name are Lit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a49_a_preset_switches_its_lanes_for_its_own_length() {
    let (mut r, _) = started().await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["presets"]["evening"],
        json!({"tasks": "dark", "research": "lit"})
    );
    assert_eq!(
        shown["result"]["preset_lengths"],
        json!({"evening": {"for": "3h"}})
    );
    let out = r
        .herd(None, None, &["--json", "lights", "--preset", "evening"])
        .await;
    assert_eq!(out.code, 8, "a shell's preset waits: {out:?}");
    let asked = json_of(&out)["command"].clone();
    assert_eq!(asked["params"]["preset"], "evening");
    assert!(asked["params"].get("expires_at").is_none(), "{asked}");
    let id = asked["id"].as_str().unwrap().to_string();
    let now = r.clock.advance(0);
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "dark");
    let ends = herd_protocol::parse_ms(tasks["until"].as_str().unwrap()).unwrap();
    assert!(
        ends - now >= 3 * HOUR - 1000 && ends - now <= 3 * HOUR + 5000,
        "{tasks}"
    );
    assert_eq!(lane(&mut r, "research").await["light"], "lit");
    // A preset that isn't written is refused, before anything is sent.
    let out = r.herd(None, None, &["lane", "--preset", "weekend"]).await;
    assert_eq!(out.code, 6, "{out:?}");
    // `herd lights` lists the lanes with the schedule and the preset's length.
    let out = r.herd(None, None, &["lights"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("lane tasks: dark"), "{out:?}");
    assert!(out.stdout.contains("schedule: dark on mon,"), "{out:?}");
    assert!(
        out.stdout
            .contains("preset evening: tasks dark, research lit (for 3h)"),
        "{out:?}"
    );
    r.shutdown().await;
}

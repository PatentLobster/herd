//! Rules firing (profile.md section 6): schedules, one-shots, event rules and command rules,
//! the routine role, away windows and grants, and the digest, on the fake herdr with herdd in
//! process. The clock is the system clock moved forward by the test ([`common::ShiftClock`]),
//! so no test waits for a schedule; the local zone is UTC (`utc_offset_override`).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_protocol::{format_ms, EventKind};
use herd_store::model::{EventDraft, Origin};
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(10);

/// A command rule's program: appends one line per run (the rule, the event kind, standard
/// input) to `out`, and the answer of `herd whoami --json` when `whoami` is set.
fn tool(dir: &Path, out: &Path, whoami: bool) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join(if whoami { "who.sh" } else { "tool.sh" });
    let extra = if whoami {
        format!("herd whoami --json >> '{}.who' 2>&1\n", out.display())
    } else {
        String::new()
    };
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\necho \"rule=$HERD_RULE_ID kind=$HERD_EVENT_KIND in=$in\" >> '{}'\n{extra}",
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn lines(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A started rig whose acknowledged `rules.toml` is `rules` (and a routine prompt).
async fn rig_with(
    rules: &str,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    rig_in(|_| rules.to_string(), edit).await
}

/// As [`rig_with`], with the rules made from the rig's scratch folder.
async fn rig_in(
    rules: impl FnOnce(&Path) -> String,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        edit(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    let pd = r.home.home.profile_dir();
    std::fs::write(pd.join("rules.toml"), rules(r.scratch.path())).unwrap();
    std::fs::create_dir_all(pd.join("templates/prompts")).unwrap();
    std::fs::write(
        pd.join("templates/prompts/check.md"),
        "Check the dependencies and report with herd done.\n",
    )
    .unwrap();
    std::fs::create_dir_all(r.scratch.path().join("repos/app")).unwrap();
    r.start().await;
    r.ack_all().await;
    r
}

async fn of_kind(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| {
            let mut p = e.payload.to_value();
            p["_actor"] = json!(e.actor_kind);
            p["_seq"] = json!(e.seq);
            p
        })
        .collect()
}

async fn fired(r: &Rig, rule: &str) -> Vec<Value> {
    of_kind(r, "rule.fired")
        .await
        .into_iter()
        .filter(|p| p["rule"] == rule)
        .collect()
}

async fn notice(r: &Rig, text: &str) {
    let text = text.to_string();
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "test")
                    .field("text", text),
            )
            .map(drop)
        })
        .await
        .unwrap();
}

async fn digests(r: &Rig) -> usize {
    of_kind(r, "file.written")
        .await
        .into_iter()
        .filter(|p| p["what"] == "digest")
        .count()
}

/// A few rule ticks.
async fn ticks(r: &Rig) {
    tokio::time::sleep(r.timings.rules_tick * 4).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_every_rule_fires_once_per_period_also_across_a_restart() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"hourly\"\nevery = \"1h\"\nargv = [\"{}\", \"--flag\"]\ntimeout_s = 5\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    // First sight fires at once, as actor rule, and the program runs with no event.
    r.until("the first run", T, || async { lines(&out).len() == 1 })
        .await;
    let f = fired(&r, "hourly").await;
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0]["why"], "schedule");
    assert_eq!(f[0]["_actor"], "rule");
    let cmd = r.command(f[0]["command"].as_str().unwrap()).await;
    assert_eq!(cmd.kind, "rule.exec");
    assert_eq!(cmd.actor_kind, "rule");
    assert_eq!(cmd.actor_id, "hourly");
    let done = r.wait_status(&cmd.id, &["done"], T).await;
    assert_eq!(done.result.unwrap().to_value()["exit"], 0);
    assert_eq!(lines(&out)[0], "rule=hourly kind=schedule in=null");
    assert!(r.home.home.log_dir().join("rules/hourly.log").exists());
    // Within the period: nothing more.
    r.clock.advance(30 * MIN);
    ticks(&r).await;
    assert_eq!(fired(&r, "hourly").await.len(), 1);
    // The next period fires once.
    r.clock.advance(31 * MIN);
    r.until("the second run", T, || async { lines(&out).len() == 2 })
        .await;
    // A restart within the period fires nothing again.
    r.shutdown().await;
    r.start().await;
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(fired(&r, "hourly").await.len(), 2);
    assert_eq!(lines(&out).len(), 2);
    // Down for three and a half hours: one late fire, two periods missed before it.
    r.shutdown().await;
    r.clock.advance(3 * HOUR + 30 * MIN);
    r.start().await;
    r.until("the late run", T, || async { lines(&out).len() == 3 })
        .await;
    ticks(&r).await;
    let f = fired(&r, "hourly").await;
    assert_eq!(f.len(), 3, "{f:?}");
    assert_eq!(f[2]["why"], "late");
    assert_eq!(f[2]["late"], true);
    assert_eq!(f[2]["missed"], 2);
    assert_eq!(lines(&out).len(), 3);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_at_rule_fires_in_local_time_late_once_or_is_skipped_with_a_notice() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    // Two minutes from now, every day, in UTC (the rig's zone).
    let at_ms = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock) + 2 * MIN;
    let hhmm = &format_ms(at_ms)[11..16];
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"daily\"\nat = \"{hhmm}\"\ndays = [\"mon\", \"tue\", \"wed\", \"thu\", \"fri\", \"sat\", \"sun\"]\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    assert!(fired(&r, "daily").await.is_empty(), "not before its time");
    r.clock.advance(2 * MIN);
    r.until("the run at its time", T, || async {
        lines(&out).len() == 1
    })
    .await;
    // herdd is down at the next day's time and back three hours later: one late fire.
    r.shutdown().await;
    r.clock.advance(24 * HOUR + 3 * HOUR);
    r.start().await;
    r.until("the late run", T, || async { lines(&out).len() == 2 })
        .await;
    ticks(&r).await;
    let f = fired(&r, "daily").await;
    assert_eq!(f.len(), 2);
    assert_eq!(f[1]["why"], "late");
    // Down at the next day's time and back 13 hours later: skipped, with a notice, once.
    r.shutdown().await;
    r.clock.advance(21 * HOUR + 13 * HOUR);
    r.start().await;
    r.until("the skip", T, || async {
        of_kind(&r, "rule.skipped")
            .await
            .iter()
            .any(|p| p["why"] == "missed")
    })
    .await;
    ticks(&r).await;
    assert_eq!(lines(&out).len(), 2, "a missed period does not run");
    let notes: Vec<Value> = of_kind(&r, "notice.raised")
        .await
        .into_iter()
        .filter(|p| p["kind"] == "rule")
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0]["text"].as_str().unwrap().contains("too late"));
    r.shutdown().await;
    r.start().await;
    ticks(&r).await;
    assert_eq!(
        of_kind(&r, "rule.skipped").await.len(),
        1,
        "the skip is recorded once"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_rule_has_a_loop_guard_and_a_rate_and_its_herd_calls_are_local() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, true);
    let rules = format!(
        "schema = 0\n\
         [[rule]]\nid = \"notify\"\non = \"notice.raised\"\nargv = [\"{p}\"]\nrate = \"2/h\"\n\
         [[rule]]\nid = \"cmds\"\non = \"cmd.*\"\nargv = [\"{p}\"]\nrate = \"100/h\"\n",
        p = prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    // History never fires: the first start begins at the head.
    assert!(fired(&r, "notify").await.is_empty());
    notice(&r, "one").await;
    notice(&r, "two").await;
    notice(&r, "three").await;
    r.until("two runs and the rate skip", T, || async {
        fired(&r, "notify").await.len() == 2
            && of_kind(&r, "rule.skipped")
                .await
                .iter()
                .any(|p| p["why"] == "rate")
    })
    .await;
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(fired(&r, "notify").await.len(), 2, "the rate holds");
    // The rate's notice (actor rule) fired nothing; nor did the cmd.* of rule.exec.
    for f in fired(&r, "cmds").await {
        let kind = f["event_kind"].as_str().unwrap_or_default();
        assert!(kind.starts_with("cmd."));
        let seq: i64 = f["event"]
            .as_str()
            .unwrap()
            .rsplit('.')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let e = r
            .d()
            .store()
            .read(move |v| v.event_at(seq))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(e.payload.to_value()["kind"], "rule.exec", "{f}");
        assert_ne!(e.actor_kind, "rule");
    }
    let rule_notes: Vec<Value> = of_kind(&r, "notice.raised")
        .await
        .into_iter()
        .filter(|p| p["kind"] == "rule")
        .collect();
    assert_eq!(rule_notes.len(), 1);
    assert_eq!(rule_notes[0]["_actor"], "rule");
    // The program saw the event on standard input, and its own herd call is local.
    r.until("both runs logged", T, || async {
        lines(&out)
            .iter()
            .filter(|l| l.contains("rule=notify"))
            .count()
            == 2
    })
    .await;
    let l = lines(&out);
    // The two runs may finish in either order: each saw its own event.
    let runs: Vec<&String> = l.iter().filter(|l| l.contains("rule=notify")).collect();
    assert!(
        runs.iter().all(|r| r.contains("kind=notice.raised")),
        "{runs:?}"
    );
    assert!(
        runs.iter().any(|r| r.contains("\"text\":\"one\"")),
        "{runs:?}"
    );
    assert!(
        runs.iter().any(|r| r.contains("\"text\":\"two\"")),
        "{runs:?}"
    );
    let who = std::fs::read_to_string(format!("{}.who", out.display())).unwrap();
    assert!(who.contains("\"local\""), "{who}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_shot_fires_once_and_is_spent_also_after_a_restart() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"once\"\non = \"notice.raised\"\nwhere = {{ plan = \"demo\" }}\nonce = true\nexpires = \"2099-01-01T00:00:00Z\"\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    let demo_notice = |r: &Rig| {
        let store = r.d().store().clone();
        async move {
            store
                .write(Origin::herdd(), |tx| {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .subject(herd_store::model::Subject {
                                plan: Some("demo".into()),
                                ..Default::default()
                            })
                            .field("kind", "test")
                            .field("text", "for demo"),
                    )
                    .map(drop)
                })
                .await
                .unwrap();
        }
    };
    notice(&r, "no plan: where does not hold").await;
    demo_notice(&r).await;
    demo_notice(&r).await;
    r.until("one run", T, || async { lines(&out).len() == 1 })
        .await;
    ticks(&r).await;
    assert_eq!(fired(&r, "once").await.len(), 1);
    r.shutdown().await;
    r.start().await;
    ticks(&r).await;
    demo_notice(&r).await;
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(fired(&r, "once").await.len(), 1, "spent");
    assert_eq!(lines(&out).len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_holds_a_command_rule_and_the_owner_runs_it_after() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"notify\"\non = \"notice.raised\"\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    let p = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_pause_rules_0001", "kind": "policy.pause", "params": {}}),
        )
        .await;
    assert!(p.get("result").is_some(), "{p}");
    notice(&r, "while paused").await;
    r.until("the fire", T, || async {
        !fired(&r, "notify").await.is_empty()
    })
    .await;
    let f = fired(&r, "notify").await;
    let id = f[0]["command"].as_str().unwrap().to_string();
    let c = r.command(&id).await;
    assert_eq!(c.status.as_str(), "suggested");
    assert_eq!(c.reason.as_deref(), Some("paused"));
    ticks(&r).await;
    assert!(lines(&out).is_empty(), "nothing runs while paused");
    let resume = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_resume_rules_001", "kind": "policy.resume", "params": {}}),
        )
        .await;
    assert!(resume.get("result").is_some(), "{resume}");
    ticks(&r).await;
    assert!(lines(&out).is_empty(), "resuming approves nothing");
    r.approve(&id).await;
    r.until("the run", T, || async { lines(&out).len() == 1 })
        .await;
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_exec_runs_only_from_its_rule_and_only_a_trusted_rules_file() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"notify\"\non = \"notice.raised\"\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    // The owner cannot file a rule's command, and a shell cannot either.
    let o = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_rule_exec1", "kind": "rule.exec", "params": {"rule": "notify"}}),
        )
        .await;
    assert_eq!(o["result"]["command"]["status"], "refused", "{o}");
    assert_eq!(o["result"]["command"]["reason"], "not_allowed", "{o}");
    // A rules.toml that a process wrote into state/acked/ is not the owner's: nothing fires.
    r.shutdown().await;
    let acked = r.home.home.acked_dir().join("rules.toml");
    std::fs::write(
        &acked,
        format!("{rules}\n# changed behind the owner's back\n"),
    )
    .unwrap();
    r.start().await;
    ticks(&r).await;
    notice(&r, "after the tamper").await;
    ticks(&r).await;
    ticks(&r).await;
    assert!(fired(&r, "notify").await.is_empty());
    assert!(lines(&out).is_empty());
    let untrusted = of_kind(&r, "notice.raised").await.into_iter().any(|p| {
        p["text"]
            .as_str()
            .unwrap_or_default()
            .contains("rules.toml is not one the owner acknowledged")
    });
    assert!(untrusted);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_routine_starts_as_role_routine_skips_while_live_and_over_time_suggests_a_close() {
    let cwd: String;
    let mut r = {
        let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
        fake.on_agent_start(ready_plan());
        fake.on_agent_prompt(turn_plan());
        let mut r = Rig::prepared_profile(fake, |b| {
            b.set("policy.toml", "levels.\"session.start\"", "auto".into())
        })
        .await;
        let app = r.scratch.path().join("repos/app");
        std::fs::create_dir_all(&app).unwrap();
        cwd = app.display().to_string();
        let pd = r.home.home.profile_dir();
        std::fs::write(
            pd.join("rules.toml"),
            format!(
                "schema = 0\n[[rule]]\nid = \"check\"\nevery = \"1h\"\ndo = {{ kind = \"session.start\", role = \"routine\", prompt = \"prompts/check.md\", cwd = \"{cwd}\" }}\n"
            ),
        )
        .unwrap();
        std::fs::create_dir_all(pd.join("templates/prompts")).unwrap();
        std::fs::write(
            pd.join("templates/prompts/check.md"),
            "Check the dependencies and report with herd done.\n",
        )
        .unwrap();
        r.start().await;
        r.ack_all().await;
        r.wait_connected().await;
        r
    };
    // The start waits for the owner even at auto: a rule's start is held at click.
    r.until("the fire", T, || async {
        !fired(&r, "check").await.is_empty()
    })
    .await;
    let f = fired(&r, "check").await;
    let id = f[0]["command"].as_str().unwrap().to_string();
    let c = r.command(&id).await;
    assert_eq!(c.kind, "session.start");
    assert_eq!(c.actor_kind, "rule");
    assert_eq!(c.status.as_str(), "suggested", "{:?}", c.reason);
    assert_eq!(c.level.as_deref(), Some("click"));
    assert_eq!(
        c.rendered.as_deref(),
        Some("Check the dependencies and report with herd done.\n")
    );
    r.approve(&id).await;
    r.wait_status(&id, &["done"], Duration::from_secs(20)).await;
    let s = r.live_sessions().await;
    let routine = s
        .iter()
        .find(|s| s.role.as_deref() == Some("routine"))
        .expect("a routine session");
    assert_eq!(routine.name.as_deref(), Some("r-check"));
    assert_eq!(routine.cwd.as_deref(), Some(cwd.as_str()));
    let sid = routine.id.clone();
    // The next period while it is live: skipped.
    r.clock.advance(HOUR + MIN);
    r.until("the running skip", T, || async {
        of_kind(&r, "rule.skipped")
            .await
            .iter()
            .any(|p| p["why"] == "running")
    })
    .await;
    assert_eq!(fired(&r, "check").await.len(), 1);
    // Past max_minutes (30 in the example): herdd suggests closing it.
    r.until("the close", T, || async {
        let sid = sid.clone();
        r.d()
            .store()
            .read(move |v| {
                v.commands(&herd_store::model::CommandFilter::of_session(
                    &sid,
                    herd_protocol::CommandKind::SessionClose,
                ))
            })
            .await
            .unwrap()
            .iter()
            .any(|c| c.actor_kind == "herdd" && c.status.as_str() == "suggested")
    })
    .await;
    assert!(r
        .kinds()
        .await
        .iter()
        .any(|k| k == "signal.session.over_time"));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_away_window_and_grants_are_the_owners_and_raise_the_away_kinds() {
    let mut r = rig_with("schema = 0\n", |b| b).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    // From a shell: stored suggested, exit 8; the board shows no window yet.
    let out = r.herd(None, None, &["away", "--for", "2h"]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["away_until"], Value::Null);
    let pending = r
        .rpc(
            "cmd.list",
            json!({"statuses": ["suggested"], "kinds": ["grant.create"]}),
        )
        .await;
    let gc = pending["result"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "grant.create")
        .cloned()
        .expect("a suggested grant.create");
    let gid = gc["id"].as_str().unwrap().to_string();
    // Approving another caller's loosening takes a confirmation, and raises a notice.
    let no = r.rpc("cmd.approve", json!({"id": gid})).await;
    assert_eq!(no["error"]["detail"]["reason"], "confirm", "{no}");
    let yes = r
        .rpc("cmd.approve", json!({"id": gid, "confirm": true}))
        .await;
    assert!(yes.get("result").is_some(), "{yes}");
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["nudge.ci"], "auto", "{shown}");
    assert_eq!(shown["result"]["levels"]["session.wake"], "auto");
    assert_eq!(
        shown["result"]["levels"]["dispatch.next"], "suggest",
        "new work needs --new-work"
    );
    assert!(shown["result"]["away"]["until"].is_string());
    let b = r.rpc("board.get", json!({})).await;
    assert!(b["result"]["away_until"].is_string(), "{b}");
    let loosened: Vec<Value> = of_kind(&r, "notice.raised")
        .await
        .into_iter()
        .filter(|p| p["kind"] == "loosened")
        .collect();
    assert_eq!(
        loosened.len(),
        1,
        "a shell's grant raises its notice: {loosened:?}"
    );
    // The CLI shows it; --end revokes at once.
    let show = r.herd(None, None, &["away"]).await;
    assert!(show.stdout.contains("away until"), "{show:?}");
    let end = r.herd(None, None, &["away", "--end"]).await;
    assert_eq!(end.code, 0, "{end:?}");
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["away_until"], Value::Null);
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["nudge.ci"], "suggest");
    // The owner on the web: runs at once, no notice, still recorded.
    let before = of_kind(&r, "policy.loosened").await.len();
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_grant_0001", "kind": "grant.create",
                   "params": {"origin": "away", "kinds": ["nudge.ci", "dispatch.next"], "expires_at": until}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    assert_eq!(of_kind(&r, "policy.loosened").await.len(), before + 1);
    let loosened = of_kind(&r, "notice.raised")
        .await
        .into_iter()
        .filter(|p| p["kind"] == "loosened")
        .count();
    assert_eq!(loosened, 1, "the owner's own grant raises no notice");
    let shown = r.rpc("policy.show", json!({})).await;
    let grants = shown["result"]["grants"].as_array().unwrap().clone();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["id"], "c_owner_grant_0001");
    assert_eq!(grants[0]["origin"], "away");
    // Revoke by id.
    let rv = r
        .rpc("cmd.submit", json!({"id": "c_owner_revoke_001", "kind": "grant.revoke", "params": {"grant": "c_owner_grant_0001"}}))
        .await;
    assert_eq!(
        rv["result"]["command"]["result"]["revoked"],
        json!(["c_owner_grant_0001"]),
        "{rv}"
    );
    // Outside [away]: refused before anything is stored.
    let bad = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_grant_0002", "kind": "grant.create",
              "params": {"origin": "away", "kinds": ["session.close"], "expires_at": until}}),
        )
        .await;
    assert_eq!(bad["error"]["detail"]["param"], "kinds", "{bad}");
    let long = format_ms(r.clock.advance(0) + 17 * HOUR);
    let bad = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_grant_0003", "kind": "grant.create",
              "params": {"origin": "away", "kinds": ["nudge.ci"], "expires_at": long}}),
        )
        .await;
    assert_eq!(bad["error"]["detail"]["param"], "expires_at", "{bad}");
    // A grant ends at its time.
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_grant_0004", "kind": "grant.create",
              "params": {"origin": "away", "kinds": ["nudge.ci"], "expires_at": until}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    r.clock.advance(2 * HOUR + MIN);
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["away_until"], Value::Null);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_digest_is_written_once_a_day_by_rename_and_only_over_herds_own_file() {
    let at_ms = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock) + 2 * MIN;
    let hhmm = format_ms(at_ms)[11..16].to_string();
    let mut r = rig_with("schema = 0\n", |b| {
        b.set("profile.toml", "digest.at", hhmm.clone().into())
    })
    .await;
    let file = r.home.home.generated_dir().join("digest.md");
    ticks(&r).await;
    ticks(&r).await;
    // A digest time from before the profile was acknowledged is not owed.
    assert!(!file.exists());
    r.clock.advance(2 * MIN);
    r.until("a digest", T, || async { file.exists() }).await;
    let first = std::fs::read_to_string(&file).unwrap();
    assert!(first.starts_with("<!-- herd generated file"), "{first}");
    assert!(first.contains("## Started"));
    assert!(first.contains("## Needs you"));
    assert!(first.contains("## Failed"));
    r.until("its event", T, || async { digests(&r).await == 1 })
        .await;
    // A restart before the next time writes nothing.
    r.shutdown().await;
    r.start().await;
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(digests(&r).await, 1);
    // Down at the next day's time: written once when herdd is back.
    r.shutdown().await;
    r.clock.advance(25 * HOUR);
    r.start().await;
    r.until("the next day's digest", T, || async {
        digests(&r).await == 2
    })
    .await;
    ticks(&r).await;
    assert_eq!(digests(&r).await, 2);
    // A file herd did not write is never overwritten: a notice instead.
    std::fs::write(&file, "the owner's own notes\n").unwrap();
    r.clock.advance(24 * HOUR);
    r.until("the refusal notice", T, || async {
        of_kind(&r, "notice.raised")
            .await
            .iter()
            .any(|p| p["kind"] == "digest")
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "the owner's own notes\n"
    );
    // No temporary file is left behind.
    let left: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty());
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_digest_outside_the_write_roots_is_refused() {
    let scratch = herd_testkit::test_dir();
    let outside = scratch.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let target = outside.join("digest.md");
    let at_ms = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock) + 2 * MIN;
    let hhmm = format_ms(at_ms)[11..16].to_string();
    let t2 = target.display().to_string();
    let mut r = rig_with("schema = 0\n", |b| {
        b.set("profile.toml", "digest.at", hhmm.clone().into()).set(
            "profile.toml",
            "digest.file",
            t2.clone().into(),
        )
    })
    .await;
    r.clock.advance(2 * MIN);
    r.until("the refusal", T, || async {
        of_kind(&r, "notice.raised").await.iter().any(|p| {
            p["kind"] == "digest"
                && p["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("write root")
        })
    })
    .await;
    assert!(!target.exists());
    r.shutdown().await;
}

/// A program that runs `herd resume` once per run, as a command rule might.
fn resumer(dir: &Path, out: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("resume.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\ncat > /dev/null\necho run >> '{o}'\nherd resume >> '{o}.log' 2>&1\nexit 0\n",
            o = out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_rule_never_fires_on_what_its_own_program_files() {
    // C5 through the program: a rule on cmd.decided whose program runs `herd resume` (a
    // local caller, whose resume is stored suggested and so appends cmd.decided). The program
    // sends its run token, so herdd records the run as the cause, and the rule fires once.
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = resumer(scratch.path(), &out);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"resume-on-decide\"\non = \"cmd.decided\"\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    // A shell's own resume: a cmd.decided with no rule behind it.
    let shell = r.herd(None, None, &["resume"]).await;
    assert_eq!(shell.code, 8, "{shell:?}");
    r.until("the run", T, || async { lines(&out).len() == 1 })
        .await;
    let f = fired(&r, "resume-on-decide").await;
    let run = f[0]["command"].as_str().unwrap().to_string();
    r.wait_status(&run, &["done"], T).await;
    for _ in 0..4 {
        ticks(&r).await;
    }
    assert_eq!(fired(&r, "resume-on-decide").await.len(), 1, "fired once");
    assert_eq!(lines(&out).len(), 1, "ran once");
    // The program's resume is a local caller's, caused by the run.
    let resumes: Vec<_> = r
        .d()
        .store()
        .read(|v| {
            v.commands(&herd_store::model::CommandFilter {
                kind: Some(herd_protocol::CommandKind::PolicyResume),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    assert_eq!(resumes.len(), 2, "{resumes:?}");
    let by_program: Vec<_> = resumes
        .iter()
        .filter(|c| c.cause.as_deref() == Some(run.as_str()))
        .collect();
    assert_eq!(by_program.len(), 1, "{resumes:?}");
    assert_eq!(by_program[0].actor_kind, "local");
    r.shutdown().await;
}

/// A rig whose `rules.toml` has one hourly routine (`check`) under the scratch repos root.
async fn routine_rig(extra: &str) -> Rig {
    let extra = extra.to_string();
    rig_in(
        move |scratch| {
            format!(
                "schema = 0\n[[rule]]\nid = \"check\"\nevery = \"1h\"\ndo = {{ kind = \"session.start\", role = \"routine\", prompt = \"prompts/check.md\", cwd = \"{}\" }}\n{extra}",
                scratch.join("repos/app").display()
            )
        },
        |b| b,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_routine_left_unapproved_leaves_one_waiting_start() {
    let mut r = routine_rig("").await;
    r.until("the fire", T, || async {
        !fired(&r, "check").await.is_empty()
    })
    .await;
    for n in 1..=4 {
        r.clock.advance(HOUR + MIN);
        r.until("the running skip", T, || async {
            of_kind(&r, "rule.skipped")
                .await
                .iter()
                .filter(|p| p["why"] == "running")
                .count()
                == n
        })
        .await;
    }
    let starts: Vec<_> = r
        .d()
        .store()
        .read(|v| {
            v.commands(&herd_store::model::CommandFilter {
                kind: Some(herd_protocol::CommandKind::SessionStart),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    let waiting = starts
        .iter()
        .filter(|c| c.status.as_str() == "suggested")
        .count();
    assert_eq!(waiting, 1, "{starts:?}");
    assert_eq!(fired(&r, "check").await.len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c1_is_checked_again_when_the_program_runs() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let rules = format!(
        "schema = 0\n[[rule]]\nid = \"notify\"\non = \"notice.raised\"\nargv = [\"{}\"]\n",
        prog.display()
    );
    let mut r = rig_with(&rules, |b| b).await;
    ticks(&r).await;
    // After the acknowledgement the program becomes writable by its group.
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o775)).unwrap();
    notice(&r, "after the change").await;
    r.until("the fire", T, || async {
        !fired(&r, "notify").await.is_empty()
    })
    .await;
    let id = fired(&r, "notify").await[0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let c = r.wait_status(&id, &["failed"], T).await;
    assert_eq!(c.reason.as_deref(), Some("argv0"), "{c:?}");
    assert!(lines(&out).is_empty(), "the program never ran");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schedule_honours_once_and_expires() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("runs.txt");
    let prog = tool(scratch.path(), &out, false);
    let now = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock);
    let rules = format!(
        "schema = 0\n\
         [[rule]]\nid = \"one\"\nevery = \"1h\"\nonce = true\nexpires = \"2099-01-01T00:00:00Z\"\nargv = [\"{p}\"]\n\
         [[rule]]\nid = \"ends\"\nevery = \"1h\"\nexpires = \"{e}\"\nargv = [\"{p}\"]\n",
        p = prog.display(),
        e = format_ms(now + 90 * MIN)
    );
    let mut r = rig_with(&rules, |b| b).await;
    r.until("both first runs", T, || async { lines(&out).len() == 2 })
        .await;
    r.clock.advance(HOUR + MIN);
    r.until("the second period of ends", T, || async {
        fired(&r, "ends").await.len() == 2
    })
    .await;
    ticks(&r).await;
    assert_eq!(fired(&r, "one").await.len(), 1, "once: spent");
    // Past its expiry the schedule fires no more.
    r.clock.advance(HOUR);
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(fired(&r, "ends").await.len(), 2, "expired");
    assert_eq!(fired(&r, "one").await.len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_grants_are_clamped_when_away_is_tightened() {
    let mut r = rig_with("schema = 0\n", |b| b).await;
    let created = r.clock.advance(0);
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_owner_grant_0010", "kind": "grant.create",
                   "params": {"origin": "away", "kinds": ["nudge.ci", "close.done"],
                              "expires_at": format_ms(created + 10 * HOUR)}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    // The owner drops close.done from [away] and lowers max_hours: a tightening, installed
    // by the next scan, and the live grant follows it.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let tight = text
        .replace("\"close.done\", ", "")
        .replace("max_hours = 16", "max_hours = 2");
    assert_ne!(tight, text);
    std::fs::write(&pfile, &tight).unwrap();
    r.until("the grant narrowed", T, || async {
        r.d()
            .store()
            .read(|v| v.grant("c_owner_grant_0010"))
            .await
            .unwrap()
            .is_some_and(|g| g.kinds.to_value() == json!(["nudge.ci"]))
    })
    .await;
    let shown = r.rpc("policy.show", json!({})).await;
    let ends =
        herd_protocol::parse_ms(shown["result"]["grants"][0]["expires_at"].as_str().unwrap())
            .unwrap();
    assert!(ends <= created + 2 * HOUR + 2 * MIN, "capped to max_hours");
    assert!(of_kind(&r, "policy.tightened")
        .await
        .iter()
        .any(|p| p["detail"] == "c_owner_grant_0010" && p["kinds"] == json!(["nudge.ci"])));
    // With none of its kinds left the grant ends.
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, text.replace("\"nudge.ci\", ", "")).unwrap();
    r.until("the grant ended", T, || async {
        of_kind(&r, "grant.ended")
            .await
            .iter()
            .any(|p| p["grant"] == "c_owner_grant_0010" && p["why"] == "clamped")
    })
    .await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["grants"], json!([]), "{shown}");
    r.shutdown().await;
}

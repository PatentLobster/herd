//! herd's supervisor through the night (profile.md section 6, "The supervisor"): on the fake
//! herdr with herdd in process, each wake runs a fake supervisor, a script that records what it
//! was given and answers as the test says. A switch with an end goes back by itself; on shift
//! it files restarts and nudges within the owner's levels and nothing about what the owner or
//! herd holds; a fuse caps its cards an hour; a finished turn and the judge's `blocked` wake
//! it only when named; and one card sums up the shift when the owner is back. No model runs.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_protocol::{DoneRule, EventKind, HoldSource};
use herd_store::model::{Command, EventDraft, FactSource, NewItem, Origin};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// How long a ready item and a finished turn wait before they wake the supervisor.
const WAIT: Duration = Duration::from_millis(300);

const MIN: i64 = 60_000;

const SILENT: &str = r#"echo '{"decision":"silent"}'"#;

/// A fake program in `dir/bin`: appends its standard input as one line to `calls`, then runs
/// `body` with the input in `$in`.
///
/// The line goes in with one write, as a real program writes a log line. `printf` in `sh` may
/// write a long line in pieces (macOS's `sh` writes 1024 bytes at a time), and a test that reads
/// the file in between would see half of it. `cat` copies the whole line from a scratch file in
/// one write.
fn tool(dir: &Path, name: &str, calls: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join(name);
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\nt='{calls}.'$$\nprintf '%s\\n' \"$in\" > \"$t\"\ncat \"$t\" >> '{calls}'\nrm -f \"$t\"\n{body}\n",
            calls = calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// What the supervisor was given, one wake per entry.
fn calls(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// A started rig whose approved `rules.toml` names the fake supervisor running `body`, with
/// `extra` lines in its `[supervisor]` table and, with `judge`, a fake judge running that.
async fn rig_with(body: &str, extra: &str, judge: Option<&str>) -> (Rig, PathBuf) {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
    })
    .await;
    let calls = r.scratch.path().join("supervisor.calls");
    let sup = tool(r.scratch.path(), "supervisor.sh", &calls, body);
    let mut rules = format!(
        "schema = 0\n[supervisor]\nargv = [\"{}\"]\ntimeout_s = 10\n{extra}\n",
        sup.display()
    );
    if let Some(judge) = judge {
        let judged = r.scratch.path().join("judge.calls");
        let j = tool(r.scratch.path(), "judge.sh", &judged, judge);
        rules.push_str(&format!(
            "[judge]\nargv = [\"{}\"]\ntimeout_s = 10\n",
            j.display()
        ));
        r.timings.idle_stuck_override = Some(Duration::from_millis(1500));
    }
    std::fs::write(r.home.home.profile_dir().join("rules.toml"), rules).unwrap();
    r.timings.supervisor_wait_override = Some(WAIT);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, calls)
}

async fn rig(body: &str, extra: &str) -> (Rig, PathBuf) {
    rig_with(body, extra, None).await
}

/// The owner's `supervisor.mode` from the web.
async fn switch(r: &mut Rig, id: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "supervisor.mode", "params": params}),
    )
    .await
}

/// The board's `supervisor`.
async fn board_supervisor(r: &mut Rig) -> Value {
    r.rpc("board.get", json!({})).await["result"]["supervisor"].clone()
}

/// The `supervisor.decided` payloads, oldest first.
async fn decided(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "supervisor.decided")
        .map(|e| e.payload.to_value())
        .collect()
}

async fn wait_decided(r: &Rig, n: usize) -> Vec<Value> {
    r.until("the supervisor's decisions", T, || async {
        decided(r).await.len() >= n
    })
    .await;
    decided(r).await
}

/// The `notice.raised` payloads of one kind, oldest first.
async fn notices(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .collect()
}

/// The commands the supervisor filed.
async fn filed(r: &Rig) -> Vec<Command> {
    r.d()
        .store()
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.actor_kind == "supervisor")
        .collect()
}

/// The planner adds `demo/<key>`, ready to start at once.
async fn add_item(r: &Rig, planner: &str, ppane: &str, key: &str) {
    let out = r
        .herd(
            Some(ppane),
            Some(planner),
            &[
                "item",
                "add",
                "demo",
                key,
                "--title",
                "Write the parser",
                "--kind",
                "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
}

/// herd's own hold of `item`, made as a breaker, a band or a budget would.
async fn hold(r: &Rig, item: &'static str, source: HoldSource) {
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.hold_lit(item, source, &Origin::herdd().actor, "a58: held by herd")
                .map(drop)
        })
        .await
        .unwrap();
}

/// A few rule passes, for anything that should not happen.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1200)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_a_switch_with_an_end_goes_back_when_its_time_is_up() {
    let (mut r, _) = rig(SILENT, "").await;
    let v = switch(&mut r, "c_a58oncall0000000001", json!({"mode": "on_call"})).await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    // From a shell, on shift for two hours is a loosening: it waits for the owner.
    let out = r
        .herd(
            None,
            None,
            &["--json", "supervisor", "on-shift", "--for", "2h"],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let c = json_of(&out)["command"].clone();
    assert!(c["params"]["until"].is_string(), "{c}");
    let v = r
        .rpc("cmd.approve", json!({"id": c["id"], "confirm": true}))
        .await;
    assert!(v.get("result").is_some(), "{v}");
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["mode"], "on_shift", "{b}");
    assert_eq!(b["until"], c["params"]["until"], "{b}");
    assert_eq!(b["then"], "on_call", "{b}");
    let up = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.loosened")
        .map(|e| e.payload.to_value())
        .rfind(|p| p["what"] == "supervisor")
        .unwrap();
    assert_eq!(up["detail"]["until"], c["params"]["until"], "{up}");
    assert_eq!(up["detail"]["then"], "on_call", "{up}");
    let out = r.herd(None, None, &["supervisor"]).await;
    assert!(
        out.stdout.contains("supervisor on shift until ") && out.stdout.contains(", then on call"),
        "{out:?}"
    );
    // An end bounds only a switch up, never `off`, and it is in the future.
    let out = r
        .herd(None, None, &["supervisor", "on-call", "--for", "1h"])
        .await;
    assert_eq!(out.code, 6, "not higher: {out:?}");
    let out = r
        .herd(None, None, &["supervisor", "off", "--for", "1h"])
        .await;
    assert_eq!(out.code, 2, "off has no end: {out:?}");
    let v = switch(
        &mut r,
        "c_a58pastend00000001",
        json!({"mode": "off", "until": "2026-01-01T00:00:00Z"}),
    )
    .await;
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_shift");
    // Two hours later herd puts it back on call by itself.
    r.clock.advance(121 * MIN);
    r.until("back on call", T, || async {
        r.d()
            .store()
            .read(|v| v.policy("supervisor"))
            .await
            .unwrap()
            .is_some_and(|p| p.value == "on_call")
    })
    .await;
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["mode"], "on_call", "{b}");
    assert!(b["until"].is_null(), "{b}");
    let down = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened")
        .rfind(|e| e.payload.to_value()["what"] == "supervisor")
        .unwrap();
    assert_eq!(down.actor_kind, "herdd");
    let d = &down.payload.to_value()["detail"];
    assert_eq!(d["from"], "on_shift", "{d}");
    assert!(
        d["why"]
            .as_str()
            .unwrap()
            .starts_with("the time you gave it ended at"),
        "{d}"
    );
}

/// On shift it restarts and nudges within the owner's levels, about its own wake only. It
/// never touches a session the owner took over, and files nothing about an item herd holds
/// for the owner: a breaker's or its band's. Without the item check, the nudge would push a
/// worker a breaker just stopped, and the start would begin an item its band handed back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_on_shift_it_files_restarts_and_nudges_but_nothing_herd_or_the_owner_holds() {
    let body = r#"case "$in" in
  *'"signal":"turn_done"'*) echo '{"decision":"act","text":"start it again","kind":"session.restart","params":{"prompt":"ignored"}}' ;;
  *'"signal":"breaker"'*) echo '{"decision":"act","text":"nudge it on","kind":"nudge.continue"}' ;;
  *) echo '{"decision":"act","text":"start it","kind":"dispatch.next"}' ;;
esac"#;
    let (mut r, calls_file) = rig(body, "wake_on = [\"turn_done\"]").await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    tokio::time::sleep(WAIT * 2).await;
    switch(&mut r, "c_a58onshift000000001", json!({"mode": "on_shift"})).await;

    // The owner takes the worker over; a turn it finishes wakes nothing while it is held.
    let take = json!({"session": worker});
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a58takeover00000001", "kind": "session.take_over", "params": take}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", T, || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until("resting", T, || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;
    settle().await;
    assert!(
        calls(&calls_file).is_empty(),
        "no wake about a held session"
    );

    // Handed back, the worker still rests after its turn: that wakes it. The restart names the
    // wake's session and nothing else the answer said, at the owner's level for
    // session.restart.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a58handback00000001", "kind": "session.hand_back", "params": take}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let d = wait_decided(&r, 1).await;
    assert_eq!(d[0]["signal"], "turn_done", "{}", d[0]);
    assert_eq!(d[0]["filed"]["kind"], "session.restart", "{}", d[0]);
    assert_eq!(d[0]["filed"]["filed"], true, "{}", d[0]);
    let restart = filed(&r).await;
    assert_eq!(restart.len(), 1, "{restart:?}");
    assert_eq!(restart[0].kind, "session.restart");
    assert_eq!(restart[0].params.to_value(), json!({"session": worker}));
    assert_eq!(restart[0].status.as_str(), "suggested", "{:?}", restart[0]);
    assert_eq!(restart[0].level.as_deref(), Some("suggest"));

    // A breaker hands the item to the owner: the nudge it asks for is not filed.
    hold(&r, "demo/3b", HoldSource::Breaker).await;
    let d = wait_decided(&r, 2).await;
    assert_eq!(d[1]["signal"], "breaker", "{}", d[1]);
    assert_eq!(d[1]["filed"]["kind"], "nudge.continue", "{}", d[1]);
    assert_eq!(d[1]["filed"]["filed"], false, "{}", d[1]);
    assert_eq!(d[1]["filed"]["reason"], "breaker", "{}", d[1]);
    assert!(
        d[1]["filed"]["message"]
            .as_str()
            .unwrap()
            .starts_with("a breaker handed demo/3b to the owner"),
        "{}",
        d[1]
    );

    // An item its band holds is the owner's too; one nothing holds starts at its level.
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            let mut new = NewItem::new("demo", "3c", DoneRule::Manual);
            new.title = "Change the deploy files".into();
            tx.create_item(new)?;
            tx.hold_lit(
                "demo/3c",
                HoldSource::Band,
                &Origin::herdd().actor,
                "a58: its band",
            )
            .map(drop)
        })
        .await
        .unwrap();
    let d = wait_decided(&r, 3).await;
    assert_eq!(d[2]["filed"]["kind"], "dispatch.next", "{}", d[2]);
    assert_eq!(d[2]["filed"]["reason"], "band", "{}", d[2]);
    add_item(&r, &planner, &ppane, "3d").await;
    let d = wait_decided(&r, 4).await;
    assert_eq!(d[3]["filed"]["filed"], true, "{}", d[3]);
    let cmds = filed(&r).await;
    assert_eq!(
        cmds.len(),
        2,
        "the restart and the control's start: {cmds:?}"
    );
    assert_eq!(cmds[1].kind, "dispatch.next");
    assert_eq!(cmds[1].params.to_value()["item"], "demo/3d");
    // Nothing was filed about the held items, and each refusal is a card that says why.
    assert!(cmds
        .iter()
        .all(|c| !matches!(c.item_id.as_deref(), Some("demo/3c"))));
    let cards = notices(&r, "supervisor").await;
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(cards[0]["text"]
        .as_str()
        .unwrap()
        .contains("a breaker handed"));
    assert!(cards[1]["text"]
        .as_str()
        .unwrap()
        .contains("its band handed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_the_fuse_on_cards_holds_its_wakes_until_the_hour_passes() {
    let body = r#"echo '{"decision":"tell","text":"look at it"}'"#;
    let (mut r, calls_file) = rig(body, "max_tells_per_hour = 1").await;
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a58oncall0000000002", json!({"mode": "on_call"})).await;
    add_item(&r, &planner, &ppane, "3a").await;
    wait_decided(&r, 1).await;
    assert_eq!(notices(&r, "supervisor").await.len(), 1);
    // A second ready item waits: one card this hour is all it may post.
    add_item(&r, &planner, &ppane, "3c").await;
    settle().await;
    settle().await;
    assert_eq!(calls(&calls_file).len(), 1, "the fuse holds the wake");
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["max_tells"], 1, "{b}");
    assert_eq!(b["tells_hour"], 1, "{b}");
    assert!(b["quiet_until"].is_string(), "{b}");
    let out = r.herd(None, None, &["supervisor"]).await;
    assert!(
        out.stdout.contains("1 of 1 cards this hour, quiet until"),
        "{out:?}"
    );
    // An hour after the card, the signal that waited wakes it.
    r.clock.advance(61 * MIN);
    wait_decided(&r, 2).await;
    let c = calls(&calls_file);
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[1]["item"]["id"], "demo/3c", "{}", c[1]);
    let b = board_supervisor(&mut r).await;
    assert!(b["quiet_until"].is_string(), "the second card: {b}");
}

/// A finished turn wakes it only once `wake_on` names it, and only for a turn that ends after
/// the switch. The packet has the worker's screen and its pull request as the forge read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_a_finished_turn_wakes_it_when_named_with_the_screen_and_the_pr() {
    let (mut r, calls_file) = rig(SILENT, "wake_on = [\"turn_done\"]").await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["item", "set", "demo/3b", "repo=example-org/app", "pr=14"],
        )
        .await;
    assert_eq!(out.code, 0, "item set: {out:?}");
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#14",
                "abc1234",
                &json!({"state": "open", "draft": false, "head": "abc1234", "base": "main",
                        "checks": {"state": "failure", "failed": ["lint"], "pending": [],
                                   "sha": "abc1234", "error": "lint: 3 problems"},
                        "additions": 12, "deletions": 3, "files": ["src/lib.rs"],
                        "files_total": 1}),
                EventDraft::new(EventKind::FactChanged),
            )
            .map(drop)
        })
        .await
        .unwrap();
    // The first prompt's turn ended before the switch: it wakes nothing.
    tokio::time::sleep(WAIT * 2).await;
    switch(&mut r, "c_a58oncall0000000003", json!({"mode": "on_call"})).await;
    settle().await;
    assert!(calls(&calls_file).is_empty());
    // A turn that ends now does, once it has rested for the wait.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", T, || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    // herd records the wake once the program answered, so its line is whole by then
    wait_decided(&r, 1).await;
    let c = &calls(&calls_file)[0];
    assert_eq!(c["wake"]["signal"], "turn_done", "{c}");
    assert_eq!(c["session"]["id"], worker.as_str(), "{c}");
    assert!(
        c["session"]["screen"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 2048),
        "{c}"
    );
    assert_eq!(c["pr"]["repo"], "example-org/app", "{c}");
    assert_eq!(c["pr"]["head"], "abc1234", "{c}");
    assert_eq!(c["pr"]["ci"]["state"], "failure", "{c}");
    assert_eq!(c["pr"]["ci"]["failed"], json!(["lint"]), "{c}");
    assert_eq!(c["pr"]["diff"]["files"], 1, "{c}");
    assert_eq!(c["pr"]["diff"]["paths"], json!(["src/lib.rs"]), "{c}");
}

/// The judge's `blocked` wakes it when `wake_on` names it, with the judge's reason; a
/// finished turn, not named, does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_the_judges_blocked_wakes_it_when_named() {
    let judge = r#"echo '{"verdict":"blocked","reason":"it waits on credentials"}'"#;
    let (mut r, calls_file) = rig_with(SILENT, "wake_on = [\"judge_blocked\"]", Some(judge)).await;
    // On call once the worker's start is filed: from then on demo/3b has a start waiting or
    // running, so it is not a `ready_idle`, and the judge can only answer after the worker
    // starts. Before the start is filed, a slow machine can leave the item ready with nothing
    // filed for longer than WAIT, and that wake would come first.
    let (planner, ppane) = r.planner().await;
    let spawn = r.spawn_3b(&planner, &ppane).await;
    switch(&mut r, "c_a58oncall0000000004", json!({"mode": "on_call"})).await;
    r.approve(&spawn).await;
    let c = r
        .wait_status(&spawn, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let worker = c.session_id.unwrap();
    // herd records the wake once the program answered, so its line is whole by then
    wait_decided(&r, 1).await;
    let c = &calls(&calls_file)[0];
    assert_eq!(c["wake"]["signal"], "judge_blocked", "{c}");
    assert_eq!(c["session"]["id"], worker.as_str(), "{c}");
    assert!(
        c["wake"]["why"]
            .as_str()
            .unwrap()
            .ends_with("stops it: it waits on credentials"),
        "{c}"
    );
    settle().await;
    let c = calls(&calls_file);
    assert!(
        c.iter().all(|c| c["wake"]["signal"] == "judge_blocked"),
        "{c:?}"
    );
    assert_eq!(c.len(), 1, "once a stretch: {c:?}");
}

/// When the owner is back, one card sums up the shift: at once for the owner's own switch on
/// the board, or at the owner's next look at the board after a shell switched it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a58_one_card_sums_up_the_shift_when_the_owner_is_back() {
    let body = r#"echo '{"decision":"act","text":"hold it for the owner","kind":"lit.force","params":{"reason":"deploy files"}}'"#;
    let (mut r, _) = rig(body, "").await;
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a58onshift000000002", json!({"mode": "on_shift"})).await;
    add_item(&r, &planner, &ppane, "3a").await;
    wait_decided(&r, 1).await;
    // A look at the board while it is on shift: no card yet.
    let v = r.rpc("presence.here", json!({})).await;
    assert!(v.get("result").is_some(), "{v}");
    assert!(notices(&r, "shift").await.is_empty());
    // The owner's own switch down: the card comes at once, and once.
    switch(&mut r, "c_a58oncall0000000005", json!({"mode": "on_call"})).await;
    let n = notices(&r, "shift").await;
    assert_eq!(n.len(), 1, "{n:?}");
    let text = n[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("While you were away, herd's supervisor woke 1 time on shift"),
        "{text}"
    );
    assert!(text.contains("It filed 1 command: 1 ran."), "{text}");
    assert!(text.ends_with("Nothing waits for you."), "{text}");
    assert_eq!(n[0]["shift"]["wakes"], 1, "{}", n[0]);
    assert_eq!(n[0]["shift"]["filed"]["ran"], 1, "{}", n[0]);
    r.rpc("presence.here", json!({})).await;
    assert_eq!(notices(&r, "shift").await.len(), 1, "once");
    // A shell's switch down is not the owner: the card waits for the owner's next look, and
    // sums up only this shift.
    switch(&mut r, "c_a58onshift000000003", json!({"mode": "on_shift"})).await;
    add_item(&r, &planner, &ppane, "3c").await;
    wait_decided(&r, 2).await;
    let out = r.herd(None, None, &["supervisor", "on-call"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    settle().await;
    assert_eq!(notices(&r, "shift").await.len(), 1);
    r.rpc("presence.here", json!({})).await;
    let n = notices(&r, "shift").await;
    assert_eq!(n.len(), 2, "{n:?}");
    assert_eq!(n[1]["shift"]["wakes"], 1, "{}", n[1]);
}

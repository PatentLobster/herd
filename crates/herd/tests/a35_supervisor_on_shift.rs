//! herd's supervisor on shift (profile.md section 6, "The supervisor"): on the fake herdr with
//! herdd in process, the owner puts it on shift, and each wake runs a fake supervisor, a
//! script that records what it was given and answers as the test says. What it files runs as
//! actor `supervisor` through the owner's levels; it never files a loosening, never approves,
//! and falls back to on call when its budget is spent. No model runs here.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_store::model::{Command, Event};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// How long a ready item waits before it wakes the supervisor.
const WAIT: Duration = Duration::from_millis(300);

const MIN: i64 = 60_000;

/// The fake supervisor: appends its standard input as one line to `calls`, then runs `body`
/// with the input in `$in`.
///
/// The line goes in with one write, as a real program writes a log line. `printf` in `sh` may
/// write a long line in pieces (macOS's `sh` writes 1024 bytes at a time), and a test that polls
/// the file in between would read half of it. `cat` copies the whole line from a scratch file in
/// one write.
fn supervisor_tool(dir: &Path, calls: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("supervisor.sh");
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
/// `extra` lines in its `[supervisor]` table, and whose example profile `edit` changes.
async fn rig(
    body: &str,
    extra: &str,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> (Rig, PathBuf) {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        edit(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    let calls = r.scratch.path().join("supervisor.calls");
    let tool = supervisor_tool(r.scratch.path(), &calls, body);
    std::fs::write(
        r.home.home.profile_dir().join("rules.toml"),
        format!(
            "schema = 0\n[supervisor]\nargv = [\"{}\"]\ntimeout_s = 10\n{extra}\n",
            tool.display()
        ),
    )
    .unwrap();
    r.timings.supervisor_wait_override = Some(WAIT);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, calls)
}

/// The owner's `supervisor.mode` from the web.
async fn switch(r: &mut Rig, id: &str, mode: &str) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "supervisor.mode", "params": {"mode": mode}}),
    )
    .await
}

/// The board's `supervisor`.
async fn board_supervisor(r: &mut Rig) -> Value {
    r.rpc("board.get", json!({})).await["result"]["supervisor"].clone()
}

/// The `supervisor.decided` events, oldest first.
async fn decided(r: &Rig) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "supervisor.decided")
        .collect()
}

async fn wait_decided(r: &Rig, n: usize) -> Vec<Event> {
    r.until("the supervisor's decisions", T, || async {
        decided(r).await.len() >= n
    })
    .await;
    decided(r).await
}

/// The `notice.raised` payloads of kind `supervisor`, oldest first.
async fn supervisor_notices(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "supervisor")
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

/// A few rule passes, for anything that should not happen.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1200)).await;
}

const SILENT: &str = r#"echo '{"decision":"silent"}'"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_on_shift_waits_for_the_owners_approval_and_off_applies_at_once() {
    let (mut r, _) = rig(SILENT, "", |b| b).await;
    // From a shell, on shift is a loosening: it waits for the owner.
    let out = r
        .herd(None, None, &["--json", "supervisor", "on-shift"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(board_supervisor(&mut r).await["mode"], "off");
    // The owner confirms a loosening a shell filed.
    let v = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(v["error"]["detail"]["reason"], "confirm", "{v}");
    let v = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert!(v.get("result").is_some(), "{v}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_shift");
    let evs = r.events().await;
    let loosened = evs
        .iter()
        .filter(|e| e.kind == "policy.loosened")
        .map(|e| e.payload.to_value())
        .find(|p| p["what"] == "supervisor")
        .expect("policy.loosened");
    assert_eq!(loosened["detail"]["mode"], "on_shift", "{loosened}");
    assert_eq!(loosened["detail"]["from"], "off", "{loosened}");
    assert!(evs.iter().any(|e| {
        let p = e.payload.to_value();
        e.kind == "notice.raised"
            && p["kind"] == "loosened"
            && p["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("herd's supervisor is on shift"))
    }));
    // Back to on call from a shell: lower, so at once.
    let out = r.herd(None, None, &["supervisor", "on-call"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_call");
    let tightened = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened")
        .map(|e| e.payload.to_value())
        .find(|p| p["what"] == "supervisor")
        .expect("policy.tightened");
    assert_eq!(tightened["detail"]["from"], "on_shift", "{tightened}");
    // Off from a shell: at once.
    let out = r.herd(None, None, &["supervisor", "off"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "off");
    // The owner's own click on the board puts it on shift at once.
    let v = switch(&mut r, "c_a35ownershift000001", "on_shift").await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_shift");
    let out = r.herd(None, None, &["supervisor"]).await;
    assert!(out.stdout.contains("supervisor on shift"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_an_act_beyond_the_owners_level_is_refused_and_one_at_it_runs_as_the_supervisor() {
    // The owner's levels: herd never dispatches by itself, and closes sessions without asking.
    let body = r#"case "$in" in
  *'"signal":"needs_user"'*) echo '{"decision":"act","text":"the worker waits on a question it can answer itself; stop it","kind":"session.close","params":{"force":true}}' ;;
  *) echo '{"decision":"act","text":"demo/3a is ready and no worker works","kind":"dispatch.next","params":{"item":"demo/3a"}}' ;;
esac"#;
    let (mut r, calls_file) = rig(body, "", |b| {
        b.set("policy.toml", "levels.\"session.close\"", "auto".into())
            .set("policy.toml", "levels.\"dispatch.next\"", "off".into())
    })
    .await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let hs = r.session(&worker).await.harness_session_id.unwrap();
    switch(&mut r, "c_a35onshift000000002", "on_shift").await;
    // A ready item: the supervisor asks herd to start it, and the owner's level is off.
    add_item(&r, &planner, &ppane, "3a").await;
    let d = wait_decided(&r, 1).await;
    let c = calls(&calls_file);
    assert_eq!(c[0]["mode"], "on_shift", "{}", c[0]);
    assert_eq!(
        c[0]["may_file"],
        json!([
            "dispatch.next",
            "session.close",
            "lit.force",
            "session.restart",
            "nudge.continue",
            "nudge.ci"
        ]),
        "{}",
        c[0]
    );
    let p = d[0].payload.to_value();
    assert_eq!(p["filed"]["kind"], "dispatch.next", "{p}");
    assert_eq!(p["filed"]["status"], "refused", "{p}");
    assert_eq!(p["filed"]["reason"], "level_off", "{p}");
    let cmds = filed(&r).await;
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert_eq!(cmds[0].status.as_str(), "refused");
    assert_eq!(cmds[0].params.to_value()["item"], "demo/3a");
    // Refused, it is a card that says so; no worker started.
    let cards = supervisor_notices(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(
        cards[0]["text"]
            .as_str()
            .unwrap()
            .contains("dispatch.next was refused (level_off)"),
        "{cards:?}"
    );
    assert!(r
        .sessions()
        .await
        .iter()
        .all(|s| s.item_id.as_deref() != Some("demo/3a")));
    // A question: the supervisor stops the worker, at the owner's level for session.close.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    wait_decided(&r, 2).await;
    let close = filed(&r)
        .await
        .into_iter()
        .find(|c| c.kind == "session.close")
        .expect("a session.close");
    let close = r
        .wait_status(&close.id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(close.status.as_str(), "done", "{close:?}");
    assert_eq!(close.actor_kind, "supervisor");
    assert_eq!(close.channel, "internal");
    assert_eq!(close.approved_by.as_deref(), Some("herd"));
    assert_eq!(close.level.as_deref(), Some("auto"));
    // It names the wake's session, and only that: its `force` was dropped.
    assert_eq!(close.params.to_value(), json!({"session": worker}));
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
    // A ran act posts no card of its own; it is in the "decided without you" list, with its
    // undo: the worker opened again on its conversation.
    assert_eq!(supervisor_notices(&r).await.len(), 1);
    let b = board_supervisor(&mut r).await;
    let list = b["decided"].as_array().unwrap();
    assert_eq!(list.len(), 1, "only what ran: {b}");
    assert_eq!(list[0]["kind"], "session.close", "{b}");
    assert_eq!(list[0]["session"], worker.as_str(), "{b}");
    assert_eq!(list[0]["undo"]["kind"], "session.start", "{b}");
    assert_eq!(
        list[0]["undo"]["params"],
        json!({"role": "worker", "plan": "demo", "item": "demo/3b", "harness": "claude",
               "resume": hs}),
        "{b}"
    );
    // The owner takes it back.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a35undoclose0000001", "kind": "session.start",
                   "params": list[0]["undo"]["params"].clone()}),
        )
        .await;
    assert!(v.get("result").is_some(), "{v}");
    let c = r
        .wait_status("c_a35undoclose0000001", &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let start = r.requests("agent.start").last().unwrap().clone();
    assert!(
        start.params["args"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|w| w[0] == "--resume" && w[1] == hs.as_str()),
        "{start:?}"
    );
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["decided"][0]["undone"], true, "{b}");
    assert!(b["decided"][0]["undo"].is_null(), "{b}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_it_never_files_a_loosening_or_approves_its_own_suggestion() {
    let body = r#"case "$in" in
  *'"signal":"needs_user"'*) echo '{"decision":"act","text":"stop the worker","kind":"session.close"}' ;;
  *'"id":"demo/3a"'*) echo '{"decision":"act","text":"give herd an away window","kind":"grant.create","params":{"origin":"away","kinds":["session.close"]}}' ;;
  *'"id":"demo/3c"'*) echo '{"decision":"act","text":"stay on shift","kind":"supervisor.mode","params":{"mode":"on_shift"}}' ;;
  *'"id":"demo/3d"'*) echo '{"decision":"act","text":"merge it","kind":"pr.merge","params":{"item":"demo/3d"}}' ;;
  *) echo '{"decision":"act","text":"lift the hold","kind":"lit.clear","params":{"item":"demo/3e"}}' ;;
esac"#;
    let (mut r, _) = rig(body, "", |b| b).await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    switch(&mut r, "c_a35onshift000000003", "on_shift").await;
    // Its own suggestion: session.close is at click, so the stop waits for the owner.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    wait_decided(&r, 1).await;
    // Four loosenings and a merge: never filed, whatever the answer says.
    for key in ["3a", "3c", "3d", "3e"] {
        add_item(&r, &planner, &ppane, key).await;
    }
    let d = wait_decided(&r, 5).await;
    settle().await;
    let mut refused = Vec::new();
    for e in &d {
        let p = e.payload.to_value();
        if p["filed"]["filed"] == false {
            assert_eq!(p["filed"]["reason"], "not_allowed", "{p}");
            refused.push(p["filed"]["kind"].as_str().unwrap().to_string());
        }
    }
    refused.sort();
    assert_eq!(
        refused,
        ["grant.create", "lit.clear", "pr.merge", "supervisor.mode"],
        "{d:?}"
    );
    let cmds = filed(&r).await;
    assert_eq!(cmds.len(), 1, "only the stop: {cmds:?}");
    assert_eq!(cmds[0].kind, "session.close");
    assert_eq!(cmds[0].status.as_str(), "suggested", "{:?}", cmds[0]);
    assert_eq!(cmds[0].level.as_deref(), Some("click"));
    assert!(cmds[0].approved_by.is_none());
    // Each refusal is a card for the owner; the stop is a card of its own (the command).
    let cards = supervisor_notices(&r).await;
    assert_eq!(cards.len(), 4, "{cards:?}");
    assert!(cards.iter().all(|c| c["text"]
        .as_str()
        .unwrap()
        .contains("the supervisor files only dispatch.next, session.close, lit.force")));
    // Nothing it did approved its suggestion or changed its own mode; the owner's click does.
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_shift");
    let id = cmds[0].id.clone();
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.approved_by.as_deref(), Some("owner"));
    // What the owner approved is not "decided without you".
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["decided"], json!([]), "{b}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_the_brief_lists_every_decision_and_its_hold_comes_off() {
    let at_ms = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock) + 2 * MIN;
    let hhmm = herd_protocol::format_ms(at_ms)[11..16].to_string();
    let body = r#"case "$in" in
  *'"id":"demo/3a"'*) echo '{"decision":"silent"}' ;;
  *'"id":"demo/3c"'*) echo '{"decision":"act","text":"merge it","kind":"pr.merge","params":{"item":"demo/3c"}}' ;;
  *) echo '{"decision":"act","text":"demo/3d touches the deploy files","kind":"lit.force","params":{"item":"demo/3d","reason":"it touches the deploy files"},"cost_usd":0.02}' ;;
esac"#;
    let (mut r, _) = rig(body, "", |b| {
        b.set("profile.toml", "digest.at", hhmm.clone().into())
    })
    .await;
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a35onshift000000004", "on_shift").await;
    for key in ["3a", "3c", "3d"] {
        add_item(&r, &planner, &ppane, key).await;
    }
    let d = wait_decided(&r, 3).await;
    // The hold: the supervisor's own, as actor supervisor.
    let force = filed(&r)
        .await
        .into_iter()
        .find(|c| c.kind == "lit.force")
        .expect("a lit.force");
    assert_eq!(force.status.as_str(), "done", "{force:?}");
    let hold = force.result.clone().unwrap().to_value()["hold"].clone();
    assert_eq!(hold["id"], "force:supervisor", "{hold}");
    assert_eq!(hold["by"]["kind"], "supervisor", "{hold}");
    assert_eq!(hold["reason"], "supervisor: it touches the deploy files");
    // The brief: every decision under "Supervisor", what ran under "Decided without you".
    r.clock.advance(2 * MIN);
    let file = r.home.home.generated_dir().join("digest.md");
    r.until("the brief", T, || async { file.exists() }).await;
    let brief = std::fs::read_to_string(&file).unwrap();
    assert!(brief.contains("## Merged (0)"), "{brief}");
    assert!(brief.contains("## Supervisor (3)"), "{brief}");
    assert!(brief.contains("ready_idle: silent"), "{brief}");
    assert!(
        brief.contains("ready_idle: act: merge it (herd did not file pr.merge"),
        "{brief}"
    );
    assert!(
        brief.contains("act: demo/3d touches the deploy files (lit.force ran without you)"),
        "{brief}"
    );
    assert!(brief.contains("## Decided without you (1)"), "{brief}");
    assert!(
        brief.contains(
            "lit.force demo/3d: it touches the deploy files (undo on the board: Lift its hold)"
        ),
        "{brief}"
    );
    assert_eq!(d.len(), 3);
    // The owner lifts its hold from the board, and the list says so.
    let b = board_supervisor(&mut r).await;
    let entry = &b["decided"][0];
    assert_eq!(entry["kind"], "lit.force", "{b}");
    assert_eq!(entry["undo"]["kind"], "lit.clear", "{b}");
    assert_eq!(
        entry["undo"]["params"]["holds"][0]["id"],
        "force:supervisor"
    );
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a35undohold00000001", "kind": "lit.clear",
                   "params": entry["undo"]["params"].clone()}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let holds = r
        .d()
        .store()
        .read(|v| v.lit_holds("demo/3d"))
        .await
        .unwrap();
    assert!(holds.is_empty(), "{holds:?}");
    let b = board_supervisor(&mut r).await;
    assert_eq!(b["decided"][0]["undone"], true, "{b}");
    assert!(b["decided"][0]["undo"].is_null(), "{b}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_over_budget_it_falls_back_to_on_call_once() {
    let body = r#"echo '{"decision":"act","text":"hold it","kind":"lit.force","params":{},"cost_usd":0.6}'"#;
    let (mut r, calls_file) = rig(body, "budget_usd = 0.5", |b| b).await;
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a35onshift000000005", "on_shift").await;
    add_item(&r, &planner, &ppane, "3a").await;
    let d = wait_decided(&r, 1).await;
    // This wake spent the budget: nothing is filed, and herd says why on its card.
    let p = d[0].payload.to_value();
    assert_eq!(p["filed"]["filed"], false, "{p}");
    assert_eq!(p["filed"]["reason"], "budget", "{p}");
    assert!(filed(&r).await.is_empty());
    r.until("back on call", T, || async {
        supervisor_notices(&r)
            .await
            .iter()
            .any(|n| n["text"].as_str().unwrap().contains("back on call"))
    })
    .await;
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_call");
    let fell = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened" && e.payload.to_value()["what"] == "supervisor")
        .collect::<Vec<_>>();
    assert_eq!(fell.len(), 1, "{fell:?}");
    assert_eq!(fell[0].actor_kind, "herdd");
    let detail = &fell[0].payload.to_value()["detail"];
    assert_eq!(detail["from"], "on_shift", "{detail}");
    assert!(detail["why"].as_str().unwrap().contains("today's budget"));
    // Later signals are dropped, and it says nothing more.
    add_item(&r, &planner, &ppane, "3c").await;
    add_item(&r, &planner, &ppane, "3d").await;
    settle().await;
    settle().await;
    assert_eq!(calls(&calls_file).len(), 1, "no wake past the budget");
    let n = supervisor_notices(&r).await;
    let said: Vec<&Value> = n.iter().filter(|x| x.get("decision").is_none()).collect();
    assert_eq!(said.len(), 1, "said once: {n:?}");
    assert_eq!(board_supervisor(&mut r).await["mode"], "on_call");
}

/// It never touches a session the owner holds (N1). A question from a worker the owner took
/// over wakes nothing; handed back, the question still stands and wakes it once. When the
/// owner takes the worker over again while the program runs, herd files nothing about the
/// worker's item and posts no card. Without the filter the supervisor would be woken about a
/// pane the owner is typing in; without the second look, its `lit.force` would land on the
/// item the owner holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a35_it_never_touches_a_session_the_owner_holds() {
    // The fake waits for the test's go before it answers.
    let body = r#"i=0
while [ ! -f 'GOFILE' ] && [ $i -lt 80 ]; do sleep 0.1; i=$((i+1)); done
echo '{"decision":"act","text":"hold the item while its worker waits","kind":"lit.force"}'"#;
    let (mut r, calls_file) = rig(body, "", |b| b).await;
    let go = r.scratch.path().join("go");
    let tool = r.scratch.path().join("bin").join("supervisor.sh");
    let text = std::fs::read_to_string(&tool).unwrap();
    std::fs::write(&tool, text.replace("GOFILE", &path_str(&go))).unwrap();
    let (_, _, worker, wpane, _) = r.worker().await;
    switch(&mut r, "c_a35onshift000000009", "on_shift").await;
    let take = json!({"session": worker});
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a35takeover00000001", "kind": "session.take_over", "params": take}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");

    // Held, the worker asks the owner something: nothing wakes the supervisor.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    settle().await;
    assert!(
        calls(&calls_file).is_empty(),
        "no wake about a held session"
    );
    assert!(decided(&r).await.is_empty());

    // Handed back, the question still waits: it wakes the supervisor once.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a35handback00000001", "kind": "session.hand_back",
                   "params": {"session": worker}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("the wake", T, || async { !calls(&calls_file).is_empty() })
        .await;
    let c = calls(&calls_file);
    assert_eq!(c[0]["wake"]["signal"], "needs_user", "{}", c[0]);
    assert_eq!(c[0]["session"]["id"], worker.as_str(), "{}", c[0]);
    assert_eq!(c[0]["board"]["sessions"]["held"], 0, "{}", c[0]);

    // The owner takes the worker over again before the supervisor answers.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a35takeover00000002", "kind": "session.take_over", "params": take}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    std::fs::write(&go, b"").unwrap();
    let d = wait_decided(&r, 1).await;
    let p = d[0].payload.to_value();
    assert_eq!(p["decision"], "act", "{p}");
    assert_eq!(p["filed"]["kind"], "lit.force", "{p}");
    assert_eq!(p["filed"]["filed"], false, "{p}");
    assert_eq!(p["filed"]["reason"], "held", "{p}");
    // Nothing filed, no card, and the item holds only the owner's take over.
    settle().await;
    assert!(filed(&r).await.is_empty(), "{:?}", filed(&r).await);
    assert!(supervisor_notices(&r).await.is_empty());
    let holds: Vec<String> = r
        .d()
        .store()
        .read(|v| v.lit_holds("demo/3b"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.id())
        .collect();
    assert_eq!(holds, [format!("takeover:{worker}")]);
    assert_eq!(calls(&calls_file).len(), 1, "the signal woke it once");
}

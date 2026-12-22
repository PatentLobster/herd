//! herd's supervisor on call (profile.md section 6, "The supervisor"; a35 has it on shift): on
//! the fake herdr with herdd in process, the owner switches it on, a code filter lets only a
//! few signals through, and each wake runs a fake supervisor, a script that records what it
//! was given and answers as the test says. No model runs here.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_store::model::Event;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// How long a ready item waits before it wakes the supervisor, in the tests that need it.
const WAIT: Duration = Duration::from_millis(300);

/// The fake supervisor: appends its standard input as one line to `calls`, then runs `body`.
fn supervisor_tool(dir: &Path, calls: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("supervisor.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\nprintf '%s\\n' \"$in\" >> '{}'\n{body}\n",
            calls.display()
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

struct Supervised {
    r: Rig,
    calls: PathBuf,
}

/// A started rig whose approved `rules.toml` names the fake supervisor running `body`, with
/// `extra` lines in its `[supervisor]` table. `wait` replaces how long a ready item waits.
async fn supervised(body: &str, extra: &str, wait: Option<Duration>) -> Supervised {
    let mut r = Rig::prepared().await;
    let calls = r.scratch.path().join("supervisor.calls");
    let tool = supervisor_tool(r.scratch.path(), &calls, body);
    std::fs::write(
        r.home.home.profile_dir().join("rules.toml"),
        format!(
            "schema = 0\n[supervisor]\nargv = [\"{}\"]\n{extra}\n",
            tool.display()
        ),
    )
    .unwrap();
    r.timings.supervisor_wait_override = wait;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    Supervised { r, calls }
}

/// The owner's `supervisor.mode` from the web.
async fn switch(r: &mut Rig, id: &str, mode: &str) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "supervisor.mode", "params": {"mode": mode}}),
    )
    .await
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
    r.until("the supervisor's decision", T, || async {
        decided(r).await.len() >= n
    })
    .await;
    decided(r).await
}

/// The `notice.raised` payloads of kind `supervisor`, oldest first: its cards, and herd's
/// notices about it.
async fn supervisor_notices(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "supervisor")
        .collect()
}

/// The commands in the store.
async fn commands(r: &Rig) -> Vec<herd_store::model::Command> {
    r.d()
        .store()
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_on_call_and_on_shift_need_a_supervisor() {
    let mut r = Rig::ready().await;
    // No [supervisor] in rules.toml: nothing to put on call or on shift.
    let v = switch(&mut r, "c_a25nosupervisor0001", "on_call").await;
    assert_eq!(v["error"]["code"], "precondition", "{v}");
    assert_eq!(v["error"]["detail"]["reason"], "no_supervisor", "{v}");
    let v = switch(&mut r, "c_a25onshift000000001", "on_shift").await;
    assert_eq!(v["error"]["detail"]["reason"], "no_supervisor", "{v}");
    let out = r.herd(None, None, &["supervisor", "on-shift"]).await;
    assert_eq!(out.code, 6, "no supervisor to put on shift: {out:?}");
    // Off always applies.
    let v = switch(&mut r, "c_a25offalways0000001", "off").await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let out = r.herd(None, None, &["supervisor"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("none is set up"), "{out:?}");
    let board = r.rpc("board.get", json!({})).await;
    assert!(board["result"].get("supervisor").is_none(), "{board}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_a_question_wakes_it_once_and_its_tell_is_a_card() {
    let s = supervised(
        r#"echo '{"decision":"tell","text":"the worker on demo/3b asks which database to use","cost_usd":0.01}'"#,
        "timeout_s = 10",
        None,
    )
    .await;
    let (mut r, calls_file) = (s.r, s.calls);
    let (_, _, worker, wpane, _) = r.worker().await;
    // The owner puts it on call: at once, and no notice for the owner's own click.
    let v = switch(&mut r, "c_a25oncall0000000001", "on_call").await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let loosened = r
        .events()
        .await
        .into_iter()
        .any(|e| e.kind == "policy.loosened" && e.payload.to_value()["what"] == "supervisor");
    assert!(loosened);
    // What happened before, and the turns, spawns and milestones of a working day, wake
    // nothing: the filter lets none of it through.
    settle().await;
    assert!(calls(&calls_file).is_empty(), "nothing woke it yet");
    // A question to the owner does.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let d = wait_decided(&r, 1).await;
    let c = calls(&calls_file);
    assert_eq!(c.len(), 1, "one wake: {c:?}");
    assert_eq!(c[0]["wake"]["signal"], "needs_user", "{}", c[0]);
    assert_eq!(c[0]["session"]["id"], worker.as_str(), "{}", c[0]);
    assert_eq!(c[0]["item"]["id"], "demo/3b", "{}", c[0]);
    assert!(c[0]["board"]["sessions"].is_object(), "{}", c[0]);
    assert_eq!(c[0]["today"]["wakes"], 0, "{}", c[0]);
    // Exactly one decision, recorded as the supervisor.
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].actor_kind, "supervisor");
    let p = d[0].payload.to_value();
    assert_eq!(p["decision"], "tell", "{p}");
    assert_eq!(p["signal"], "needs_user", "{p}");
    assert_eq!(d[0].session_id.as_deref(), Some(worker.as_str()));
    let cards = supervisor_notices(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["decision"], "tell");
    assert!(cards[0]["text"]
        .as_str()
        .unwrap()
        .contains("asks which database"));
    // The card is on the board, and so is the meter.
    let board = r.rpc("board.get", json!({})).await;
    let b = &board["result"];
    let row = b["sections"]["notices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["supervisor"]["decision"] == "tell")
        .cloned()
        .unwrap_or_else(|| panic!("a supervisor card: {board}"));
    assert!(row["supervisor"].get("command").is_none(), "{row}");
    assert_eq!(b["supervisor"]["mode"], "on_call", "{board}");
    assert_eq!(b["supervisor"]["today"]["wakes"], 1, "{board}");
    assert_eq!(b["supervisor"]["today"]["usd"], 0.01, "{board}");
    assert_eq!(b["supervisor"]["stopped"], false, "{board}");
    // Its cost is herd's own spend in the cost ledger: in its role and in the day's total.
    // Before, the ledger left it out of both.
    let role = b["costs"]["roles"]
        .as_array()
        .and_then(|l| l.iter().find(|x| x["role"] == "supervisor"))
        .cloned()
        .unwrap_or_else(|| panic!("a supervisor row in the ledger: {board}"));
    assert_eq!(
        (&role["today_usd"], &role["own"], &role["unknown_calls"]),
        (&json!(0.01), &json!(true), &json!(0)),
        "{role}"
    );
    assert_eq!(b["costs"]["today_usd"], 0.01, "{board}");
    // The question still waits, but it woke the supervisor once.
    settle().await;
    assert_eq!(calls(&calls_file).len(), 1);
    assert_eq!(decided(&r).await.len(), 1);
    // A session switches it off at once; putting it back on call waits for the owner.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["supervisor", "off"])
        .await;
    assert_eq!(out.code, 0, "off applies at once: {out:?}");
    let board = r.rpc("board.get", json!({})).await;
    assert_eq!(board["result"]["supervisor"]["mode"], "off", "{board}");
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["--json", "supervisor", "on-call"],
        )
        .await;
    assert_eq!(out.code, 8, "on call waits for the owner: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let v = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(v["error"]["detail"]["reason"], "confirm", "{v}");
    let v = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert!(v.get("result").is_some(), "{v}");
    let board = r.rpc("board.get", json!({})).await;
    assert_eq!(board["result"]["supervisor"]["mode"], "on_call", "{board}");
    let notice = r.events().await.into_iter().any(|e| {
        let p = e.payload.to_value();
        e.kind == "notice.raised"
            && p["kind"] == "loosened"
            && p["text"] == "herd's supervisor is on call"
    });
    assert!(notice, "a session's switch tells the owner once approved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_act_is_only_a_card_with_the_command() {
    let s = supervised(
        r#"echo '{"decision":"act","text":"demo/3a is ready and no worker works","command":"herd spawn demo/3a"}'"#,
        "timeout_s = 10",
        Some(WAIT),
    )
    .await;
    let (mut r, calls_file) = (s.r, s.calls);
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a25oncall0000000002", "on_call").await;
    let before: Vec<String> = commands(&r).await.into_iter().map(|c| c.id).collect();
    add_item(&r, &planner, &ppane, "3a").await;
    let d = wait_decided(&r, 1).await;
    let c = calls(&calls_file);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["wake"]["signal"], "ready_idle", "{}", c[0]);
    assert_eq!(c[0]["item"]["id"], "demo/3a", "{}", c[0]);
    let p = d[0].payload.to_value();
    assert_eq!(p["decision"], "act", "{p}");
    assert_eq!(p["command"], "herd spawn demo/3a", "{p}");
    let cards = supervisor_notices(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["command"], "herd spawn demo/3a");
    // herd never runs it: no command was filed after the item, by anyone.
    settle().await;
    let after = commands(&r).await;
    let filed: Vec<_> = after
        .iter()
        .filter(|c| !before.contains(&c.id) && c.kind != "item.create")
        .collect();
    assert!(filed.is_empty(), "nothing ran: {filed:?}");
    assert!(after.iter().all(|c| c.actor_kind != "supervisor"));
    let board = r.rpc("board.get", json!({})).await;
    let row = board["result"]["sections"]["notices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["supervisor"]["decision"] == "act")
        .cloned()
        .unwrap_or_else(|| panic!("an act card: {board}"));
    assert_eq!(row["supervisor"]["command"], "herd spawn demo/3a", "{row}");
    assert_eq!(calls(&calls_file).len(), 1, "one wake per signal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_the_daily_budget_stops_wakes_with_one_notice() {
    let s = supervised(
        r#"echo '{"decision":"digest","text":"a new item is ready","cost_usd":0.6}'"#,
        "timeout_s = 10\nbudget_usd = 0.5",
        Some(WAIT),
    )
    .await;
    let (mut r, calls_file) = (s.r, s.calls);
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a25oncall0000000003", "on_call").await;
    add_item(&r, &planner, &ppane, "3a").await;
    let d = wait_decided(&r, 1).await;
    // A digest line posts no card.
    assert_eq!(d[0].payload.to_value()["decision"], "digest");
    assert!(supervisor_notices(&r).await.is_empty());
    // The day's budget is spent: the next signals are dropped, with one notice.
    add_item(&r, &planner, &ppane, "3c").await;
    add_item(&r, &planner, &ppane, "3d").await;
    r.until("the budget notice", T, || async {
        !supervisor_notices(&r).await.is_empty()
    })
    .await;
    settle().await;
    assert_eq!(calls(&calls_file).len(), 1, "no wake past the budget");
    let n = supervisor_notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0]["text"].as_str().unwrap().contains("today's budget"),
        "{n:?}"
    );
    let board = r.rpc("board.get", json!({})).await;
    let b = &board["result"]["supervisor"];
    assert_eq!(b["stopped"], true, "{board}");
    assert_eq!(b["today"]["usd"], 0.6, "{board}");
    assert_eq!(b["budget_usd"], 0.5, "{board}");
    let out = r.herd(None, None, &["supervisor"]).await;
    assert!(out.stdout.contains("budget spent"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_a_bad_or_slow_answer_posts_nothing() {
    // The first wake answers an act whose command would run more than herd, the second never
    // answers: neither posts a card, and each kind of failure raises one notice. The timeout
    // leaves the first answer room on a loaded machine; the second sleeps well past it.
    let s = supervised(
        &format!(
            "if [ \"$(wc -l < '{}')\" -le 1 ]; then\n\
             echo '{{\"decision\":\"act\",\"text\":\"clean up\",\"command\":\"herd pause; rm -rf /\"}}'\n\
             else sleep 5; fi",
            "CALLS"
        ),
        "timeout_s = 3",
        Some(WAIT),
    )
    .await;
    let (mut r, calls_file) = (s.r, s.calls);
    // The script counts its own calls.
    let tool = r.scratch.path().join("bin").join("supervisor.sh");
    let text = std::fs::read_to_string(&tool).unwrap();
    std::fs::write(&tool, text.replace("CALLS", &path_str(&calls_file))).unwrap();
    let (planner, ppane) = r.planner().await;
    switch(&mut r, "c_a25oncall0000000004", "on_call").await;
    add_item(&r, &planner, &ppane, "3a").await;
    let d = wait_decided(&r, 1).await;
    let p = d[0].payload.to_value();
    assert!(p["decision"].is_null(), "{p}");
    assert_eq!(p["error"], "malformed", "{p}");
    add_item(&r, &planner, &ppane, "3c").await;
    let d = wait_decided(&r, 2).await;
    let p = d[1].payload.to_value();
    assert!(p["decision"].is_null(), "{p}");
    assert_eq!(p["error"], "timeout", "{p}");
    settle().await;
    let n = supervisor_notices(&r).await;
    assert!(
        n.iter().all(|x| x.get("decision").is_none()),
        "no card: {n:?}"
    );
    assert_eq!(n.len(), 2, "one notice per kind of failure: {n:?}");
    assert!(n
        .iter()
        .all(|x| x["text"].as_str().unwrap().contains("gave no answer")));
    assert_eq!(calls(&calls_file).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a25_a_breaker_trip_wakes_it_once() {
    let s = supervised(
        r#"echo '{"decision":"silent","text":""}'"#,
        "timeout_s = 10",
        None,
    )
    .await;
    let (mut r, calls_file) = (s.r, s.calls);
    let (_, _, worker, wpane, _) = r.worker().await;
    let hs = r.session(&worker).await.harness_session_id.unwrap();
    switch(&mut r, "c_a25oncall0000000005", "on_call").await;
    // Claude Code's StopFailure hook on a rate limit trips the item's breaker.
    let stop = json!({
        "hook_event_name": "StopFailure",
        "session_id": hs,
        "transcript_path": "/home/user/.claude/projects/x/t.jsonl",
        "cwd": "/home/user/src/app",
        "error": "rate_limit",
        "error_details": "429 Too Many Requests",
        "last_assistant_message": "API Error: Rate limit reached"
    })
    .to_string()
    .into_bytes();
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&stop),
            &["hook", "claude", "turn-failed"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let d = wait_decided(&r, 1).await;
    let c = calls(&calls_file);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["wake"]["signal"], "breaker", "{}", c[0]);
    assert_eq!(c[0]["item"]["id"], "demo/3b", "{}", c[0]);
    assert_eq!(c[0]["session"]["id"], worker.as_str(), "{}", c[0]);
    assert!(c[0]["wake"]["why"]
        .as_str()
        .unwrap()
        .contains("breaker on session.usage_limited"));
    assert_eq!(d[0].payload.to_value()["decision"], "silent");
    // `silent` posts nothing, and the hold, which lasts, wakes it no more.
    settle().await;
    assert!(supervisor_notices(&r).await.is_empty());
    assert_eq!(calls(&calls_file).len(), 1);
}

//! Breakers in the whole story (profile.md section 3, "`[breakers]`"): a worker that loops, makes
//! no progress or meets a usage limit trips its item's breaker. herd forces the item Lit with
//! its own hold, withdraws what it filed for the item and still waits, files nothing of its
//! own for it any more and hands it back to the owner with one card naming what tripped and
//! the evidence. Only the owner's clear lets herd work the item again. The pull request comes
//! from a fake GitHub (synthetic answers in GitHub's shape, no network).

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{ForgeError, GitHub};
use herd_protocol::format_ms;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// One lane for every task item whose dark light types `nudge.ci` without asking.
const LANE: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "nudge.ci" = "auto" }
max_hours = 8
"#;

/// GitHub as the fake answers it: one standing answer the test changes.
#[derive(Default)]
struct FakeHub {
    standing: Mutex<Option<Value>>,
}

impl GitHub for FakeHub {
    fn graphql(&self, _host: &str, _account: &str, _body: &Value) -> Result<Value, ForgeError> {
        Ok(self
            .standing
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| json!({"data": {"search": {"nodes": []}}})))
    }
}

impl FakeHub {
    /// `example-org/app#12` at `head`, whose commit holds `tree`; with `failing`, one check of
    /// that name failed and said that line, otherwise CI passed.
    fn answer(&self, head: &str, tree: &str, failing: Option<(&str, &str)>) {
        let (state, contexts) = match failing {
            Some((name, title)) => (
                "FAILURE",
                json!([
                    {"__typename": "CheckRun", "name": "lint", "conclusion": "SUCCESS",
                     "status": "COMPLETED", "title": "all good"},
                    {"__typename": "CheckRun", "name": name, "conclusion": "FAILURE",
                     "status": "COMPLETED", "title": title}
                ]),
            ),
            None => ("SUCCESS", json!([])),
        };
        let node = json!({
            "number": 12, "title": "Add the widget", "state": "OPEN", "isDraft": false,
            "createdAt": "2026-12-20T09:00:00Z", "updatedAt": "2026-12-20T09:30:00Z",
            "headRefName": "example-user/widget", "headRefOid": head, "baseRefName": "main",
            "additions": 10, "deletions": 2, "author": {"login": "example-user"},
            "repository": {"nameWithOwner": "example-org/app", "visibility": "PRIVATE"},
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null,
            "mergeCommit": null,
            "commits": {"nodes": [{"commit": {"oid": head, "tree": {"oid": tree},
                "statusCheckRollup": {"state": state, "contexts": {"nodes": contexts}}}}]},
            "reviewThreads": {"nodes": []},
            "labels": {"nodes": []},
            "files": {"totalCount": 1, "nodes": [{"path": "src/widget.rs"}]}
        });
        *self.standing.lock().unwrap() = Some(json!({"data": {
            "search": {"nodes": []},
            "p0": {"pullRequest": node},
        }}));
    }
}

/// A started rig whose forge reads the fake GitHub, with `extra` appended to the approved
/// `policy.toml`, and the worker of `demo/3b` on `example-org/app#12`.
struct Hub {
    r: Rig,
    hub: Arc<FakeHub>,
    worker: String,
}

async fn with_hub(extra: &str) -> Hub {
    let hub = Arc::new(FakeHub::default());
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{extra}")).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(hub.clone() as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane, worker, _, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "repo=example-org/app", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    Hub { r, hub, worker }
}

/// The lane of `demo/3b` as `items.get` gives it.
async fn lane_of_3b(r: &mut Rig) -> Value {
    let got = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    got["result"]["item"]["lane"].clone()
}

/// The payloads of the events of `kind`, oldest first, keeping those `keep` takes.
async fn payloads(r: &Rig, kind: &str, keep: impl Fn(&Value) -> bool) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload.to_value())
        .filter(|p| keep(p))
        .collect()
}

/// herd's breaker holds, as `policy.tightened` says them.
async fn breaker_holds(r: &Rig) -> Vec<Value> {
    payloads(r, "policy.tightened", |p| p["source"] == "breaker").await
}

/// The owner's breaker cards.
async fn breaker_cards(r: &Rig) -> Vec<Value> {
    payloads(r, "notice.raised", |p| p["kind"] == "breaker").await
}

/// The commands of `kind` herd filed, oldest first.
async fn filed(r: &Rig, kind: &str) -> Vec<herd_store::model::Command> {
    r.d()
        .store()
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == kind && c.actor_kind == "herdd")
        .collect()
}

/// The wakes herd filed for `session`, oldest first.
async fn wakes_of(r: &Rig, session: &str) -> Vec<herd_store::model::Command> {
    filed(r, "session.wake")
        .await
        .into_iter()
        .filter(|c| c.session_id.as_deref() == Some(session))
        .collect()
}

/// A few rule passes and forge polls, for anything that should not happen.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1_200)).await;
}

/// The owner clears every hold of `demo/3b`.
async fn clear_3b(r: &mut Rig, id: &str) {
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "lit.clear", "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a24_the_same_ci_failure_twice_hands_a_dark_item_back() {
    let Hub { mut r, hub, worker } = with_hub(LANE).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a24_dark_tasks_01", "kind": "grant.create",
                   "params": {"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    assert_eq!(lane_of_3b(&mut r).await["light"], "dark");

    // The first round fails: the dark light types one nudge.ci.
    let line = "assertion failed: widget.len() == 3";
    hub.answer("aaa1111", "tree0001", Some(("test", line)));
    r.until("the first nudge.ci is typed", T, || async {
        filed(&r, "nudge.ci")
            .await
            .first()
            .is_some_and(|c| c.status.as_str() == "done")
    })
    .await;
    assert!(breaker_holds(&r).await.is_empty());

    // The worker pushes and CI fails the same way: the second round trips the breaker.
    hub.answer("bbb2222", "tree0002", Some(("test", line)));
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    let why = format!(
        "breaker on session.looping: example-org/app#12 failed CI the same way at 2 heads, the \
         last bbb2222 (test: {line})"
    );
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(lane["why"], format!("forced Lit: {why}"), "{lane}");
    let hold = &lane["holds"][0];
    assert_eq!(
        (&hold["source"], &hold["reason"], &hold["by"]["kind"]),
        (&json!("breaker"), &json!(why), &json!("herdd")),
        "{lane}"
    );
    assert!(
        r.kinds()
            .await
            .iter()
            .any(|k| k == "signal.session.looping"),
        "the signal for the supervisor"
    );
    // One card, naming the signal and the evidence; a row of needs_you.
    let cards = breaker_cards(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], "session.looping", "{cards:?}");
    assert!(
        cards[0]["evidence"]
            .as_str()
            .unwrap()
            .contains("failed CI the same way at 2 heads"),
        "{cards:?}"
    );
    assert!(
        cards[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("demo/3b is handed back to you: "),
        "{cards:?}"
    );
    let b = r.rpc("board.get", json!({})).await;
    let rows = b["result"]["sections"]["needs_you"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["why"] == "breaker" && row["item"]["id"] == "demo/3b"),
        "{b}"
    );
    // herd files no nudge.ci for the second round, though its light allowed one.
    settle().await;
    assert_eq!(filed(&r, "nudge.ci").await.len(), 1);
    let looping = r
        .d()
        .store()
        .read({
            let w = worker.clone();
            move |v| v.incidents_of(None, Some(&w))
        })
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == "session.looping")
        .collect::<Vec<_>>();
    assert_eq!(looping.len(), 1, "{looping:?}");
    assert!(
        looping[0].closed_at.is_some(),
        "the hold lasts, not the signal"
    );

    // The owner looks and clears it: dark again, and a different failure gets its nudge.
    clear_3b(&mut r, "c_a24_clear_3b_0001").await;
    assert_eq!(lane_of_3b(&mut r).await["light"], "dark");
    hub.answer(
        "ccc3333",
        "tree0003",
        Some(("test", "error[E0599]: no method named `len`")),
    );
    r.until("a nudge.ci for the new failure", T, || async {
        filed(&r, "nudge.ci").await.len() == 2
    })
    .await;
    settle().await;
    assert_eq!(breaker_holds(&r).await.len(), 1);
    assert_eq!(lane_of_3b(&mut r).await["light"], "dark");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a24_a_head_that_goes_back_to_earlier_files_trips_the_breaker() {
    // Breakers need no lane: without one the item is Lit already, and the hold parks herd.
    let Hub { mut r, hub, .. } = with_hub("").await;
    hub.answer("aaa1111", "tree0001", None);
    settle().await;
    // An amended commit of the same files is no loop.
    hub.answer("abc1111", "tree0001", None);
    settle().await;
    hub.answer("bbb2222", "tree0002", None);
    settle().await;
    assert!(breaker_holds(&r).await.is_empty());
    // Back to the files of the first head.
    hub.answer("ccc3333", "tree0001", None);
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(
        lane["holds"][0]["reason"],
        "breaker on session.looping: example-org/app#12 at ccc3333 holds the same files as an \
         earlier head (tree tree000): the work went back to where it was",
        "{lane}"
    );
    assert_eq!(breaker_cards(&r).await.len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a24_turns_without_progress_trip_the_breaker() {
    // nudge.continue at auto, and a breaker after one turn without a commit, once herd typed.
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"nudge.continue\"", "auto".into())
            .set("policy.toml", "breakers.no_progress", 1i64.into())
    })
    .await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(1_500));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    // The worker's first turn ends without a commit; herd typed nothing yet, so it doesn't
    // trip. herd types one nudge.continue, the turn it starts ends, and it trips.
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    let nudged = filed(&r, "nudge.continue").await;
    assert_eq!(nudged.len(), 1, "{nudged:?}");
    assert_eq!(nudged[0].status.as_str(), "done");
    let cards = breaker_cards(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], "session.no_progress");
    let evidence = cards[0]["evidence"].as_str().unwrap();
    assert!(
        evidence.starts_with("the worker finished 2 turns since ")
            && evidence.ends_with(" with no new commit on its branch, and herd typed into it"),
        "{evidence}"
    );
    assert!(r
        .kinds()
        .await
        .iter()
        .any(|k| k == "signal.session.no_progress"));
    // It rests again without progress: no further nudge while the breaker holds the item.
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    assert_eq!(filed(&r, "nudge.continue").await.len(), 1);
    assert_eq!(breaker_cards(&r).await.len(), 1);
    let s = r.session(&worker).await;
    assert_eq!(s.item_id.as_deref(), Some("demo/3b"));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a24_a_usage_limit_hands_the_item_back_and_withdraws_the_wake() {
    let mut r = Rig::prepared().await;
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let hs = r.session(&worker).await.harness_session_id.unwrap();
    // News for the worker: herd files it a wake, which waits for the owner's click.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a24_message_00001", "kind": "message.post",
                   "params": {"to": worker, "text": "the spec changed"}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a wake waits", T, || async {
        !wakes_of(&r, &worker).await.is_empty()
    })
    .await;
    assert_eq!(wakes_of(&r, &worker).await[0].status.as_str(), "suggested");

    // Claude Code's StopFailure hook: the turn ended on the account's rate limit.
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
    assert!(out.stdout.is_empty(), "{out:?}");
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    let cards = breaker_cards(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], "session.usage_limited");
    assert_eq!(
        cards[0]["evidence"],
        "a usage limit: claude reported rate_limit: API Error: Rate limit reached"
    );
    assert!(r
        .kinds()
        .await
        .iter()
        .any(|k| k == "signal.session.usage_limited"));
    // The card replaces the turn_failed notice; the failed turn is still no finished turn.
    assert!(
        payloads(&r, "notice.raised", |p| p["kind"] == "turn_failed")
            .await
            .is_empty()
    );
    // The wake that waited is withdrawn, and new news files none while the breaker holds.
    let wakes = wakes_of(&r, &worker).await;
    assert_eq!(
        (wakes[0].status.as_str(), wakes[0].reason.as_deref()),
        ("dismissed", Some("breaker")),
        "{wakes:?}"
    );
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a24_message_00002", "kind": "message.post",
                   "params": {"to": worker, "text": "and again"}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    settle().await;
    assert_eq!(wakes_of(&r, &worker).await.len(), 1);
    // The same failure reported again is the same episode: no second card.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&stop),
            &["hook", "claude", "turn-failed"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    settle().await;
    assert_eq!(breaker_cards(&r).await.len(), 1);
    // The owner clears it: the item is no longer held.
    clear_3b(&mut r, "c_a24_clear_3b_0002").await;
    assert!(lane_of_3b(&mut r).await.is_null());
    r.shutdown().await;
}

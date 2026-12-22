//! The breakers that read an item's pull request or its verdicts, in the whole story
//! (profile.md section 3, "`[breakers]`"): while a lane's switch reaches an item, a commit the
//! worker didn't make, a file outside the lane's paths, a base branch whose checks fail, or a
//! second head reviewers ask to fix hands the item back to the owner. herd forces it Lit with
//! its own hold and raises one card naming what tripped; the hold shows in `decide()`'s
//! trace. While no switch reaches the item, nothing trips. The pull request comes from
//! herd-testkit's GitHub twin, through its `gh`.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{format_ms, FactSource};
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// One lane for every task item, with no paths.
const TASKS: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// One lane for the task items that change only the docs.
const DOCS: &str = r#"
[[lane]]
name = "docs"
match = { kind = "task", paths = ["docs/**"] }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

struct Story {
    r: Rig,
    hub: GitHubTwin,
}

/// A started rig with `lane` appended to the approved `policy.toml`, whose forge reads
/// herd-testkit's GitHub twin, and the worker of `demo/3b` on `example-org/app#12`, which is
/// open at `head`, changes `files` and has its checks green.
async fn story(lane: &str, head: &str, files: &[&str]) -> Story {
    let hub = GitHubTwin::start("example-user");
    hub.open_pr("example-org/app", 12, head);
    hub.edit("example-org/app", 12, |p| {
        p.files = files.iter().map(|f| f.to_string()).collect();
        p.report(vec![CheckRun::passed("build")]);
    });
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{lane}")).unwrap();
    r.worktrees = Some(Arc::new(FolderWorktrees {
        root: r.scratch.path().join("worktrees"),
        calls: Mutex::new(Vec::new()),
    }));
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane, _, _, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "repo=example-org/app", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    Story { r, hub }
}

/// A push to #12 of `sha`, made by `by` (a login, a bot's name, or `None` for an address
/// GitHub ties to no account), changing `files`, its checks green.
fn push(hub: &GitHubTwin, sha: &str, by: Option<&str>, files: &[&str]) {
    hub.edit("example-org/app", 12, |p| {
        p.push_by(sha, by);
        p.files = files.iter().map(|f| f.to_string()).collect();
        p.report(vec![CheckRun::passed("build")]);
    });
}

/// The owner switches `lane` dark for two hours.
async fn dark(r: &mut Rig, lane: &str, id: &str) {
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "grant.create",
                   "params": {"origin": "lane", "lane": lane, "light": "dark", "expires_at": until}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
}

/// The snapshot of #12 herd last read.
async fn snapshot(r: &Rig) -> Value {
    r.d()
        .store()
        .read(|v| v.fact(FactSource::Forge, "pr:example-org/app#12"))
        .await
        .unwrap()
        .map(|f| f.snapshot.to_value())
        .unwrap_or(Value::Null)
}

/// Waits until herd has read #12 at `head`.
async fn read_at(r: &Rig, head: &str) {
    r.until(&format!("herd reads #12 at {head}"), T, || async {
        snapshot(r).await["head"] == head
    })
    .await;
}

/// The lane of `demo/3b` as `items.get` gives it.
async fn lane_of_3b(r: &mut Rig) -> Value {
    let got = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    got["result"]["item"]["lane"].clone()
}

/// Waits until `demo/3b` reads `light`.
async fn light_of_3b(r: &mut Rig, light: &str) {
    let end = std::time::Instant::now() + T;
    loop {
        let lane = lane_of_3b(r).await;
        if lane["light"] == light {
            return;
        }
        assert!(
            std::time::Instant::now() < end,
            "demo/3b never read {light}: {lane}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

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

/// A few forge polls and rule passes, for anything that should not happen.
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

/// Checks the one trip of `signal` with reason `why`: `demo/3b` forced Lit with herd's hold,
/// one card naming the signal and the evidence, the signal for the supervisor, and the hold
/// in the trace of a command about the item.
async fn handed_back(r: &mut Rig, signal: &str, why: &str) {
    let lane = lane_of_3b(r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(lane["why"], format!("forced Lit: {why}"), "{lane}");
    let hold = &lane["holds"][0];
    assert_eq!(
        (&hold["source"], &hold["reason"], &hold["by"]["kind"]),
        (&json!("breaker"), &json!(why), &json!("herdd")),
        "{lane}"
    );
    let cards = breaker_cards(r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], signal, "{cards:?}");
    assert!(
        cards[0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("demo/3b is handed back to you: {why}")),
        "{cards:?}"
    );
    assert!(
        r.kinds()
            .await
            .iter()
            .any(|k| *k == format!("signal.{signal}")),
        "the signal for the supervisor"
    );
    let shown = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/3b"}),
        )
        .await;
    let layer = shown["result"]["trace"]
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "lane"))
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(layer["light"], "lit", "{shown}");
    assert_eq!(layer["holds"][0]["reason"], why, "{shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a48_a_commit_the_worker_didnt_make_hands_a_dark_item_back() {
    let Story { mut r, hub } = story(TASKS, "aaa1111", &["src/widget.rs"]).await;
    read_at(&r, "aaa1111").await;
    // While the lane is Lit, someone else's push changes nothing.
    push(&hub, "bbb2222", Some("other-person"), &["src/widget.rs"]);
    read_at(&r, "bbb2222").await;
    settle().await;
    assert!(breaker_holds(&r).await.is_empty());

    dark(&mut r, "tasks", "c_a48_dark_tasks_01").await;
    light_of_3b(&mut r, "dark").await;
    // The worker's own commit, and one GitHub ties to no account, in one push: herd can't
    // tell who made the second, so it doesn't trip, and the PR's facts say so. The commit
    // the other person pushed before isn't this push's.
    hub.edit("example-org/app", 12, |p| {
        p.push_by("ccc3333", Some("example-user"));
        p.push_by("ddd4444", None);
    });
    read_at(&r, "ddd4444").await;
    settle().await;
    assert!(breaker_holds(&r).await.is_empty());
    let snap = snapshot(&r).await;
    assert_eq!(
        snap["commits"].as_array().unwrap().last(),
        Some(&json!({"sha": "ddd4444", "by": null})),
        "{snap}"
    );
    light_of_3b(&mut r, "dark").await;

    // Someone else pushes while the lane is dark: handed back at once.
    push(&hub, "eee5555", Some("other-person"), &["src/widget.rs"]);
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    handed_back(
        &mut r,
        "pr.foreign_commit",
        "breaker on pr.foreign_commit: example-org/app#12 at eee5555 has a commit \
         example-user didn't make: eee5555 by other-person",
    )
    .await;
    // A lane without paths never trips the breaker on files outside them.
    settle().await;
    assert_eq!(breaker_holds(&r).await.len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a48_a_file_outside_the_lanes_paths_hands_a_dark_item_back() {
    let Story { mut r, hub } = story(DOCS, "aaa1111", &["docs/guide.md"]).await;
    dark(&mut r, "docs", "c_a48_dark_docs_01").await;
    light_of_3b(&mut r, "dark").await;
    // More docs: still in the lane.
    push(
        &hub,
        "bbb2222",
        Some("example-user"),
        &["docs/guide.md", "docs/faq.md"],
    );
    read_at(&r, "bbb2222").await;
    settle().await;
    assert!(breaker_holds(&r).await.is_empty());
    light_of_3b(&mut r, "dark").await;

    // A head that changes code: outside the lane, and handed back.
    push(
        &hub,
        "ccc3333",
        Some("example-user"),
        &["docs/guide.md", "src/main.rs", "src/lib.rs"],
    );
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    handed_back(
        &mut r,
        "pr.out_of_scope",
        "breaker on pr.out_of_scope: example-org/app#12 changes src/main.rs and 1 more file \
         at ccc3333, outside the paths of lane docs (docs/**)",
    )
    .await;

    // The owner clears it: the item is in no lane now, and the next head trips nothing.
    clear_3b(&mut r, "c_a48_clear_3b_0001").await;
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(
        (&lane["light"], &lane["why"]),
        (&json!("lit"), &json!("in no lane, so always Lit")),
        "{lane}"
    );
    push(
        &hub,
        "ddd4444",
        Some("example-user"),
        &["docs/guide.md", "src/main.rs"],
    );
    read_at(&r, "ddd4444").await;
    settle().await;
    assert_eq!(breaker_holds(&r).await.len(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a48_a_red_base_hands_a_dark_item_back_once_per_head_of_the_base() {
    let Story { mut r, hub } = story(TASKS, "aaa1111", &["src/widget.rs"]).await;
    hub.edit("example-org/app", 12, |p| {
        p.report_base("ba5e001", vec![CheckRun::passed("test")])
    });
    r.until("herd reads the base green", T, || async {
        snapshot(&r).await["base_checks"]["sha"] == "ba5e001"
    })
    .await;
    // The base goes red while the lane is Lit: nothing trips.
    let failed = || vec![CheckRun::failed("test").titled("3 tests failed")];
    hub.edit("example-org/app", 12, |p| {
        p.report_base("bad0002", failed())
    });
    r.until("herd reads the base red", T, || async {
        snapshot(&r).await["base_checks"]["state"] == "failure"
    })
    .await;
    settle().await;
    assert!(breaker_holds(&r).await.is_empty());

    // The owner switches the lane dark: the next read trips, though nothing on GitHub changed.
    dark(&mut r, "tasks", "c_a48_dark_tasks_02").await;
    r.until("the breaker holds the item", T, || async {
        !breaker_holds(&r).await.is_empty()
    })
    .await;
    handed_back(
        &mut r,
        "pr.base_red",
        "breaker on pr.base_red: main, which example-org/app#12 merges into, fails its checks \
         at bad0002 (test: 3 tests failed)",
    )
    .await;

    // Cleared, the same base head trips nothing again; a new one still red does.
    clear_3b(&mut r, "c_a48_clear_3b_0002").await;
    light_of_3b(&mut r, "dark").await;
    settle().await;
    assert_eq!(breaker_holds(&r).await.len(), 1);
    hub.edit("example-org/app", 12, |p| {
        p.report_base("bad0003", failed())
    });
    r.until("the breaker holds the item again", T, || async {
        breaker_holds(&r).await.len() == 2
    })
    .await;
    light_of_3b(&mut r, "lit").await;
    r.shutdown().await;
}

/// The reviewer `(pane, session)` gives `demo/3b` the verdict `word` for `sha`; returns the
/// command's result.
async fn verdict(r: &Rig, rev: &(String, String), word: &str, sha: &str) -> Value {
    let out = r
        .herd(
            Some(&rev.0),
            Some(&rev.1),
            &["--json", "item", "verdict", "demo/3b", word, "--sha", sha],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    json_of(&out)["command"]["result"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a48_a_second_head_reviewers_ask_to_fix_hands_a_dark_item_back() {
    let Story { mut r, hub } = story(TASKS, "aaa1111aaa", &["src/widget.rs"]).await;
    read_at(&r, "aaa1111aaa").await;
    // A reviewer for the item, started by the owner.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a48_review_01", "kind": "pr_session.start",
                   "params": {"repo": "example-org/app", "pr": 12, "task": "review"}}),
        )
        .await;
    let cid = v["result"]["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{v}"))
        .to_string();
    let c = r
        .wait_status(&cid, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let rev = r.session(c.session_id.as_deref().unwrap()).await;
    assert_eq!(
        (rev.role.as_deref(), rev.item_id.as_deref()),
        (Some("reviewer"), Some("demo/3b"))
    );
    let rev = (rev.pane_id.clone().unwrap(), rev.id.clone());

    // While the lane is Lit, two heads asked to fix trip nothing; the same head twice counts
    // once.
    assert_eq!(
        verdict(&r, &rev, "fix", "aaa1111aaa").await["counted"],
        true
    );
    push(&hub, "bbb2222bbb", Some("example-user"), &["src/widget.rs"]);
    read_at(&r, "bbb2222bbb").await;
    verdict(&r, &rev, "fix", "bbb2222bbb").await;
    verdict(&r, &rev, "fix", "bbb2222bbb").await;
    assert!(breaker_holds(&r).await.is_empty());

    dark(&mut r, "tasks", "c_a48_dark_tasks_03").await;
    light_of_3b(&mut r, "dark").await;
    push(&hub, "ccc3333ccc", Some("example-user"), &["src/widget.rs"]);
    read_at(&r, "ccc3333ccc").await;
    // A fix for an old head doesn't count.
    assert_eq!(
        verdict(&r, &rev, "fix", "bbb2222bbb").await["counted"],
        false
    );
    assert!(breaker_holds(&r).await.is_empty());
    // A merge without its evidence counts as fix: the third head, in a dark lane.
    let res = verdict(&r, &rev, "merge", "ccc3333ccc").await;
    assert_eq!(
        (&res["counted"], &res["verdict"]),
        (&json!(true), &json!("fix"))
    );
    handed_back(
        &mut r,
        "item.fix_rounds",
        "breaker on item.fix_rounds: reviewers asked for fixes at 3 heads of \
         example-org/app#12, the last ccc3333",
    )
    .await;
    r.shutdown().await;
}

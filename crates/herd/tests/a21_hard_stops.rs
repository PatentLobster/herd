//! Hard stops and bands in the whole story (profile.md section 3, "Lanes"): herdd reads the
//! files and labels of an item's pull request from herd-testkit's GitHub twin, through its
//! `gh`. A lane's switch reaches the item while its labels stay inside the lane's band; a
//! label above it drops the item to Lit with herd's own hold, which stays after the label
//! comes back until the owner clears it. A push that touches a hard-stop path drops the item
//! from dark to Lit at the first read of that head, with herd's own hold and a notice; the
//! owner's clear lasts until the next head that still touches one.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::format_ms;
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// One lane for every task item, with a risk band. The example profile ships the hard stops.
const LANE: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
max_risk = 50
"#;

/// `example-org/app#12` on herd-testkit's GitHub twin at `head`, changing `files`, labelled
/// `labels`, its checks green on that head: opened the first time, else changed in one go.
fn answer(hub: &GitHubTwin, head: &str, files: &[&str], labels: &[&str]) {
    if hub.pr("example-org/app", 12).is_none() {
        hub.open_pr("example-org/app", 12, head);
    }
    hub.edit("example-org/app", 12, |p| {
        p.push(head);
        p.files = files.iter().map(|f| f.to_string()).collect();
        p.labels = labels.iter().map(|l| l.to_string()).collect();
        p.report(vec![CheckRun::passed("build")]);
    });
}

/// The lane of `demo/3b` as `items.get` gives it.
async fn lane_of_3b(r: &mut Rig) -> Value {
    let got = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    got["result"]["item"]["lane"].clone()
}

/// Waits until `demo/3b` reads `light`; returns its lane then.
async fn light_of_3b(r: &mut Rig, light: &str) -> Value {
    let end = std::time::Instant::now() + T;
    loop {
        let lane = lane_of_3b(r).await;
        if lane["light"] == light {
            return lane;
        }
        assert!(
            std::time::Instant::now() < end,
            "demo/3b never read {light}: {lane}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The `policy.tightened` events that hold an item for `source`.
async fn holds_of(r: &Rig, source: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened")
        .map(|e| e.payload.to_value())
        .filter(|p| p["source"] == source)
        .collect()
}

/// The `policy.tightened` events that hold an item for a hard stop.
async fn hard_stop_holds(r: &Rig) -> Vec<Value> {
    holds_of(r, "hard_stop").await
}

async fn notices_of(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .collect()
}

async fn hard_stop_notices(r: &Rig) -> Vec<Value> {
    notices_of(r, "hard_stop").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a21_a_push_that_touches_github_drops_a_dark_item_to_lit() {
    let hub = GitHubTwin::start("example-user");
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    assert!(
        text.contains("\".github/**\""),
        "the example ships the hard stops"
    );
    std::fs::write(&pfile, format!("{text}\n{LANE}")).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    // The owner switches the task lane dark; the worker of demo/3b opens its pull request.
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a21_dark_tasks_01", "kind": "grant.create",
                   "params": {"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}}),
        )
        .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, ppane, _worker, _wpane, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "repo=example-org/app", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    answer(&hub, "aaa1111", &["src/widget.rs"], &["risk:20"]);
    light_of_3b(&mut r, "dark").await;

    // A label above the band drops the item to Lit with herd's own hold and a notice. The
    // drop is sticky: back inside the band, the item stays Lit until the owner clears it.
    // Without the hold, the switch reached the item again as soon as the label came down.
    answer(&hub, "aaa1111", &["src/widget.rs"], &["risk:70"]);
    r.until("the band holds the item", T, || async {
        !holds_of(&r, "band").await.is_empty()
    })
    .await;
    let why = "example-org/app#12 is labelled risk:70, above the 50 lane tasks takes";
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(lane["why"], format!("forced Lit: {why}"), "{lane}");
    assert_eq!(
        (&lane["holds"][0]["id"], &lane["holds"][0]["source"]),
        (&json!("band"), &json!("band")),
        "{lane}"
    );
    assert_eq!(holds_of(&r, "band").await[0]["head"], "aaa1111");
    let notices = notices_of(&r, "band").await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0]["text"].as_str().unwrap().contains(why));
    answer(&hub, "aaa1111", &["src/widget.rs"], &["risk:20"]);
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(lane_of_3b(&mut r).await["light"], "lit");
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a21_clear_band_01", "kind": "lit.clear", "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
    light_of_3b(&mut r, "dark").await;
    assert_eq!(holds_of(&r, "band").await.len(), 1);
    assert!(hard_stop_holds(&r).await.is_empty());

    // A push that touches .github/: herd's own hold, at once, naming the file.
    answer(
        &hub,
        "bbb2222",
        &["src/widget.rs", ".github/workflows/ci.yml"],
        &["risk:20"],
    );
    r.until("the hard stop holds the item", T, || async {
        !hard_stop_holds(&r).await.is_empty()
    })
    .await;
    let why =
        "example-org/app#12 changes .github/workflows/ci.yml at bbb2222, a hard stop (.github/**)";
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(lane["why"], format!("forced Lit: {why}"), "{lane}");
    let hold = &lane["holds"][0];
    assert_eq!(
        (
            &hold["id"],
            &hold["source"],
            &hold["reason"],
            &hold["by"]["kind"]
        ),
        (
            &json!("hard_stop"),
            &json!("hard_stop"),
            &json!(why),
            &json!("herdd")
        ),
        "{lane}"
    );
    let held = hard_stop_holds(&r).await;
    assert_eq!(held[0]["head"], "bbb2222", "{held:?}");
    // The level of a nudge about the item is its own again, and the trace says why.
    let shown = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/3b"}),
        )
        .await;
    assert_eq!(shown["result"]["level"], "suggest", "{shown}");
    // One notice tells the owner.
    let notices = hard_stop_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0]["text"].as_str().unwrap().contains(why),
        "{notices:?}"
    );

    // The owner looks and clears it: the same head never holds the item again.
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a21_clear_3b_0001", "kind": "lit.clear", "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
    assert_eq!(lane_of_3b(&mut r).await["light"], "dark");
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(lane_of_3b(&mut r).await["light"], "dark");
    assert_eq!(hard_stop_holds(&r).await.len(), 1);

    // The next push still changes the file (a PR's files are everything it changes): held
    // again, for the new head.
    answer(
        &hub,
        "ccc3333",
        &["src/widget.rs", ".github/workflows/ci.yml"],
        &["risk:20"],
    );
    r.until("the new head holds the item again", T, || async {
        hard_stop_holds(&r).await.len() == 2
    })
    .await;
    assert_eq!(lane_of_3b(&mut r).await["light"], "lit");
    assert_eq!(hard_stop_holds(&r).await[1]["head"], "ccc3333");
    assert_eq!(hard_stop_notices(&r).await.len(), 2);
    r.shutdown().await;
}

//! Review backpressure in the whole story (profile.md section 3, "`[backpressure]`"): while as
//! many pull requests and items wait for the owner as `[backpressure]` sets, a start of new
//! work in a dim or dark lane waits for the owner as a suggestion, and a start in a Lit lane
//! goes on. It lifts by itself when the queue drains, and the board shows the queue. A new or
//! lower number holds at once; a higher one, or taking the table out, waits for the owner.
//!
//! The pull requests come from a fake GitHub (synthetic answers in GitHub's shape, no
//! network). The queue is the plan `review`, which the owner imports with items that wait.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use herd_forge::{ForgeError, GitHub};
use herd_protocol::{format_ms, FactSource};
use herd_store::model::{Command, CommandFilter};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const HOUR: i64 = 3_600_000;

/// Three lanes by repository. A dim or dark light lets herd start an item of the lane by
/// itself when a merge it watched made the item ready.
const LANES: &str = r#"
[[lane]]
name = "quiet"
match = { repo = "example-org/quiet" }
dim = { "dispatch.next" = "auto" }
max_hours = 8

[[lane]]
name = "night"
match = { repo = "example-org/night" }
dark = { "dispatch.next" = "auto" }
max_hours = 8

[[lane]]
name = "day"
match = { repo = "example-org/day" }
dark = { "dispatch.next" = "auto" }
max_hours = 8
"#;

/// GitHub as the fake answers it: the pull requests of `example-org/app` it knows, by number.
#[derive(Default)]
struct FakeHub {
    prs: Mutex<BTreeMap<i64, Value>>,
}

impl GitHub for FakeHub {
    fn graphql(&self, _host: &str, _account: &str, body: &Value) -> Result<Value, ForgeError> {
        let prs = self.prs.lock().unwrap();
        let mut data = json!({"search": {"nodes": []}});
        for i in 0.. {
            let Some(n) = body["variables"][format!("n{i}")].as_i64() else {
                break;
            };
            if let Some(node) = prs.get(&n) {
                data[format!("p{i}")] = json!({ "pullRequest": node });
            }
        }
        Ok(json!({ "data": data }))
    }
}

/// How the fake has a pull request.
#[derive(Clone, Copy)]
enum Pr {
    Open,
    Approved,
    Merged,
}

impl FakeHub {
    /// `example-org/app#n`, with CI passed and no conflict.
    fn set(&self, n: i64, pr: Pr) {
        let head = format!("aaa{n:04}");
        let mut node = json!({
            "number": n, "title": format!("Change {n}"), "state": "OPEN", "isDraft": false,
            "createdAt": "2026-12-20T09:00:00Z", "updatedAt": "2026-12-20T09:30:00Z",
            "headRefName": format!("example-user/change-{n}"), "headRefOid": head,
            "baseRefName": "main", "additions": 10, "deletions": 2,
            "author": {"login": "example-user"},
            "repository": {"nameWithOwner": "example-org/app", "visibility": "PRIVATE"},
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null,
            "mergeCommit": null,
            "commits": {"nodes": [{"commit": {"oid": head,
                "statusCheckRollup": {"state": "SUCCESS", "contexts": {"nodes": []}}}}]},
            "reviewThreads": {"nodes": []}
        });
        match pr {
            Pr::Open => {}
            Pr::Approved => node["reviewDecision"] = json!("APPROVED"),
            Pr::Merged => {
                node["state"] = json!("MERGED");
                node["reviewDecision"] = json!("APPROVED");
                node["mergeCommit"] = json!({"oid": format!("mmm{n:04}")});
            }
        }
        self.prs.lock().unwrap().insert(n, node);
    }
}

/// A started rig with the forge on, `[backpressure] waiting = 2`, the three lanes and the
/// plan `demo`. The owner has turned `quiet` dim and `night` dark; `day` stays Lit. With
/// `dispatch`, the policy has `[dispatch]` too, so herd files `dispatch.next` by itself.
async fn rig(hub: &Arc<FakeHub>, dispatch: bool) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        let b = b.set("policy.toml", "backpressure.waiting", 2i64.into());
        if dispatch {
            b.set("policy.toml", "dispatch.max_workers", 8i64.into())
        } else {
            b
        }
    })
    .await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANES}")).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(hub.clone() as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let lights = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a30_lights_000001", "kind": "lane.switch",
                   "params": {"lights": {"quiet": "dim", "night": "dark"}, "expires_at": until}}),
        )
        .await;
    assert_eq!(lights["result"]["command"]["status"], "done", "{lights}");
    r
}

/// `herd item add demo KEY --repo REPO` from `pane` (a shell when none): a task item that is
/// in the repository's lane from the start.
async fn add(r: &Rig, ctx: Option<(&str, &str)>, key: &str, repo: &str, more: &[&str]) {
    let mut args = vec![
        "item",
        "add",
        "demo",
        key,
        "--title",
        "Some work",
        "--kind",
        "task",
        "--repo",
        repo,
    ];
    args.extend_from_slice(more);
    let (pane, session) = match ctx {
        Some((p, s)) => (Some(p), Some(s)),
        None => (None, None),
    };
    let out = r.herd(pane, session, &args).await;
    assert_eq!(out.code, 0, "item add {key}: {out:?}");
}

/// The owner imports the plan `review` with `items`, each on a pull request of
/// `example-org/app`.
async fn import_review(r: &mut Rig, items: Value) {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a30_review_000001", "kind": "plan.import",
                   "params": {"plan": {"id": "review", "title": "Review", "source_kind": "none"},
                              "items": items}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
}

/// One item of the plan `review` as the import takes it.
fn review(key: &str, state: &str, pr: i64) -> Value {
    json!({"key": key, "title": format!("Review {key}"), "state": state,
           "repo": "example-org/app", "pr_number": pr})
}

/// Waits until herd has read `example-org/app#n`.
async fn read(r: &Rig, n: i64) {
    let name = format!("pr:example-org/app#{n}");
    r.until(&format!("herd has read #{n}"), T, || {
        let name = name.clone();
        async move {
            r.d()
                .store()
                .read(move |v| v.fact(FactSource::Forge, &name))
                .await
                .is_ok_and(|f| f.is_some())
        }
    })
    .await;
}

/// The board's `backpressure` once `done` says it is what the test waits for.
async fn board_until(r: &mut Rig, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + T;
    loop {
        let b = r.rpc("board.get", json!({})).await;
        let bp = b["result"]["backpressure"].clone();
        if done(&bp) {
            return bp;
        }
        assert!(Instant::now() < deadline, "{what}: {b}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The level a planner's `session.start` of `item` gets now, and the `cap` line backpressure
/// put in its trace (null when none).
async fn start_level(r: &mut Rig, item: &str) -> (String, Value) {
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "session.start", "item": item}),
        )
        .await;
    let level = s["result"]["level"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (level, backpressure_cap(&s["result"]["trace"]))
}

fn backpressure_cap(trace: &Value) -> Value {
    trace
        .as_array()
        .and_then(|t| {
            t.iter()
                .find(|l| l["layer"] == "cap" && l.get("backpressure").is_some())
        })
        .cloned()
        .unwrap_or(Value::Null)
}

/// What the cap line says for an item of `lane` while `n` wait and the number is 2.
fn why(n: u32, lane: &str, light: &str) -> String {
    format!(
        "backpressure: {n} wait for you, at least the 2 [backpressure] sets, so a start in \
         lane {lane} ({light}) waits for you until fewer do"
    )
}

/// The planner's `herd spawn ITEM`: its exit code and command.
async fn spawn(r: &Rig, planner: &str, pane: &str, item: &str) -> (i32, Value) {
    let out = r
        .herd(Some(pane), Some(planner), &["--json", "spawn", item])
        .await;
    (out.code, json_of(&out)["command"].clone())
}

/// Waits for a start herd may run by itself to have run.
async fn ran(r: &Rig, (code, c): (i32, Value)) {
    assert!(code == 0 || code == 8, "{code}: {c}");
    assert_ne!(c["status"], "suggested", "{c}");
    let id = c["id"].as_str().unwrap();
    let done = r.wait_status(id, &["done", "failed", "unknown"], T).await;
    assert_eq!(
        (done.status.as_str(), done.level.as_deref()),
        ("done", Some("auto")),
        "{done:?}"
    );
}

/// The `dispatch.next` commands of one item, oldest first.
async fn dispatches(r: &Rig, item: &str) -> Vec<Command> {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| {
            v.commands(&CommandFilter {
                item: Some(item),
                kind: Some(herd_protocol::CommandKind::DispatchNext),
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap()
}

async fn item_state(r: &Rig, item: &str) -> String {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| v.item(&item))
        .await
        .unwrap()
        .unwrap()
        .state
        .as_str()
        .to_string()
}

async fn pending(r: &mut Rig) -> Vec<Value> {
    let show = r.rpc("policy.show", json!({})).await;
    show["result"]["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The queue entry of an item.
fn entry(item: &str, pr: i64, why: &str) -> Value {
    json!({"item": item, "pr": format!("example-org/app#{pr}"), "why": why})
}

/// Under the number nothing changes. At it, a planner's start in the dim and the dark lane
/// waits for the owner while the one in the Lit lane runs, and the board shows the queue, a
/// pull request two items record counted once. When the pull requests merge, the queue drains
/// and starts in the dim lane run again with nobody approving anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a30_at_the_number_starts_in_dim_and_dark_lanes_wait_until_the_queue_drains() {
    let hub = Arc::new(FakeHub::default());
    hub.set(21, Pr::Open);
    hub.set(22, Pr::Open);
    let mut r = rig(&hub, false).await;
    let (planner, pane) = r.planner().await;
    let ctx = Some((pane.as_str(), planner.as_str()));
    add(&r, ctx, "q", "example-org/quiet", &[]).await;
    add(&r, ctx, "n", "example-org/night", &[]).await;
    add(&r, ctx, "d", "example-org/day", &[]).await;
    // `r1` is ready on #21 and `r2` is a draft on the same pull request; `r3` is a draft on
    // #22, which nobody has approved yet.
    import_review(
        &mut r,
        json!([
            review("r1", "ready", 21),
            review("r2", "draft", 21),
            review("r3", "draft", 22)
        ]),
    )
    .await;
    read(&r, 22).await;
    // Under the number: one pull request waits, and every start runs as before.
    let bp = board_until(&mut r, "the queue", |bp| bp.is_object()).await;
    assert_eq!(
        bp,
        json!({"waiting": 2, "on": false, "queue": [entry("review/r1", 21, "ready")]})
    );
    for item in ["demo/q", "demo/n", "demo/d"] {
        assert_eq!(
            start_level(&mut r, item).await,
            ("auto".to_string(), Value::Null),
            "{item}"
        );
    }
    // #22 is approved with green checks: two wait, the number.
    hub.set(22, Pr::Approved);
    let bp = board_until(&mut r, "backpressure on", |bp| bp["on"] == true).await;
    assert_eq!(
        bp["queue"],
        json!([
            entry("review/r1", 21, "ready"),
            entry("review/r3", 22, "approved")
        ])
    );
    for (item, lane, light) in [("demo/q", "quiet", "dim"), ("demo/n", "night", "dark")] {
        let (level, cap) = start_level(&mut r, item).await;
        assert_eq!(level, "suggest", "{item}");
        assert_eq!(
            cap,
            json!({"layer": "cap", "level": "suggest", "waiting": 2, "backpressure": 2,
                   "why": why(2, lane, light)}),
            "{item}"
        );
    }
    assert_eq!(
        start_level(&mut r, "demo/d").await,
        ("auto".to_string(), Value::Null)
    );
    // The planner's start in the dark lane waits as a suggestion; the one in the Lit lane runs.
    let (code, held) = spawn(&r, &planner, &pane, "demo/n").await;
    assert_eq!(code, 8, "{held}");
    assert_eq!(
        (&held["status"], &held["level"]),
        (&json!("suggested"), &json!("suggest")),
        "{held}"
    );
    ran(&r, spawn(&r, &planner, &pane, "demo/d").await).await;
    // Both pull requests merge. The queue drains, and backpressure lifts on its own.
    hub.set(21, Pr::Merged);
    hub.set(22, Pr::Merged);
    let bp = board_until(&mut r, "the queue drains", |bp| {
        bp["queue"].as_array().is_some_and(|q| q.is_empty())
    })
    .await;
    assert_eq!(bp, json!({"waiting": 2, "on": false, "queue": []}));
    for item in ["review/r1", "review/r2", "review/r3"] {
        assert_eq!(item_state(&r, item).await, "done", "{item}");
    }
    assert_eq!(
        start_level(&mut r, "demo/n").await,
        ("auto".to_string(), Value::Null)
    );
    ran(&r, spawn(&r, &planner, &pane, "demo/q").await).await;
    // The suggestion filed while the queue was full still waits for the owner.
    let id = held["id"].as_str().unwrap();
    assert_eq!(r.command(id).await.status.as_str(), "suggested");
    r.shutdown().await;
}

/// A merge herd watched makes an item of the dark lane ready. Under the number herd would
/// start it by itself; at the number its `dispatch.next` waits as a card instead. When a pull
/// request of the queue merges, herd takes the card back and starts the worker with no click.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a30_a_start_herd_would_make_itself_waits_and_runs_when_the_queue_drains() {
    let hub = Arc::new(FakeHub::default());
    hub.set(12, Pr::Open);
    let mut r = rig(&hub, true).await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "register: {out:?}");
    for args in [
        vec![
            "item",
            "add",
            "demo",
            "a",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/a", "pr=12"],
    ] {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    // Only a merge herd saw happen leads to a start herd makes itself.
    read(&r, 12).await;
    add(&r, None, "b", "example-org/night", &["--depends-on", "a"]).await;
    import_review(
        &mut r,
        json!([review("r1", "ready", 21), review("r2", "ready", 22)]),
    )
    .await;
    board_until(&mut r, "backpressure on", |bp| bp["on"] == true).await;
    hub.set(12, Pr::Merged);
    r.until("a card for b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    tokio::time::sleep(r.timings.rules_tick * 5).await;
    let card = dispatches(&r, "demo/b").await;
    assert_eq!(card.len(), 1, "{card:?}");
    assert_eq!(
        (card[0].status.as_str(), card[0].level.as_deref()),
        ("suggested", Some("suggest")),
        "{:?}",
        card[0]
    );
    let trace = card[0].trace.as_ref().expect("a trace").to_value();
    assert_eq!(backpressure_cap(&trace)["why"], why(2, "night", "dark"));
    assert!(r.requests("agent.start").is_empty());
    // r1's pull request merges: one waits, under the number.
    hub.set(21, Pr::Merged);
    r.until("a worker for b", T, || async {
        item_state(&r, "demo/b").await == "running"
    })
    .await;
    let b = dispatches(&r, "demo/b").await;
    assert_eq!(b.len(), 2, "{b:?}");
    assert_eq!(
        (b[0].status.as_str(), b[0].reason.as_deref()),
        ("dismissed", Some("superseded")),
        "{:?}",
        b[0]
    );
    let done = r
        .wait_status(&b[1].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (done.status.as_str(), done.level.as_deref()),
        ("done", Some("auto")),
        "{done:?}"
    );
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// A lower number holds at once. A higher one waits for the owner's approval and the lower
/// one holds until then; taking the table out waits the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a30_a_lower_number_holds_at_once_and_a_higher_one_waits() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, false).await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "register: {out:?}");
    add(&r, None, "n", "example-org/night", &[]).await;
    import_review(&mut r, json!([review("r1", "ready", 21)])).await;
    assert_eq!(start_level(&mut r, "demo/n").await.0, "auto");
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let with = |n: &str| {
        let t = text.replace(
            "[backpressure]\nwaiting = 2",
            &format!("[backpressure]\n{n}"),
        );
        assert_ne!(t, text, "{text}");
        t
    };
    // One is lower: it holds at once, with nothing to approve.
    std::fs::write(&pfile, with("waiting = 1")).unwrap();
    board_until(&mut r, "the lower number", |bp| bp["waiting"] == 1).await;
    assert!(pending(&mut r).await.is_empty());
    let (level, cap) = start_level(&mut r, "demo/n").await;
    assert_eq!(level, "suggest");
    assert_eq!(cap["backpressure"], 1, "{cap}");
    // Three is higher: it waits for the owner, and one holds until then.
    std::fs::write(&pfile, with("waiting = 3")).unwrap();
    let deadline = Instant::now() + T;
    while pending(&mut r).await.is_empty() {
        assert!(Instant::now() < deadline, "the higher number does not wait");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["backpressure"]["waiting"], 1, "{b}");
    assert_eq!(start_level(&mut r, "demo/n").await.0, "suggest");
    r.ack_all().await;
    board_until(&mut r, "the approved number", |bp| bp["waiting"] == 3).await;
    assert_eq!(start_level(&mut r, "demo/n").await.0, "auto");
    // Taking the table out waits too.
    let without = text.replace("[backpressure]\nwaiting = 2\n", "");
    assert_ne!(without, text, "{text}");
    std::fs::write(&pfile, without).unwrap();
    let deadline = Instant::now() + T;
    while pending(&mut r).await.is_empty() {
        assert!(
            Instant::now() < deadline,
            "taking the table out does not wait"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["backpressure"]["waiting"], 3, "{b}");
    r.ack_all().await;
    board_until(&mut r, "no backpressure", |bp| bp.is_null()).await;
    r.shutdown().await;
}

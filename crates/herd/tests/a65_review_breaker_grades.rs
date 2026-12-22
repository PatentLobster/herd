//! An automatic reviewer, the fix-rounds breaker and the lane's grades in one story
//! (profile.md section 3, "`[reviews]`", "`[breakers]`" and "`[grades]`"). In a dark lane,
//! herd starts a reviewer at each ready head; the reviewers ask for fixes at two heads, so
//! `item.fix_rounds` trips and holds the item Lit, and herd starts no more reviewers for it.
//! When the pull request is merged, the item is a run of its lane: graded as not passed, since
//! its first counted verdict was `fix`, which takes the lane below the bar, and herd ends the
//! lane's switch. The forge is herd-testkit's GitHub twin, through its `gh`; `wt` is a
//! stand-in that makes a folder per branch.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{format_ms, CommandKind};
use herd_store::model::{Command, CommandFilter, Session};
use herd_testkit::{CheckRun, GitHubTwin};
use herdr_client::fake::FakeHerdr;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const HOUR: i64 = 3_600_000;

const A: &str = "aaa1111000000000000000000000000000000001";
const B: &str = "bbb2222000000000000000000000000000000002";
const C: &str = "ccc3333000000000000000000000000000000003";

const REPO: &str = "example-org/app";

/// A bar of one run, and a lane for the repository that the owner switches dark.
const LANE: &str = r#"
[grades]
runs = 1
pass = 60
audit = 0

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

struct Story {
    r: Rig,
    hub: GitHubTwin,
    worker: Session,
}

/// `[reviews]` on with `review.start` at `auto`, the example's `fix_rounds = 2`, the lane and
/// the bar; item `demo/6` on example-org/app#12, open at A with its checks green, and a
/// worker on the PR that reported.
async fn story() -> Story {
    let hub = GitHubTwin::start("example-user");
    hub.open_pr(REPO, 12, A);
    hub.edit(REPO, 12, |p| {
        p.title = "Add the widget".into();
        p.branch = "example-user/acme-12-widget".into();
        p.report(vec![CheckRun::passed("build")]);
    });
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"review.start\"", "auto".into())
            .set("policy.toml", "reviews.rounds", 3i64.into())
            .set("policy.toml", "breakers.fix_rounds", 2i64.into())
    })
    .await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANE}")).unwrap();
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
    let (planner, ppane) = r.planner().await;
    for args in [
        vec![
            "item", "add", "demo", "6", "--title", "Widget", "--kind", "pr", "--repo", REPO,
        ],
        vec!["item", "set", "demo/6", "pr=12"],
    ] {
        let out = r.herd(Some(&ppane), Some(&planner), &args).await;
        assert_eq!(out.code, 0, "{out:?}");
    }
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a65_worker_0001", "kind": "pr_session.start",
                   "params": {"repo": REPO, "pr": 12, "task": "ci"}}),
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
    let worker = r.session(c.session_id.as_deref().unwrap()).await;
    let out = r
        .herd_in(
            worker.pane_id.as_deref(),
            Some(&worker.id),
            Some(b"## Widget\nThe widget is on the home page.\n"),
            &["report"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    Story { r, hub, worker }
}

/// The worker's `herd milestone ready`, once herd reads the PR at `head` with green checks.
async fn ready(r: &Rig, worker: &Session, head: &str) {
    r.until("herd reads the head with green checks", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .unwrap()
            .is_some_and(|f| {
                let s = f.snapshot.to_value();
                f.head == head && s["checks"]["state"] == "success" && s["checks"]["sha"] == head
            })
    })
    .await;
    let out = r
        .herd(
            worker.pane_id.as_deref(),
            Some(&worker.id),
            &["--json", "milestone", "ready"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        json_of(&out)["command"]["result"],
        json!({"gate": {"head": head}}),
        "{out:?}"
    );
}

/// The worker pushes `head` (as the forge account, so no foreign commit) with green checks.
fn push(hub: &GitHubTwin, head: &str) {
    hub.edit(REPO, 12, |p| {
        p.push_by(head, Some("example-user"));
        p.report(vec![CheckRun::passed("build")]);
    });
}

/// The `review.start` commands of `demo/6`, oldest first.
async fn starts(r: &Rig) -> Vec<Command> {
    let mut c = r
        .d()
        .store()
        .read(|v| {
            v.commands(&CommandFilter {
                item: Some("demo/6".into()),
                kind: Some(CommandKind::ReviewStart),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    c.sort_by_key(|c| c.created_at);
    c
}

/// Waits for the `n`th `review.start` (from 1) that herd filed by itself to start its
/// reviewer, and for the reviewer to rest.
async fn reviewer(r: &Rig, n: usize) -> Session {
    r.until("herd files review.start", T, || async {
        starts(r).await.len() >= n
    })
    .await;
    let c = starts(r).await[n - 1].clone();
    assert_eq!(
        (c.actor_kind.as_str(), c.level.as_deref()),
        ("herdd", Some("auto")),
        "{c:?}"
    );
    let c = r
        .wait_status(
            &c.id,
            &["done", "failed", "unknown", "refused", "dismissed"],
            T,
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("the reviewer resting", T, || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let s = r.session(&sid).await;
    assert_eq!(s.role.as_deref(), Some("reviewer"));
    s
}

/// The reviewer's counted `fix` for `head`.
async fn fix(r: &Rig, rev: &Session, head: &str) {
    let out = r
        .herd(
            rev.pane_id.as_deref(),
            Some(&rev.id),
            &[
                "--json",
                "item",
                "verdict",
                "demo/6",
                "fix",
                "--sha",
                head,
                "-m",
                "The widget is missing.",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        json_of(&out)["command"]["result"]["counted"],
        true,
        "{out:?}"
    );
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

/// The lane `app` as `policy.show` has it, once `f` holds.
async fn app_until(r: &mut Rig, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + T;
    loop {
        let shown = r.rpc("policy.show", json!({})).await;
        let l = shown["result"]["lanes"]
            .as_array()
            .and_then(|l| l.iter().find(|l| l["name"] == "app"))
            .cloned()
            .unwrap_or_else(|| panic!("no lane app: {shown}"));
        if f(&l) {
            return l;
        }
        assert!(Instant::now() < deadline, "{what}: {l}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `demo/6`'s lane as `items.get` gives it.
async fn lane_of_6(r: &mut Rig) -> Value {
    r.rpc("items.get", json!({"item": "demo/6"})).await["result"]["item"]["lane"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a65_reviewers_fixes_trip_the_breaker_and_the_run_takes_the_lane_below_the_bar() {
    let Story { mut r, hub, worker } = story().await;
    // The owner sets the lane dark for two hours.
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a65_dark_000001", "kind": "lane.switch",
                   "params": {"lights": {"app": "dark"}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let switch = v["result"]["command"]["result"]["lights"][0]["grant"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(lane_of_6(&mut r).await["light"], "dark");
    let app = app_until(&mut r, "app has no runs yet", |l| {
        l["grade"]["standing"] == "few"
    })
    .await;
    assert_eq!(app["grade"]["runs"], 0, "{app}");

    // Head A is ready: herd starts the first reviewer, who asks for a fix.
    ready(&r, &worker, A).await;
    let rev1 = reviewer(&r, 1).await;
    fix(&r, &rev1, A).await;
    assert!(payloads(&r, "notice.raised", |p| p["kind"] == "breaker")
        .await
        .is_empty());

    // Head B is ready: herd starts the second reviewer, who asks for a fix too. Two heads
    // asked to fix in a dark lane: the breaker hands the item back.
    push(&hub, B);
    ready(&r, &worker, B).await;
    let rev2 = reviewer(&r, 2).await;
    assert_ne!(rev2.id, rev1.id);
    fix(&r, &rev2, B).await;
    let why = "breaker on item.fix_rounds: reviewers asked for fixes at 2 heads of \
               example-org/app#12, the last bbb2222";
    r.until("the breaker's card", T, || async {
        !payloads(&r, "notice.raised", |p| p["kind"] == "breaker")
            .await
            .is_empty()
    })
    .await;
    let cards = payloads(&r, "notice.raised", |p| p["kind"] == "breaker").await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], "item.fix_rounds", "{cards:?}");
    let holds = payloads(&r, "policy.tightened", |p| p["source"] == "breaker").await;
    assert_eq!(holds.len(), 1, "{holds:?}");
    assert_eq!(holds[0]["reason"], why, "{holds:?}");
    let lane = lane_of_6(&mut r).await;
    assert_eq!(lane["light"], "lit", "{lane}");
    assert_eq!(lane["holds"][0]["source"], "breaker", "{lane}");
    // The lane stays dark for its other items until the grades say otherwise.
    let app = app_until(&mut r, "the lane dark", |l| l["light"] == "dark").await;
    assert_eq!(app["grant"], switch.as_str(), "{app}");

    // Held, the item gets no third reviewer, even at a new ready head.
    push(&hub, C);
    ready(&r, &worker, C).await;
    tokio::time::sleep(r.timings.rules_tick * 6).await;
    assert_eq!(starts(&r).await.len(), 2);

    // GitHub merges the PR: the item is done, a run of lane app. Its first counted verdict
    // was a reviewer's fix, so it didn't pass, and one run is all the bar asks: the lane is
    // below it, and herd ends its switch with one notice.
    hub.edit(REPO, 12, |p| {
        p.state = "MERGED".into();
        p.merge_commit = Some("f000000000000000000000000000000000000001".into());
    });
    let app = app_until(&mut r, "app graded below the bar", |l| {
        l["grade"]["standing"] == "below"
    })
    .await;
    let g = &app["grade"];
    assert_eq!(
        (
            &g["runs"],
            &g["passed"],
            &g["false_positives"],
            &g["overrides"]
        ),
        (&json!(1), &json!(0), &json!(0), &json!(0)),
        "{app}"
    );
    let app = app_until(&mut r, "app set Lit", |l| l["light"] == "lit").await;
    assert!(app["grant"].is_null(), "{app}");
    let ended = payloads(&r, "grant.ended", |p| p["why"] == "demoted").await;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["grant"], switch.as_str(), "{ended:?}");
    let grades = payloads(&r, "notice.raised", |p| p["kind"] == "grades").await;
    assert_eq!(grades.len(), 1, "{grades:?}");
    assert_eq!(grades[0]["lane"], "app", "{grades:?}");
    assert_eq!(grades[0]["standing"], "below", "{grades:?}");
    r.shutdown().await;
}

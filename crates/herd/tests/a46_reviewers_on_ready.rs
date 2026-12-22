//! herd starts a reviewer when a pull request is ready (profile.md section 3, "`[reviews]`").
//! The forge is herd-testkit's GitHub twin, through its `gh`; `wt` is a stand-in that makes a
//! folder per branch under the worktrees root.
//!
//! - With `[reviews]` in the approved `policy.toml`, the worker's `herd milestone ready` on a
//!   head files one `review.start` for that head, and it starts a reviewer as
//!   `herd pr-session --task review` does. herd files none again for the same head.
//! - A `fix` verdict reaches the worker as news. After a push and a ready gate on the new head
//!   herd starts the second round, while the first reviewer rests in its pane.
//! - Past `[reviews] rounds` herd files none and raises one notice for the head.
//! - Without the table herd files none. Once the owner approves it, `review.start` is a card at
//!   the example's level, `suggest`. A card whose head moved is withdrawn, and one the owner
//!   dismissed doesn't come back for its head.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::CommandKind;
use herd_store::model::{Command, CommandFilter, Event, Session};
use herd_testkit::{CheckRun, GitHubTwin, ProfileBuilder};
use herdr_client::fake::FakeHerdr;
use serde_json::json;

const T: Duration = Duration::from_secs(20);

const A: &str = "aaa1111000000000000000000000000000000001";
const B: &str = "bbb2222000000000000000000000000000000002";
const C: &str = "ccc3333000000000000000000000000000000003";

const REPO: &str = "example-org/app";

/// GitHub as herd-testkit's twin has it: example-org/app#12, open, its `build` check green
/// on A.
fn hub() -> GitHubTwin {
    let hub = GitHubTwin::start("example-user");
    hub.open_pr(REPO, 12, A);
    hub.edit(REPO, 12, |p| {
        p.title = "Add the widget".into();
        p.branch = "example-user/acme-12-widget".into();
        p.report(vec![CheckRun::passed("build")]);
    });
    hub
}

struct Story {
    r: Rig,
    hub: GitHubTwin,
    worker: Session,
}

/// A planner, item `demo/6` on PR #12, and a worker on the PR that reported.
async fn story(edit: impl FnOnce(ProfileBuilder) -> ProfileBuilder) -> Story {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, move |b| {
        edit(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    let hub = hub();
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
            json!({"id": "c_a46_worker_0001", "kind": "pr_session.start",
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

/// The worker pushes `head` and GitHub reports its checks green.
fn push(hub: &GitHubTwin, head: &str) {
    hub.push(REPO, 12, head);
    hub.report(REPO, 12, vec![CheckRun::passed("build")]);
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

/// The notices of kind `review`.
async fn review_notices(r: &Rig) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised" && e.payload.to_value()["kind"] == "review")
        .collect()
}

/// Waits for the `n`th `review.start` (from 1) to finish, and for its reviewer to rest.
async fn reviewer(r: &Rig, n: usize) -> (Command, Session) {
    r.until("herd files review.start", T, || async {
        starts(r).await.len() >= n
    })
    .await;
    let id = starts(r).await[n - 1].id.clone();
    let c = r
        .wait_status(
            &id,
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
    (c, r.session(&sid).await)
}

/// The reviewer's `fix` verdict for `head`.
async fn fix(r: &Rig, rev: &Session, head: &str, why: &str) {
    let out = r
        .herd(
            rev.pane_id.as_deref(),
            Some(&rev.id),
            &[
                "--json", "item", "verdict", "demo/6", "fix", "--sha", head, "-m", why,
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

/// Five passes of herdd's rules.
async fn ticks(r: &Rig) {
    tokio::time::sleep(r.timings.rules_tick * 5).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a46_herd_starts_one_reviewer_per_ready_head_up_to_the_rounds() {
    let Story { mut r, hub, worker } = story(|b| {
        b.set("policy.toml", "levels.\"review.start\"", "auto".into())
            .set("policy.toml", "reviews.rounds", 2i64.into())
    })
    .await;
    assert!(starts(&r).await.is_empty(), "nothing before the ready gate");

    // Round 1: the ready gate passes A, and herd starts a reviewer for A by itself, as
    // `herd pr-session --task review` does.
    ready(&r, &worker, A).await;
    let (c1, rev1) = reviewer(&r, 1).await;
    assert_eq!(
        (c1.actor_kind.as_str(), c1.level.as_deref()),
        ("herdd", Some("auto")),
        "{c1:?}"
    );
    assert_eq!(c1.params.to_value(), json!({"item": "demo/6", "sha": A}));
    assert_eq!(
        (rev1.role.as_deref(), rev1.item_id.as_deref()),
        (Some("reviewer"), Some("demo/6"))
    );
    let prompt = c1.rendered.clone().expect("the first prompt");
    assert!(
        prompt.contains(&format!(
            "Review example-org/app#12 for item demo/6 at commit {A}"
        )),
        "{prompt}"
    );
    // Another look at the same head files nothing.
    ticks(&r).await;
    assert_eq!(starts(&r).await.len(), 1);

    // The reviewer asks for a fix: the item goes back to draft and the worker hears it.
    fix(&r, &rev1, A, "The widget is missing on the home page.").await;
    let inbox = r
        .herd(
            worker.pane_id.as_deref(),
            Some(&worker.id),
            &["events", "--jsonl"],
        )
        .await;
    assert!(
        inbox
            .stdout
            .contains("The widget is missing on the home page."),
        "{inbox:?}"
    );
    ticks(&r).await;
    assert_eq!(starts(&r).await.len(), 1);

    // Round 2: the worker pushes B and the gate passes it. herd starts a second reviewer;
    // the first one rests in its pane and holds nothing back.
    push(&hub, B);
    ready(&r, &worker, B).await;
    let (c2, rev2) = reviewer(&r, 2).await;
    assert_eq!(c2.params.to_value()["sha"], B);
    assert_ne!(rev2.id, rev1.id);
    assert_eq!(rev2.role.as_deref(), Some("reviewer"));
    assert!(r.session(&rev1.id).await.status.is_resting());
    fix(&r, &rev2, B, "The widget check still fails.").await;

    // Round 3 would be past `rounds = 2`: herd files nothing and raises one notice.
    push(&hub, C);
    ready(&r, &worker, C).await;
    r.until("the notice past the rounds", T, || async {
        !review_notices(&r).await.is_empty()
    })
    .await;
    ticks(&r).await;
    assert_eq!(starts(&r).await.len(), 2);
    let notices = review_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    let text = notices[0].payload.to_value()["text"].clone();
    assert_eq!(
        text,
        "item demo/6 has had 2 review rounds, as many as [reviews] rounds allows, so herd \
         starts no reviewer for ccc3333. Review it yourself, or start one (Start a reviewer on \
         the board, or herd pr-session example-org/app 12)",
        "{text}"
    );
    assert_eq!(notices[0].item_id.as_deref(), Some("demo/6"));
    // The notice names the head, so the board offers to start a reviewer for it.
    let p = notices[0].payload.to_value();
    assert_eq!(
        (p["sha"].as_str(), p["capped"].as_bool()),
        (Some(C), Some(true))
    );
    let board = r.rpc("board.get", json!({})).await;
    let row = board["result"]["sections"]["notices"]
        .as_array()
        .and_then(|n| n.iter().find(|x| x["item"]["id"] == "demo/6").cloned())
        .unwrap_or_default();
    assert_eq!(
        row["notice"],
        json!({"kind": "review", "sha": C}),
        "{board}"
    );
    // What a reviewer of the item would be told now: herd renders the contract for the role.
    let c = r
        .rpc(
            "contract.get",
            json!({"role": "reviewer", "item": "demo/6"}),
        )
        .await;
    let text = c["result"]["text"].as_str().unwrap_or_default();
    assert_eq!(c["result"]["preview"], true, "{c}");
    assert_eq!(c["result"]["role"], "reviewer", "{c}");
    assert!(text.contains("demo/6"), "{text}");
    let bad = r.rpc("contract.get", json!({"role": "boss"})).await;
    assert_eq!(bad["error"]["code"], "bad_request", "{bad}");
    let none = r
        .rpc("contract.get", json!({"role": "worker", "item": "demo/99"}))
        .await;
    assert_eq!(none["error"]["code"], "not_found", "{none}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a46_without_the_reviews_table_herd_starts_no_reviewer_and_a_card_follows_its_head() {
    let Story { mut r, hub, worker } = story(|b| b).await;
    ready(&r, &worker, A).await;
    ticks(&r).await;
    ticks(&r).await;
    assert!(starts(&r).await.is_empty(), "no [reviews]: nothing filed");

    // The owner adds the table and approves it: the head the gate passed gets a card, at the
    // example's level.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let plain = std::fs::read_to_string(&pfile).unwrap();
    assert!(!plain.contains("\n[reviews]"), "{plain}");
    std::fs::write(&pfile, format!("{plain}\n[reviews]\n")).unwrap();
    let deadline = std::time::Instant::now() + T;
    loop {
        let show = r.rpc("policy.show", json!({})).await;
        if show["result"]["pending"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            let ack = show["result"]["pending"][0]["command"].as_str().unwrap();
            let diff = r.rpc("ack.diff", json!({"id": ack})).await;
            assert!(
                diff.to_string()
                    .contains("adds [reviews]: herd files review.start"),
                "the approval says what it switches on: {diff}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no approval waits: {show}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ticks(&r).await;
    assert!(starts(&r).await.is_empty(), "nothing before the approval");
    r.ack_all().await;
    r.until("the card for A", T, || async {
        !starts(&r).await.is_empty()
    })
    .await;
    let card = starts(&r).await.remove(0);
    assert_eq!(
        (
            card.status.as_str(),
            card.level.as_deref(),
            card.actor_kind.as_str()
        ),
        ("suggested", Some("suggest"), "herdd"),
        "{card:?}"
    );
    assert_eq!(card.params.to_value()["sha"], A);

    // The worker pushes B before the owner clicks: the card is withdrawn.
    push(&hub, B);
    r.until("the card for A is withdrawn", T, || async {
        let c = r.command(&card.id).await;
        c.status.as_str() == "dismissed" && c.reason.as_deref() == Some("not_due")
    })
    .await;
    // The worker moves the item back to draft and the gate passes B: a card for B. The owner
    // dismisses it, and herd files none again for that head.
    let out = r
        .herd(
            worker.pane_id.as_deref(),
            Some(&worker.id),
            &["milestone", "draft", "-m", "one more push"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    ready(&r, &worker, B).await;
    r.until("the card for B", T, || async {
        starts(&r).await.len() == 2
    })
    .await;
    let card = starts(&r).await.remove(1);
    assert_eq!(card.params.to_value()["sha"], B);
    let gone = r.rpc("cmd.dismiss", json!({"id": card.id})).await;
    assert!(gone.get("result").is_some(), "{gone}");
    ticks(&r).await;
    ticks(&r).await;
    assert_eq!(starts(&r).await.len(), 2);
    assert!(
        r.live_sessions()
            .await
            .iter()
            .all(|s| s.role.as_deref() != Some("reviewer")),
        "no reviewer started"
    );
    r.shutdown().await;
}

//! Intake to merge, offline (X2, N2 and X1 in one story): herd-testkit's twins of Linear and
//! GitHub stand in for the services, the fake herdr for herdr, and herdd runs in process with
//! herd's own clients (curl for Linear, `gh` for GitHub).
//!
//! A Linear issue delegated to herd's agent becomes an item. The card for its worker's start
//! waits on the board's Inbox, and the owner approves it there. The worker opens
//! its pull request on GitHub and reports. The ready gate waits while the checks still run on
//! the head and passes once they pass, recording that head. herd starts a reviewer for that head
//! by itself (`[reviews]`, `review.start` at `auto`), and herd files the merge of that head. The
//! reviewer's `merge` verdict, with a row of evidence for the issue's "Done when" bullet, reaches
//! the item and leaves that merge waiting on the same head, on the board, and the owner's click merges the pull request on that head. GitHub's
//! merge reaches the item, which is done, and the issue's agent session shows each step of
//! herd's plan and the end.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{CommandKind, DoneRule, FactSource, ItemState};
use herd_store::model::{Command, CommandFilter, Event, Item};
use herd_testkit::{CheckRun, GitHubTwin, LinearTwin};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// The agent's token, which the profile's source prints in two halves.
const TOKEN: &str = "lin-a37-token-42";
const OWNER_ID: &str = "owner-user-1";
const REPO: &str = "example-org/app";
const ITEM: &str = "linear/EX-7";
/// The head the worker pushes.
const HEAD: &str = "a37a37a000000000000000000000000000000007";

struct Twins {
    linear: LinearTwin,
    hub: GitHubTwin,
}

/// The twins as the story starts: EX-7 delegated to herd's agent, with an agent session, in
/// Linear; nothing yet on GitHub.
fn twins() -> Twins {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(7, "Add the widget");
    linear.describe(
        7,
        "Put the widget on the home page.\n\n## Done when\n- The widget shows on the home page.\n",
    );
    linear.session("sess-7", 7);
    Twins {
        linear,
        hub: GitHubTwin::start("example-user"),
    }
}

/// A started rig whose approved profile takes `pr` items into `example-org/app` from team
/// `EX` of the Linear twin, reads the GitHub twin and merges directly there, starts one
/// reviewer per ready head by itself. `session.start` waits for a click. `wt` is a stand-in that makes a folder per
/// branch under the worktrees root, for the reviewer.
async fn rig(t: &Twins) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "merge.direct", vec![REPO].into())
            .set("policy.toml", "levels.\"review.start\"", "auto".into())
            .set("policy.toml", "reviews.rounds", 1i64.into())
            .set("profile.toml", "linear.team", LinearTwin::TEAM.into())
            .set(
                "profile.toml",
                "linear.agent",
                LinearTwin::AGENT_NAME.into(),
            )
            .set("profile.toml", "linear.owner", OWNER_ID.into())
            .set("profile.toml", "linear.kind", "pr".into())
            .set("profile.toml", "linear.repo", REPO.into())
            .set(
                "profile.toml",
                "linear.token.argv",
                vec!["/usr/bin/printf", "%s%s", "lin-a37-", "token-42"].into(),
            )
    })
    .await;
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(t.hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.linear = herdd::LinearSetup {
        endpoint: t.linear.url(),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.worktrees = Some(Arc::new(FolderWorktrees {
        root: r.scratch.path().join("worktrees"),
        calls: Mutex::new(Vec::new()),
    }));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

async fn item(r: &Rig) -> Option<Item> {
    r.d().store().read(|v| v.item(ITEM)).await.unwrap()
}

/// The forge's snapshot of the item's pull request, once herd has read it.
async fn snapshot(r: &Rig) -> Option<Value> {
    r.d()
        .store()
        .read(|v| v.fact(FactSource::Forge, "pr:example-org/app#12"))
        .await
        .unwrap()
        .map(|f| f.snapshot.to_value())
}

async fn merges(r: &Rig) -> Vec<Command> {
    r.d()
        .store()
        .read(|v| {
            v.commands(&CommandFilter {
                item: Some(ITEM.into()),
                kind: Some(CommandKind::PrMerge),
                ..Default::default()
            })
        })
        .await
        .unwrap()
}

/// The item's `review.start` commands.
async fn reviews(r: &Rig) -> Vec<Command> {
    r.d()
        .store()
        .read(|v| {
            v.commands(&CommandFilter {
                item: Some(ITEM.into()),
                kind: Some(CommandKind::ReviewStart),
                ..Default::default()
            })
        })
        .await
        .unwrap()
}

/// The `item.verdict` events, oldest first.
async fn verdicts(r: &Rig) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "item.verdict")
        .collect()
}

/// The card of a command waiting at the owner's click, as the board's Inbox row shows it.
async fn card(r: &mut Rig, command: &str) -> Value {
    let b = r.rpc("board.get", json!({})).await;
    b["result"]["sections"]["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["key"] == format!("command:{command}"))
        .map(|x| x["card"].clone())
        .unwrap_or_else(|| panic!("no card for {command}: {b}"))
}

/// The statuses of each plan herd put on the issue's agent session.
fn plans(t: &Twins) -> Vec<Vec<String>> {
    t.linear.plans("sess-7")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a37_a_linear_issue_runs_to_a_merged_pull_request_against_the_twins() {
    let t = twins();
    let mut r = rig(&t).await;

    // 1. Intake: the delegated issue is one `pr` item in the repository the profile names, and
    //    its agent session hears that herd took it, then herd's plan, all pending.
    r.until("the item", T, || async { item(&r).await.is_some() })
        .await;
    let i = item(&r).await.unwrap();
    assert_eq!(
        (i.title.as_str(), i.ticket.as_deref(), i.repo.as_deref()),
        ("Add the widget", Some("EX-7"), Some(REPO))
    );
    assert_eq!(
        (i.done_rule, i.state),
        (DoneRule::PrMerged, ItemState::Todo)
    );
    let note = std::fs::read_to_string(i.note_path.as_deref().unwrap()).unwrap();
    assert!(
        note.contains("## Done when\n\n- The widget shows on the home page.\n"),
        "{note}"
    );
    r.until("herd's plan in Linear", T, || async {
        !plans(&t).is_empty()
    })
    .await;
    let steps: Vec<String> = t.linear.plan_steps("sess-7")[0]
        .iter()
        .map(|(content, _)| content.clone())
        .collect();
    assert_eq!(
        steps,
        [
            "Start a worker",
            "Open a pull request",
            "Pass the ready gate",
            "Merge the pull request"
        ]
    );
    assert_eq!(plans(&t)[0], ["pending"; 4]);
    let acts = t.linear.activities("sess-7");
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(acts[0].0, "thought");
    assert!(acts[0].1.contains(ITEM), "{acts:?}");

    // 2. Starting the item's worker waits for the owner's click: the board's Inbox row has
    //    its card, and the owner approves it there.
    let out = r.herd(None, None, &["--json", "spawn", ITEM]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let spawn = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let start_card = card(&mut r, &spawn).await;
    assert_eq!(
        (start_card["kind"].as_str(), start_card["command"].as_str()),
        (Some("approval"), Some(spawn.as_str())),
        "{start_card}"
    );
    r.approve(&spawn).await;
    let c = r
        .wait_status(&spawn, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.approved_by.as_deref(), Some("owner"), "{c:?}");
    let worker = c.session_id.clone().unwrap();
    let wpane = r.session(&worker).await.pane_id.unwrap();
    r.until("the worker resting", T, || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;
    r.until("the running plan in Linear", T, || async {
        plans(&t).last().map(|p| p[1].as_str()) == Some("inProgress")
    })
    .await;
    assert_eq!(
        plans(&t).last().unwrap(),
        &["completed", "inProgress", "pending", "pending"]
    );

    // 3. The worker opens its pull request on GitHub; its checks start on the head. It records
    //    the PR on the item and reports.
    t.hub.open_pr(REPO, 12, HEAD);
    t.hub.edit(REPO, 12, |p| {
        p.title = "Add the widget".into();
        p.branch = "example-user/ex-7-add-the-widget".into();
        p.files = vec!["src/widget.rs".into()];
        p.report(vec![CheckRun::running("build")]);
    });
    let out = r
        .herd(Some(&wpane), Some(&worker), &["item", "set", ITEM, "pr=12"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(b"## Widget\nThe widget is on the home page.\n"),
            &["report"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("herd reads the PR", T, || async {
        snapshot(&r).await.is_some_and(|s| s["head"] == HEAD)
    })
    .await;
    r.until("the PR in herd's plan in Linear", T, || async {
        t.linear
            .plan_steps("sess-7")
            .last()
            .is_some_and(|p| p[1].0 == "Open a pull request (example-org/app#12)")
    })
    .await;

    // 4. The ready gate: not while the checks still run on the head; then, once they pass,
    //    it passes and records that head.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["--json", "milestone", "ready"],
        )
        .await;
    let v = json_of(&out);
    assert_eq!(v["error"]["detail"]["reason"], "gate", "{out:?}");
    assert_eq!(
        v["error"]["detail"]["failed"],
        json!(["checks: build still running on a37a37a"]),
        "{v}"
    );
    assert_eq!(item(&r).await.unwrap().state, ItemState::Running);
    t.hub.report(REPO, 12, vec![CheckRun::passed("build")]);
    r.until("herd reads the green checks", T, || async {
        snapshot(&r)
            .await
            .is_some_and(|s| s["checks"]["state"] == "success" && s["checks"]["sha"] == HEAD)
    })
    .await;
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["--json", "milestone", "ready"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(
        v["command"]["result"],
        json!({"gate": {"head": HEAD}}),
        "{v}"
    );
    assert_eq!(item(&r).await.unwrap().state, ItemState::Ready);
    let got = r.rpc("items.get", json!({ "item": ITEM })).await;
    assert_eq!(got["result"]["item"]["head_sha"], HEAD, "{got}");
    r.until("the ready plan in Linear", T, || async {
        plans(&t).last().map(|p| p[3].as_str()) == Some("inProgress")
    })
    .await;
    assert_eq!(
        plans(&t).last().unwrap(),
        &["completed", "completed", "completed", "inProgress"]
    );

    // 5. herd starts a reviewer for that head by itself, on the pull request, in a worktree of
    //    its own. It files the merge of that head too, which waits for the owner.
    r.until("herd files review.start", T, || async {
        !reviews(&r).await.is_empty()
    })
    .await;
    let rs = reviews(&r).await.remove(0);
    let rs = r
        .wait_status(
            &rs.id,
            &["done", "failed", "unknown", "refused", "dismissed"],
            T,
        )
        .await;
    assert_eq!(rs.status.as_str(), "done", "{rs:?}");
    assert_eq!(
        (rs.actor_kind.as_str(), rs.level.as_deref()),
        ("herdd", Some("auto")),
        "{rs:?}"
    );
    assert_eq!(rs.params.to_value(), json!({"item": ITEM, "sha": HEAD}));
    let reviewer = r.session(rs.session_id.as_deref().unwrap()).await;
    assert_eq!(
        (reviewer.role.as_deref(), reviewer.item_id.as_deref()),
        (Some("reviewer"), Some(ITEM))
    );
    assert_ne!(reviewer.id, worker);
    let rpane = reviewer.pane_id.clone().unwrap();
    r.until("the reviewer resting", T, || async {
        r.session(&reviewer.id).await.status.is_resting()
    })
    .await;
    r.until("herd files pr.merge", T, || async {
        !merges(&r).await.is_empty()
    })
    .await;
    let m = merges(&r).await.remove(0);
    assert_eq!(
        (m.status.as_str(), m.level.as_deref(), m.actor_kind.as_str()),
        ("suggested", Some("click"), "herdd"),
        "{m:?}"
    );
    assert_eq!(m.params.to_value()["sha"], HEAD);

    // The reviewer's `merge` for that head, with a passing row for the issue's one "Done when"
    // bullet, counts. It reaches the item, with its table on the event, and the item stays
    // ready on that head.
    let out = r
        .herd_in(
            Some(&rpane),
            Some(&reviewer.id),
            Some(
                b"| Criterion | Proof | Result |\n| --- | --- | --- |\n\
                  | The widget shows on the home page. | `herd widget --list`: home | pass |\n",
            ),
            &[
                "--json",
                "item",
                "verdict",
                ITEM,
                "merge",
                "--sha",
                HEAD,
                "-m",
                "Looks good.",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        json_of(&out)["command"]["result"],
        json!({"counted": true, "head": HEAD}),
        "{out:?}"
    );
    let vs = verdicts(&r).await;
    assert_eq!(vs.len(), 1, "{vs:?}");
    let e = vs[0].payload.to_value();
    assert_eq!(
        (&e["verdict"], &e["sha"]),
        (&json!("merge"), &json!(HEAD)),
        "{e}"
    );
    assert_eq!(
        e["evidence"],
        json!([{"criterion": "The widget shows on the home page.",
                "proof": "`herd widget --list`: home", "result": "pass"}]),
        "{e}"
    );
    assert_eq!(
        (vs[0].actor_kind.as_str(), vs[0].actor_id.as_str()),
        ("session", reviewer.id.as_str())
    );
    let i = item(&r).await.unwrap();
    assert_eq!(
        (i.state, i.verdict, i.verdict_sha.as_deref()),
        (
            ItemState::Ready,
            Some(herd_protocol::Verdict::Merge),
            Some(HEAD)
        )
    );
    let got = r.rpc("items.get", json!({ "item": ITEM })).await;
    assert_eq!(
        (
            &got["result"]["item"]["verdict"],
            &got["result"]["item"]["head_sha"]
        ),
        (&json!("merge"), &json!(HEAD)),
        "{got}"
    );

    // 6. The merge gate: the merge herd filed names the head the reviewer passed, and it still
    //    waits after the verdict. The owner is here, so the card stays on the board; the
    //    owner's click merges the pull request on that head, with the method GitHub gives as
    //    the default.
    tokio::time::sleep(r.timings.rules_tick * 5).await;
    let ms = merges(&r).await;
    assert_eq!(ms.len(), 1, "one merge for the head: {ms:?}");
    assert_eq!(ms[0].status.as_str(), "suggested", "{:?}", ms[0]);
    assert_eq!(ms[0].params.to_value()["sha"], e["sha"]);
    assert!(t.hub.writes().is_empty(), "nothing merges before the click");
    r.approve(&m.id).await;
    let c = r
        .wait_status(&m.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let result = c.result.unwrap().to_value();
    assert_eq!(
        (&result["act"], &result["head"], &result["method"]),
        (&json!("direct"), &json!(HEAD), &json!("squash")),
        "{result}"
    );
    let writes = t.hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0]["query"]
        .as_str()
        .unwrap()
        .contains("mergePullRequest"));
    assert_eq!(
        writes[0]["variables"],
        json!({"id": t.hub.node_id(REPO, 12), "sha": HEAD, "method": "SQUASH"})
    );
    assert_eq!(t.hub.pr(REPO, 12).unwrap().state, "MERGED");

    // 7. herd reads the merge back: the item is done, and Linear's agent session says so,
    //    once, with herd's whole plan completed.
    r.until("the item is done", T, || async {
        item(&r).await.is_some_and(|i| i.state == ItemState::Done)
    })
    .await;
    r.until("the end in Linear", T, || async {
        t.linear
            .activities("sess-7")
            .iter()
            .any(|(kind, _)| kind == "response")
    })
    .await;
    r.until("the finished plan in Linear", T, || async {
        plans(&t)
            .last()
            .is_some_and(|p| p.iter().all(|s| s == "completed"))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let acts = t.linear.activities("sess-7");
    assert_eq!(acts.len(), 2, "a thought and the end, once each: {acts:?}");
    assert_eq!(
        acts[1],
        (
            "response".to_string(),
            format!("Done: item `{ITEM}` is done.")
        )
    );
    // Each plan herd posted moved the item on, never back.
    let done: Vec<usize> = plans(&t)
        .iter()
        .map(|p| p.iter().filter(|s| *s == "completed").count())
        .collect();
    assert!(done.windows(2).all(|w| w[0] <= w[1]), "{:?}", plans(&t));

    // Offline and as itself: every call went to a twin, as herd's agent in Linear and as the
    // profile's account on GitHub.
    let calls = t.linear.all_calls();
    assert!(
        calls.iter().all(|c| c.auth == format!("Bearer {TOKEN}")),
        "{calls:?}"
    );
    let gh = t.hub.calls();
    assert!(!gh.is_empty());
    assert!(
        gh.iter()
            .all(|c| c.account.as_deref() == Some("example-user") && c.host == "github.com"),
        "{gh:?}"
    );
    r.shutdown().await;
}

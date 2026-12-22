//! The forge in the whole story (data.md section 6, wire.md section 8): herdd reads the PR of a
//! live worker's item from herd-testkit's GitHub twin, through its `gh`,
//! opens the incident, files the forge nudge for the item's worker, and the executor types the
//! profile's nudge text into the worker's pane through the gate. The comments nudge stays at
//! `click` on a public repository, a denied repository refuses the nudge, and `herd item
//! threads` and `herd item verdict` read the PR fact the forge wrote.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_store::model::CommandFilter;
use herd_testkit::{CheckRun, Comment, GitHubTwin, Pr, Thread};
use serde_json::json;

/// `example-org/<repo>#12` on herd-testkit's GitHub twin at `head`, its checks green on that
/// head, then as `f` changes it: opened the first time, else changed in one go.
fn pr(hub: &GitHubTwin, repo: &str, head: &str, f: impl FnOnce(&mut Pr)) {
    let repo = format!("example-org/{repo}");
    if hub.pr(&repo, 12).is_none() {
        hub.open_pr(&repo, 12, head);
    }
    hub.edit(&repo, 12, |p| {
        p.push(head);
        p.report(vec![CheckRun::passed("build")]);
        f(p);
    });
}

fn ci_failing(p: &mut Pr) {
    p.report(vec![CheckRun::failed("build")]);
}

fn old_thread(p: &mut Pr) {
    p.threads = vec![Thread {
        id: "T_7".into(),
        resolved: false,
        path: "src/widget.rs".into(),
        line: 12,
        comments: vec![Comment {
            id: "C_7".into(),
            url: "https://github.example/c7".into(),
            author: "reviewer-a".into(),
            bot: false,
            association: "MEMBER".into(),
            created_at: "2026-11-27T09:10:00Z".into(),
        }],
    }];
}

/// A rig whose herdd reads the GitHub twin every 200 ms, with `levels` raised in policy.toml.
async fn forge_rig(hub: &GitHubTwin, levels: &[(&str, &str)]) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let lv: Vec<(String, String)> = levels
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let mut r = Rig::prepared_profile(fake, move |mut b| {
        // As Rig::prepared: the planner's spawn waits for a click, which `worker()` gives.
        b = b.set("policy.toml", "levels.\"session.start\"", "click".into());
        for (k, v) in lv {
            b = b.set("policy.toml", &format!("levels.\"{k}\""), v.into());
        }
        b
    })
    .await;
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn commands_of(r: &Rig, kind: &'static str) -> Vec<herd_store::model::Command> {
    r.d()
        .store()
        .read(move |v| {
            Ok::<_, herd_store::Error>(
                v.commands(&CommandFilter::default())?
                    .into_iter()
                    .filter(|c| c.kind == kind)
                    .collect(),
            )
        })
        .await
        .unwrap()
}

/// The worker of `demo/3b`, with the item tracking `example-org/<repo>#12`.
async fn worker_on_pr(r: &mut Rig, repo: &str) -> (String, String, String) {
    let (planner, ppane, worker, _wpane, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item",
                "set",
                "demo/3b",
                &format!("repo=example-org/{repo}"),
                "pr=12",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let name = r.session(&worker).await.name.unwrap();
    (planner, worker, name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_failing_check_types_the_ci_nudge_into_the_prs_worker() {
    let hub = GitHubTwin::start("example-user");
    let mut r = forge_rig(&hub, &[("nudge.ci", "auto")]).await;
    let (_, worker, name) = worker_on_pr(&mut r, "app").await;
    pr(&hub, "app", "aaa1111", ci_failing);
    r.until("the CI nudge typed", Duration::from_secs(15), || async {
        prompts_to(&r, &name)
            .iter()
            .any(|t| t.starts_with("CI is failing on example-org/app#12."))
    })
    .await;
    let c = commands_of(&r, "nudge.ci").await;
    assert_eq!(c.len(), 1, "one nudge per incident: {c:?}");
    assert_eq!(c[0].session_id.as_deref(), Some(worker.as_str()));
    assert_eq!(c[0].rendered.as_deref(), Some("CI is failing on example-org/app#12. Find out why from the failing checks, fix it and push."));
    let c = r
        .wait_status(
            &c[0].id,
            &["done", "failed", "unknown"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    // Polls go on, the incident stays open: no second nudge.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(commands_of(&r, "nudge.ci").await.len(), 1);
    // A push ends the episode; a new failure on the new head is a new incident and nudge. (The
    // same failure again would trip the item's breaker instead: a24.)
    pr(&hub, "app", "bbb2222", |p| {
        p.report(vec![
            CheckRun::failed("build").titled("error[E0308]: mismatched types")
        ])
    });
    r.until("a second nudge", Duration::from_secs(15), || async {
        commands_of(&r, "nudge.ci").await.len() == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_comments_wait_at_click_on_a_public_repo_and_threads_and_verdicts_read_the_fact() {
    let hub = GitHubTwin::start("example-user");
    let mut r = forge_rig(&hub, &[("nudge.comments", "auto")]).await;
    let (planner, _worker, name) = worker_on_pr(&mut r, "app").await;
    let head = "9f2c1ab0000000000000000000000000000000aa";
    hub.repo("example-org/app", |r| r.public = true);
    pr(&hub, "app", head, old_thread);
    r.until("a comments nudge", Duration::from_secs(15), || async {
        !commands_of(&r, "nudge.comments").await.is_empty()
    })
    .await;
    let c = commands_of(&r, "nudge.comments").await.remove(0);
    assert_eq!(
        (c.status.as_str(), c.level.as_deref()),
        ("suggested", Some("click")),
        "public: capped at click: {c:?}"
    );
    assert!(prompts_to(&r, &name)
        .iter()
        .all(|t| !t.contains("review comments")));
    // The worker lists the threads that count, with file, line and URL.
    let wpane = r.session(&_worker).await.pane_id.unwrap();
    let out = r
        .herd(Some(&wpane), Some(&_worker), &["item", "threads"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout.trim(),
        "T_7\tsrc/widget.rs:12\thttps://github.example/c7"
    );
    // A verdict counts against the PR head the forge read: the planner's, with 7 characters.
    let out = r
        .herd(
            Some(&r.session(&planner).await.pane_id.unwrap()),
            Some(&planner),
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(
        v["command"]["result"],
        json!({"counted": true, "head": head}),
        "{v}"
    );
    // The owner approves the capped nudge: typed.
    r.approve(&c.id).await;
    r.until("the comments nudge typed", Duration::from_secs(15), || async {
        prompts_to(&r, &name).iter().any(|t| t == "There are review comments on example-org/app#12 that count. Run: herd item threads demo/3b")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_denied_repository_refuses_the_forge_nudge() {
    let hub = GitHubTwin::start("example-user");
    let mut r = forge_rig(&hub, &[("nudge.ci", "auto")]).await;
    // example-org/infra is in the example profile's [deny] repos.
    let (_, _, name) = worker_on_pr(&mut r, "infra").await;
    pr(&hub, "infra", "aaa1111", ci_failing);
    r.until("a refused nudge", Duration::from_secs(15), || async {
        commands_of(&r, "nudge.ci")
            .await
            .iter()
            .any(|c| c.status.as_str() == "refused")
    })
    .await;
    let c = commands_of(&r, "nudge.ci").await.remove(0);
    assert_eq!(c.reason.as_deref(), Some("deny_list"), "{c:?}");
    assert!(prompts_to(&r, &name)
        .iter()
        .all(|t| !t.starts_with("CI is failing")));
}

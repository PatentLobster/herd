//! `pr_session.start` and worktree starts (wire.md sections 8 and 12): a session on one of the
//! owner's open PRs, in a worktree of the PR's branch that `wt` makes, tracked by an adhoc item;
//! a worker whose worktree herd makes (`git.create = "herd"`) with the branch rendered from
//! `[git].branch_template`. The forge is herd-testkit's GitHub twin, through its `gh`; `wt` is
//! a stand-in that makes a folder per branch under the worktrees root.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{Ctx, Request, Response};
use herd_store::model::CommandFilter;
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

/// `example-org/app#n` on herd-testkit's GitHub twin in `state`, at `abc1234def` on branch
/// `example-user/acme-<n>-widget`, its `build` check failing.
fn pr(hub: &GitHubTwin, n: i64, state: &str) {
    hub.open_pr("example-org/app", n, "abc1234def");
    hub.edit("example-org/app", n, |p| {
        p.title = "Add the widget".into();
        p.branch = format!("example-user/acme-{n}-widget");
        p.state = state.into();
        p.report(vec![CheckRun::failed("build")]);
    });
}

async fn rig(
    hub: &GitHubTwin,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder + Send + 'static,
) -> (Rig, Arc<FolderWorktrees>) {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        edit(
            b.set("policy.toml", "levels.\"session.start\"", "click".into())
                .set("policy.toml", "levels.\"nudge.ci\"", "auto".into()),
        )
    })
    .await;
    let wts = Arc::new(FolderWorktrees {
        root: r.scratch.path().join("worktrees"),
        calls: Mutex::new(Vec::new()),
    });
    r.worktrees = Some(wts.clone());
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, wts)
}

async fn submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The cwd of the last pane herd made: a split, a tab or a workspace.
fn last_cwd(r: &Rig) -> String {
    r.fake
        .requests()
        .into_iter()
        .rev()
        .find(|q| {
            q.id.starts_with("herdd")
                && matches!(
                    q.method.as_str(),
                    "pane.split" | "tab.create" | "workspace.create"
                )
        })
        .map(|q| q.params["cwd"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a14_a_pr_session_starts_in_the_prs_worktree_with_its_task() {
    let hub = GitHubTwin::start("example-user");
    pr(&hub, 12, "OPEN");
    pr(&hub, 13, "CLOSED");
    let (mut r, wts) = rig(&hub, |b| b).await;
    // Let the CI incident of #12 open first (no item tracks it yet, so none opens: nothing to
    // nudge before the session starts).
    let v = submit(
        &mut r,
        "c_prs_000000001",
        "pr_session.start",
        json!({"repo": "example-org/app", "pr": 12, "task": "ci"}),
    )
    .await;
    assert!(v.get("result").is_some(), "{v}");
    let id = v["result"]["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(
            &id,
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    assert_eq!(s.role.as_deref(), Some("worker"));
    assert_eq!(s.item_id.as_deref(), Some("adhoc/app-12"));
    let wt = s.worktree.clone().expect("the row keeps its worktree");
    assert!(
        wt.ends_with("/worktrees/app/example-user-acme-12-widget"),
        "{wt}"
    );
    assert_eq!(
        wts.calls.lock().unwrap().clone(),
        vec![(
            "example-org/app".to_string(),
            "example-user/acme-12-widget".to_string(),
            true
        )]
    );
    assert_eq!(last_cwd(&r), wt, "the pane starts in the worktree");
    let item = r
        .d()
        .store()
        .read(|v| v.item("adhoc/app-12"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (item.repo.as_deref(), item.pr_number, item.branch.as_deref()),
        (
            Some("example-org/app"),
            Some(12),
            Some("example-user/acme-12-widget")
        )
    );
    let name = s.name.clone().unwrap();
    let typed = prompts_to(&r, &name);
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert_eq!(typed[0].trim_end(), format!("CI is failing on example-org/app#12 in example-org/app, branch example-user/acme-12-widget. Work in {wt}. Find out why from the failing checks, fix it and push. Run `herd contract` to re-read your rules."));
    // The CI incident opened before this worker started: its first prompt said it all, so
    // herdd files no nudge for it.
    r.until("the ci incident", Duration::from_secs(10), || async {
        r.d()
            .store()
            .read(|v| v.open_incidents())
            .await
            .unwrap()
            .iter()
            .any(|i| i.kind == "pr.ci_failed")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let nudges = r
        .d()
        .store()
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap();
    assert!(!nudges.iter().any(|c| c.kind == "nudge.ci"), "{nudges:?}");
    // A second session on the same PR, a closed PR, an owner herd does not read: refused.
    let v = submit(
        &mut r,
        "c_prs_000000002",
        "pr_session.start",
        json!({"repo": "example-org/app", "pr": 12, "task": "comments"}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "worker_exists", "{v}");
    let v = submit(
        &mut r,
        "c_prs_000000003",
        "pr_session.start",
        json!({"repo": "example-org/app", "pr": 13, "task": "ci"}),
    )
    .await;
    assert_eq!(
        (
            v["error"]["code"].as_str(),
            v["error"]["detail"]["reason"].as_str()
        ),
        (Some("precondition"), Some("state")),
        "{v}"
    );
    let v = submit(
        &mut r,
        "c_prs_000000004",
        "pr_session.start",
        json!({"repo": "other-org/app", "pr": 1, "task": "ci"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
    assert_eq!(v["result"]["command"]["reason"], "invalid", "{v}");
    // A worker may not start one.
    let (wpane, socket) = (s.pane_id.clone().unwrap(), r.home.home.socket());
    let req = json!({"id": "c_prs_000000005", "kind": "pr_session.start", "params": {"repo": "example-org/app", "pr": 12, "task": "review"}});
    let sid2 = sid.clone();
    let v = tokio::task::spawn_blocking(move || {
        let mut q = Request::new("a14", "cmd.submit", req.as_object().unwrap().clone());
        q.ctx = Some(Ctx {
            pane: Some(wpane),
            session: Some(sid2),
            ..Ctx::default()
        });
        match herd::client::call(&socket, &q, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap();
    assert_eq!(v["result"]["command"]["reason"], "not_allowed", "{v}");
    // A review starts a reviewer on the same PR, with the reviewer's prompt and the head.
    let v = submit(
        &mut r,
        "c_prs_000000006",
        "pr_session.start",
        json!({"repo": "example-org/app", "pr": 12, "task": "review"}),
    )
    .await;
    let id = v["result"]["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(
            &id,
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let rs = r.session(c.session_id.as_deref().unwrap()).await;
    assert_eq!(
        (rs.role.as_deref(), rs.item_id.as_deref()),
        (Some("reviewer"), Some("adhoc/app-12"))
    );
    let typed = prompts_to(&r, rs.name.as_deref().unwrap());
    assert!(
        typed[0]
            .contains("Review example-org/app#12 for item adhoc/app-12 at commit abc1234def, in "),
        "{typed:?}"
    );
    assert!(!typed[0].contains("{worktree}"), "{typed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a14_herd_cli_pr_session_takes_a_bare_name_and_waits_for_a_click() {
    let hub = GitHubTwin::start("example-user");
    pr(&hub, 12, "OPEN");
    let (r, _) = rig(&hub, |b| b).await;
    let out = r
        .herd(
            None,
            None,
            &["--json", "pr-session", "app", "12", "--task", "conflict"],
        )
        .await;
    assert_eq!(
        out.code, 8,
        "a shell's PR session waits for the owner: {out:?}"
    );
    let v = json_of(&out);
    assert_eq!(v["command"]["params"]["repo"], "example-org/app", "{v}");
    assert_eq!(
        (
            v["command"]["status"].as_str(),
            v["command"]["level"].as_str()
        ),
        (Some("suggested"), Some("click"))
    );
    assert!(
        v["command"]["rendered"].is_null()
            || v["command"]["rendered"]
                .as_str()
                .unwrap()
                .contains("{worktree}"),
        "{v}"
    );
    let out = r.herd(None, None, &["pr-session", "app"]).await;
    assert_eq!(out.code, 2, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a14_a_worker_starts_in_the_worktree_herd_makes_with_the_template_branch() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wts) = rig(&hub, |b| b.set("profile.toml", "git.create", "herd".into())).await;
    let (planner, ppane) = r.planner().await;
    for args in [
        vec![
            "item",
            "add",
            "demo",
            "5",
            "--title",
            "Add the widget",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/5", "ticket=ACME-123"],
    ] {
        let out = r.herd(Some(&ppane), Some(&planner), &args).await;
        assert_eq!(out.code, 0, "{out:?}");
    }
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "spawn", "demo/5"])
        .await;
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        wts.calls.lock().unwrap().clone(),
        vec![(
            "example-org/app".to_string(),
            "example-user/acme-123-add-the-widget".to_string(),
            false
        )]
    );
    let s = r.session(c.session_id.as_deref().unwrap()).await;
    let wt = s.worktree.clone().unwrap();
    assert_eq!(s.cwd.as_deref(), Some(wt.as_str()));
    assert_eq!(last_cwd(&r), wt);
    let item = r
        .d()
        .store()
        .read(|v| v.item("demo/5"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        item.branch.as_deref(),
        Some("example-user/acme-123-add-the-widget"),
        "the branch is recorded on the item"
    );
    // A planner of a herd-makes profile still starts in worker_cwd: only workers get worktrees.
    assert_eq!(wts.calls.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a14_a_pr_session_on_a_planned_items_pr_works_on_that_item_and_is_not_nudged_for_its_task()
{
    // GitHub answers nothing until the planned item tracks the PR, so the PR's first episode
    // is about the item (an episode the owner's untracked PR opened stays about no item).
    let hub = GitHubTwin::start("example-user");
    let (mut r, _) = rig(&hub, |b| b).await;
    let (planner, ppane) = r.planner().await;
    for args in [
        vec![
            "item",
            "add",
            "demo",
            "6",
            "--title",
            "Widget",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/6", "pr=12"],
    ] {
        let out = r.herd(Some(&ppane), Some(&planner), &args).await;
        assert_eq!(out.code, 0, "{out:?}");
    }
    pr(&hub, 12, "OPEN");
    // The item has no worker: its CI episode opens about the item and nudges nobody.
    r.until(
        "the item's ci incident",
        Duration::from_secs(10),
        || async {
            r.d()
                .store()
                .read(|v| v.open_incidents())
                .await
                .unwrap()
                .iter()
                .any(|i| i.kind == "pr.ci_failed" && i.item_id.as_deref() == Some("demo/6"))
        },
    )
    .await;
    let v = submit(
        &mut r,
        "c_prs_000000007",
        "pr_session.start",
        json!({"repo": "example-org/app", "pr": 12, "task": "ci"}),
    )
    .await;
    let id = v["result"]["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(
            &id,
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        r.session(c.session_id.as_deref().unwrap())
            .await
            .item_id
            .as_deref(),
        Some("demo/6"),
        "the planned item tracks it"
    );
    // Its worker started after the episode opened, with the CI task: no nudge for it.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let all = r
        .d()
        .store()
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap();
    assert!(!all.iter().any(|c| c.kind == "nudge.ci"), "{all:?}");
}

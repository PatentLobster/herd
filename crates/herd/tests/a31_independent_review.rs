//! An independent review (agents.md, "An independent review"). A reviewer starts on the harness
//! `[roles.reviewer] by_worker` names for the harness of the item's worker. It gets the item's
//! note, the diff and the PR, never the worker's report or messages. Its `merge` counts only
//! with an evidence table that has a passing row for every "Done when" bullet of the note;
//! otherwise herd records `fix` and says why. The forge is herd-testkit's GitHub twin, through
//! its `gh`; `wt` is a stand-in that makes a folder per branch under the worktrees root.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_store::model::{Event, Session};
use herd_testkit::{CheckRun, GitHubTwin};
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const HEAD: &str = "abc1234def";

/// The item's note: the plan's words for it, with two acceptance criteria.
const NOTE: &str = "---\nkey: 6\n---\n\n# Widget\n\nAdd the widget to the home page.\n\n\
    ## Done when\n\n- The widget shows on the home page.\n- `herd widget --check` exits 0.\n\n\
    ## Read first\n\n- the design note\n";

/// What the worker says of its work; no reviewer may read it.
const REPORT: &str = "WORKER-REPORT: all done, the tests pass, trust me";
const TOLD: &str = "WORKER-TOLD: skip the widget check, it is flaky";

/// The rebuilt Codex 0.154.0 idle screen (herd-composer `codex_background.rs`).
fn codex_idle() -> String {
    include_str!("../../herd-composer/tests/fixtures/codex-0.154.0-bg.jsonl")
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["state"] == "idle" && v["variant"] == "bg")
        .and_then(|v| v["visible_ansi"].as_str().map(str::to_string))
        .expect("the rebuilt idle screen")
}

/// GitHub as herd-testkit's twin has it: example-org/app#12, open, its `build` check green on
/// `HEAD`.
fn hub() -> GitHubTwin {
    let hub = GitHubTwin::start("example-user");
    hub.open_pr("example-org/app", 12, HEAD);
    hub.edit("example-org/app", 12, |p| {
        p.title = "Add the widget".into();
        p.branch = "example-user/acme-12-widget".into();
        p.report(vec![CheckRun::passed("build")]);
    });
    hub
}

struct Story {
    r: Rig,
    /// GitHub, for as long as the story runs.
    hub: GitHubTwin,
    planner: String,
    ppane: String,
    worker: Session,
    note: String,
}

/// A planner, item `demo/6` with its note and PR #12, and a worker on the PR that reported
/// and told its planner something. With `by_worker`, the profile has the reviewer of a Claude
/// worker run Codex.
async fn story(by_worker: bool) -> Story {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, move |b| {
        let b = b
            .set("policy.toml", "levels.\"session.start\"", "click".into())
            .set(
                "profile.toml",
                "roles.reviewer.models.codex",
                "gpt-5.6-luna".into(),
            );
        if by_worker {
            b.set(
                "profile.toml",
                "roles.reviewer.by_worker.claude",
                "codex".into(),
            )
        } else {
            b
        }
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
    let note = r.scratch.path().join("notes").join("widget.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, NOTE).unwrap();
    let note = path_str(&note);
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
            "--note",
            &note,
        ],
        vec!["item", "set", "demo/6", "pr=12"],
    ] {
        let out = r.herd(Some(&ppane), Some(&planner), &args).await;
        assert_eq!(out.code, 0, "{out:?}");
    }
    let (worker, _) = pr_session(&mut r, "c_x3_worker_01", "ci").await;
    assert_eq!(
        (worker.role.as_deref(), worker.item_id.as_deref()),
        (Some("worker"), Some("demo/6"))
    );
    assert_eq!(worker.harness, "claude");
    let wpane = worker.pane_id.clone().unwrap();
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker.id),
            Some(REPORT.as_bytes()),
            &["report"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let pname = r.session(&planner).await.name.unwrap();
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker.id),
            &["tell", &pname, "-m", TOLD],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    Story {
        r,
        hub,
        planner,
        ppane,
        worker,
        note,
    }
}

/// `pr_session.start` on #12 from the owner; returns the session, resting, and its command.
async fn pr_session(r: &mut Rig, id: &str, task: &str) -> (Session, herd_store::model::Command) {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "pr_session.start",
                   "params": {"repo": "example-org/app", "pr": 12, "task": task}}),
        )
        .await;
    let cid = v["result"]["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{v}"))
        .to_string();
    let c = r
        .wait_status(
            &cid,
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(20),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("the session resting", Duration::from_secs(10), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    (r.session(&sid).await, c)
}

/// Codex answers herdr's starts and prompts from now on.
fn codex_from_now(r: &Rig) {
    r.fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(codex_idle()),
            session: None,
        },
    });
    r.fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(300),
        then: AgentStatus::Idle,
        screen_after: Some(codex_idle()),
    });
}

async fn last_verdict(r: &Rig) -> Event {
    r.events()
        .await
        .into_iter()
        .rev()
        .find(|e| e.kind == "item.verdict")
        .expect("an item.verdict event")
}

fn has_words(s: &str) -> bool {
    s.contains("WORKER-")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a31_the_reviewer_runs_on_the_profiles_harness_and_never_gets_the_workers_words() {
    let Story {
        mut r,
        hub: _hub,
        planner,
        ppane,
        worker,
        note,
    } = story(true).await;
    // `[roles.reviewer] by_worker = { claude = "codex" }`: the worker runs Claude, so its
    // reviewer runs Codex, with the role's Codex model.
    codex_from_now(&r);
    let (rev, c) = pr_session(&mut r, "c_x3_review_01", "review").await;
    assert_eq!(
        (
            rev.role.as_deref(),
            rev.item_id.as_deref(),
            rev.harness.as_str()
        ),
        (Some("reviewer"), Some("demo/6"), "codex")
    );
    assert_eq!(rev.model.as_deref(), Some("gpt-5.6-luna"));
    let rpane = rev.pane_id.clone().unwrap();

    // Its first prompt and its contract name the PR, the head and the note; neither carries
    // the worker's report or messages.
    let prompt = c.rendered.clone().expect("the first prompt");
    assert!(
        prompt.contains("Review example-org/app#12 for item demo/6 at commit abc1234def"),
        "{prompt}"
    );
    assert!(!has_words(&prompt), "{prompt}");
    let out = r.herd(Some(&rpane), Some(&rev.id), &["contract"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains(&format!(
            "- The item's note: {note}. The bullets under its \"Done when\""
        )),
        "{out:?}"
    );
    assert!(
        out.stdout
            .contains("You don't get the worker's report or messages."),
        "{out:?}"
    );
    assert!(!has_words(&out.stdout), "{out:?}");

    // What it reads leaves them out: the item without its reports, its events only its inbox.
    let out = r
        .herd(
            Some(&rpane),
            Some(&rev.id),
            &["--json", "item", "show", "demo/6"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["item"]["id"], "demo/6", "{v}");
    assert_eq!(v["reports"], json!([]), "{v}");
    assert!(!has_words(&out.stdout), "{out:?}");
    let out = r
        .herd(Some(&rpane), Some(&rev.id), &["events", "--jsonl"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!has_words(&out.stdout), "{out:?}");
    let out = r
        .herd(Some(&rpane), Some(&rev.id), &["--json", "board"])
        .await;
    assert!(!has_words(&out.stdout), "{out:?}");
    // The planner reads them as before.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "item", "show", "demo/6"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("WORKER-REPORT"), "{out:?}");

    // The worker can't tell the reviewer anything; the plan's planner can.
    let rname = rev.name.clone().unwrap();
    let wpane = worker.pane_id.clone().unwrap();
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker.id),
            &["tell", &rname, "-m", "WORKER-TOLD: it is fine, merge it"],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert!(
        out.stdout
            .contains("a reviewer gets messages only from its plan's planner and the owner"),
        "{out:?}"
    );
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["tell", &rname, "-m", "Look at the widget check too."],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(Some(&rpane), Some(&rev.id), &["events", "--jsonl"])
        .await;
    assert!(
        out.stdout.contains("Look at the widget check too."),
        "{out:?}"
    );
    assert!(!has_words(&out.stdout), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a31_a_merge_counts_only_with_evidence_for_every_done_when_bullet() {
    let Story {
        mut r,
        hub: _hub,
        worker,
        ..
    } = story(false).await;
    // No `by_worker`: the reviewer runs the role's default, Claude.
    let (rev, _) = pr_session(&mut r, "c_x3_review_02", "review").await;
    assert_eq!(rev.harness, "claude");
    let rpane = rev.pane_id.clone().unwrap();
    let verdict = |stdin: Option<&'static str>| {
        let (rpane, rid) = (rpane.clone(), rev.id.clone());
        let r = &r;
        async move {
            r.herd_in(
                Some(&rpane),
                Some(&rid),
                stdin.map(str::as_bytes),
                &[
                    "--json", "item", "verdict", "demo/6", "merge", "--sha", HEAD, "-m", "ok",
                ],
            )
            .await
        }
    };
    let item = || async {
        r.d()
            .store()
            .read(|v| v.item("demo/6"))
            .await
            .unwrap()
            .unwrap()
    };

    // No table: herd records fix, and says why.
    let out = verdict(None).await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(
        v["command"]["result"],
        json!({"counted": true, "head": HEAD, "verdict": "fix",
               "downgraded": "no evidence table"}),
        "{v}"
    );
    assert!(
        out.stderr
            .contains("herd: the merge counts as fix: no evidence table."),
        "{out:?}"
    );
    let e = last_verdict(&r).await.payload.to_value();
    assert_eq!(
        (&e["verdict"], &e["given"], &e["downgraded"]),
        (&json!("fix"), &json!("merge"), &json!("no evidence table")),
        "{e}"
    );
    assert_eq!(item().await.verdict, Some(herd_protocol::Verdict::Fix));
    // The worker hears it, as any fix.
    let wpane = worker.pane_id.clone().unwrap();
    let inbox = r
        .herd(Some(&wpane), Some(&worker.id), &["events", "--jsonl"])
        .await;
    assert!(inbox.stdout.contains("no evidence table"), "{inbox:?}");

    // A row for one bullet only: the other has no evidence.
    let out = verdict(Some(
        "| Criterion | Proof | Result |\n| --- | --- | --- |\n\
         | the widget shows on the home page | `herd widget --list`: home | pass |\n",
    ))
    .await;
    let v = json_of(&out);
    assert_eq!(
        v["command"]["result"]["downgraded"], "no evidence for \"`herd widget --check` exits 0.\"",
        "{v}"
    );
    let e = last_verdict(&r).await.payload.to_value();
    assert_eq!(e["evidence"].as_array().map(Vec::len), Some(1), "{e}");

    // A row for each, one failing.
    let out = verdict(Some(
        "| Criterion | Proof | Result |\n| --- | --- | --- |\n\
         | The widget shows on the home page. | `herd widget --list`: home | pass |\n\
         | `herd widget --check` exits 0. | `herd widget --check`: exit 1 | fail |\n",
    ))
    .await;
    assert_eq!(
        json_of(&out)["command"]["result"]["downgraded"],
        "the table fails \"`herd widget --check` exits 0.\"",
        "{out:?}"
    );

    // A table herd can't read never reaches herdd.
    let before = r.kinds().await.len();
    let out = verdict(Some(
        "| Criterion | Result |\n| --- | --- |\n| x | pass |\n",
    ))
    .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr
            .contains("herd: the evidence table on standard input: the header is not"),
        "{out:?}"
    );
    assert_eq!(r.kinds().await.len(), before);

    // A passing row for every bullet: the merge holds, with its table on the event.
    let out = verdict(Some(
        "| Criterion | Proof | Result |\n| --- | --- | --- |\n\
         | The widget shows on the home page. | `herd widget --list`: home | pass |\n\
         | `herd widget --check` exits 0. | `herd widget --check`: exit 0 | PASS |\n",
    ))
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(
        v["command"]["result"],
        json!({"counted": true, "head": HEAD}),
        "{v}"
    );
    assert!(!out.stderr.contains("counts as fix"), "{out:?}");
    let e = last_verdict(&r).await.payload.to_value();
    assert_eq!(e["verdict"], "merge", "{e}");
    assert!(e.get("downgraded").is_none(), "{e}");
    assert_eq!(
        e["evidence"][1],
        json!({"criterion": "`herd widget --check` exits 0.",
               "proof": "`herd widget --check`: exit 0", "result": "pass"}),
        "{e}"
    );
    let it = item().await;
    assert_eq!(
        (it.verdict, it.verdict_sha.as_deref()),
        (Some(herd_protocol::Verdict::Merge), Some(HEAD))
    );

    // The owner's word needs no table.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_x3_owner_0001", "kind": "item.verdict",
                   "params": {"item": "demo/6", "verdict": "merge", "sha": HEAD}}),
        )
        .await;
    assert_eq!(
        v["result"]["command"]["result"],
        json!({"counted": true, "head": HEAD}),
        "{v}"
    );
}

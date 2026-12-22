//! Two gaps of the lanes and the review, closed (profile.md section 3, "Bands"; agents.md,
//! "Evidence for a verdict"). herdd reads the pull request from herd-testkit's GitHub twin,
//! through its `gh`.
//!
//! - A lane can bound the size of a change (`max_lines`, `max_files`) and name the label
//!   prefix its `max_risk` reads (`[band_labels]`). A push past a bound drops a dark item to
//!   Lit with herd's own hold, which stays after the next push is small again, until the
//!   owner clears it.
//! - A reviewer's `merge` holds only while the files, lines and tests its evidence table
//!   cites are in the tree at the head it names, as git has that commit; a file only in a
//!   working tree, a line past the end of a file or a test nowhere in the tree counts it as
//!   `fix`, and herd says why.

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::format_ms;
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// The task lane, bounded by the size of a change and by `size/N` labels.
const LANE: &str = r#"
[band_labels]
risk = "size/"

[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
max_risk = 3
max_lines = 100
"#;

/// `example-org/app#12` at `head`, changing `src/widget.rs` with `lines` added and 0 deleted,
/// labelled `labels`, its checks green on that head.
fn answer(hub: &GitHubTwin, head: &str, lines: i64, labels: &[&str]) {
    if hub.pr("example-org/app", 12).is_none() {
        hub.open_pr("example-org/app", 12, head);
    }
    hub.edit("example-org/app", 12, |p| {
        p.push(head);
        p.files = vec!["src/widget.rs".into()];
        p.additions = lines;
        p.deletions = 0;
        p.labels = labels.iter().map(|l| l.to_string()).collect();
        p.report(vec![CheckRun::passed("build")]);
    });
}

async fn lane_of_3b(r: &mut Rig) -> Value {
    let got = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    got["result"]["item"]["lane"].clone()
}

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

/// The `policy.tightened` events of herd's band holds.
async fn band_holds(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened")
        .map(|e| e.payload.to_value())
        .filter(|p| p["source"] == "band")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a52_a_push_past_the_lanes_size_drops_a_dark_item_for_good() {
    let hub = GitHubTwin::start("example-user");
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANE}")).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a52_dark_tasks_01", "kind": "grant.create",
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
    // The lane reads `size/N`, not `risk:N`: a small change labelled size/2 is dark, whatever
    // its risk:90 says.
    answer(&hub, "aaa1111", 40, &["size/2", "risk:90"]);
    light_of_3b(&mut r, "dark").await;

    // A push of 160 lines: herd's own hold at that head, and a notice.
    answer(&hub, "bbb2222", 160, &["size/2"]);
    r.until("the size holds the item", T, || async {
        !band_holds(&r).await.is_empty()
    })
    .await;
    let why = "example-org/app#12 changes 160 lines at bbb2222, more than the 100 lane tasks takes";
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(
        (&lane["light"], &lane["why"], &lane["holds"][0]["source"]),
        (
            &json!("lit"),
            &json!(format!("forced Lit: {why}")),
            &json!("band")
        ),
        "{lane}"
    );
    assert_eq!(band_holds(&r).await[0]["head"], "bbb2222");

    // The next push is small again: the item stays Lit until the owner clears it.
    answer(&hub, "ccc3333", 20, &["size/2"]);
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(lane_of_3b(&mut r).await["light"], "lit");
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a52_clear_3b_01", "kind": "lit.clear", "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
    light_of_3b(&mut r, "dark").await;

    // A label above the band, on the profile's prefix, holds it again.
    answer(&hub, "ccc3333", 20, &["size/5"]);
    r.until("the label holds the item", T, || async {
        band_holds(&r).await.len() == 2
    })
    .await;
    let lane = lane_of_3b(&mut r).await;
    assert_eq!(
        lane["why"],
        "forced Lit: example-org/app#12 is labelled size/5, above the 3 lane tasks takes",
        "{lane}"
    );
    r.shutdown().await;
}

/// The item's note: two acceptance criteria.
const NOTE: &str = "---\nkey: 6\n---\n\n# Widget\n\n## Done when\n\n\
    - The widget shows on the home page.\n- `herd widget --check` exits 0.\n";

/// git in `dir`, with no user configuration that could sign, hook or prompt.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=example",
            "-c",
            "user.email=example@example.org",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
        ])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The clone of example-org/app under `repos_root`, with one commit: `tests/home.rs`, 20
/// lines with the test `widget_shows`. Returns the commit. A file only in its working tree
/// is in no commit.
fn clone_with_commit(repos: &Path) -> String {
    let repo = repos.join("app");
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    git(&repo, &["init", "-q"]);
    let body: String = (1..=20)
        .map(|i| match i {
            5 => "fn widget_shows() {}\n".to_string(),
            _ => format!("// line {i}\n"),
        })
        .collect();
    std::fs::write(repo.join("tests/home.rs"), body).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "the widget"]);
    std::fs::write(repo.join("tests/draft.rs"), "fn widget_draft() {}\n").unwrap();
    git(&repo, &["rev-parse", "HEAD"])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a52_a_reviewers_merge_holds_only_when_what_it_cites_is_at_the_head() {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
    })
    .await;
    let head = clone_with_commit(&r.scratch.path().join("repos"));
    let hub = GitHubTwin::start("example-user");
    hub.open_pr("example-org/app", 12, &head);
    hub.edit("example-org/app", 12, |p| {
        p.branch = "example-user/acme-12-widget".into();
        p.report(vec![CheckRun::passed("build")]);
    });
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
    // The reviewer, started on the PR.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a52_review_0001", "kind": "pr_session.start",
                   "params": {"repo": "example-org/app", "pr": 12, "task": "review"}}),
        )
        .await;
    let cid = v["result"]["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(&cid, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let rid = c.session_id.clone().unwrap();
    r.until("the reviewer resting", T, || async {
        r.session(&rid).await.status.is_resting()
    })
    .await;
    let rpane = r.session(&rid).await.pane_id.unwrap();
    let verdict = |proof: &str| {
        let table = format!(
            "| Criterion | Proof | Result |\n| --- | --- | --- |\n\
             | The widget shows on the home page. | {proof} | pass |\n\
             | `herd widget --check` exits 0. | `herd widget --check`: exit 0 | pass |\n"
        );
        let (rpane, rid, head) = (rpane.clone(), rid.clone(), head.clone());
        let r = &r;
        async move {
            let out = r
                .herd_in(
                    Some(&rpane),
                    Some(&rid),
                    Some(table.as_bytes()),
                    &[
                        "--json", "item", "verdict", "demo/6", "merge", "--sha", &head, "-m", "ok",
                    ],
                )
                .await;
            assert_eq!(out.code, 0, "{out:?}");
            json_of(&out)["command"]["result"].clone()
        }
    };
    let short = &head[..7];
    let cites = "the proof of \"The widget shows on the home page.\" cites";
    for (proof, why) in [
        // A line past the end of the file.
        (
            "tests/home.rs:40 `widget_shows`",
            format!("{cites} tests/home.rs:40, but tests/home.rs has 20 lines at {short}"),
        ),
        // A file only in the working tree.
        (
            "tests/draft.rs:1",
            format!("{cites} tests/draft.rs:1, but tests/draft.rs is not a file at {short}"),
        ),
        // A test that isn't in the tree.
        (
            "`widget_draft` passes",
            format!("{cites} `widget_draft`, but widget_draft is nowhere in the tree at {short}"),
        ),
    ] {
        let got = verdict(proof).await;
        assert_eq!(
            got,
            json!({"counted": true, "head": head, "verdict": "fix", "downgraded": why}),
            "{proof}"
        );
    }
    // Everything it cites is there: the merge holds.
    let got = verdict("tests/home.rs:5 `widget_shows`").await;
    assert_eq!(got, json!({"counted": true, "head": head}));
    r.shutdown().await;
}

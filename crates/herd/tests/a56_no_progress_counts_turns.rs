//! `[breakers] no_progress` counts finished turns (profile.md section 3, "`[breakers]`"). A
//! turn ends when the worker comes to rest after working. The breaker trips once the worker
//! finished that many turns since its last progress, and herd typed into it in that stretch.
//! Progress is a new commit on the item's branch, read with git in the clone of its
//! repository, or a new head of its pull request.
//!
//! - A commit on the branch starts the count again: herd's nudges then need the whole count
//!   of turns after the commit to trip, and the evidence names the branch.
//! - Turns the owner drives alone never trip, whatever their number: herd typed nothing.

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use herd_protocol::{format_ms, CommandKind, CommandStatus};
use herd_store::model::CommandFilter;
use herdr_client::fake::FakeHerdr;
use herdr_client::AgentStatus;
use serde_json::Value;

const T: Duration = Duration::from_secs(20);
const BRANCH: &str = "example-user/widget";

fn git(dir: &Path, date: Option<&str>, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.args([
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
    .args(args);
    if let Some(d) = date {
        cmd.env("GIT_AUTHOR_DATE", d).env("GIT_COMMITTER_DATE", d);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The clone of example-org/app under the repos root, on `BRANCH`, with one commit made long
/// before the story.
fn clone_on_branch(repos: &Path) -> std::path::PathBuf {
    let repo = repos.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, None, &["init", "-q"]);
    git(&repo, None, &["checkout", "-q", "-b", BRANCH]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, None, &["add", "."]);
    git(
        &repo,
        Some("2026-01-01T00:00:00Z"),
        &["commit", "-q", "--no-verify", "-m", "the app"],
    );
    repo
}

/// herd's breaker cards.
async fn breaker_cards(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised" && e.payload.to_value()["kind"] == "breaker")
        .map(|e| e.payload.to_value())
        .collect()
}

/// The `nudge.continue` commands herd typed into `session`.
async fn nudges(r: &Rig, session: &str) -> usize {
    let f = CommandFilter::of_session(session, CommandKind::NudgeContinue)
        .statuses(&[CommandStatus::Done]);
    r.d()
        .store()
        .read(move |v| v.commands(&f))
        .await
        .unwrap()
        .len()
}

/// The turns `session` finished, as herd recorded them.
async fn turns(r: &Rig, session: &str) -> usize {
    let s = session.to_string();
    r.d()
        .store()
        .read(move |v| v.turns_done_since(&s, 0))
        .await
        .unwrap()
        .len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a56_a_commit_on_the_branch_starts_the_count_of_turns_again() {
    let fake = FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"nudge.continue\"", "auto".into())
            .set(
                "policy.toml",
                "caps.\"nudge.continue\".per_session",
                9i64.into(),
            )
            .set("policy.toml", "breakers.no_progress", 2i64.into())
    })
    .await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(1_500));
    let repo = clone_on_branch(&r.scratch.path().join("repos"));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane, worker, _, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item",
                "set",
                "demo/3b",
                "repo=example-org/app",
                &format!("branch={BRANCH}"),
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");

    // The start's turn ended with nothing new on the branch. The worker commits before herd
    // nudges it: the count starts again at that commit.
    std::fs::write(repo.join("widget.rs"), "fn widget() {}\n").unwrap();
    git(&repo, None, &["add", "."]);
    git(
        &repo,
        None,
        &["commit", "-q", "--no-verify", "-m", "the widget"],
    );
    let at: i64 = git(&repo, None, &["log", "-1", "--format=%ct", BRANCH])
        .parse()
        .unwrap();
    let since = at * 1000 + 999;

    // herd nudges; that turn ends, one turn since the commit. Another nudge follows only once
    // the worker rested a while, so by then the breaker had its look at one turn.
    r.until("a second nudge", T, || async {
        nudges(&r, &worker).await >= 2
    })
    .await;
    assert!(
        breaker_cards(&r).await.is_empty(),
        "one turn since the commit"
    );

    // The second nudge's turn is the second since the commit: it trips.
    r.until("the breaker's card", T, || async {
        !breaker_cards(&r).await.is_empty()
    })
    .await;
    let cards = breaker_cards(&r).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["signal"], "session.no_progress");
    assert_eq!(
        cards[0]["evidence"],
        format!(
            "the worker finished 2 turns since {} with no new commit on {BRANCH}, and herd \
             typed into it",
            format_ms(since)
        )
    );
    assert!(
        turns(&r, &worker).await >= 3,
        "the start's turn and two more"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a56_turns_the_owner_drives_alone_never_trip() {
    let fake = FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "breakers.no_progress", 1i64.into())
    })
    .await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(500));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;

    // The owner works with the worker in its pane: three turns, none of them herd's. herd's
    // nudges wait as suggestions, and nobody takes them.
    for n in 1..=3 {
        r.fake.set_agent_status(&wpane, AgentStatus::Working);
        r.until("the worker working", T, || async {
            r.session(&worker).await.status.as_str() == "working"
        })
        .await;
        r.fake.set_agent_status(&wpane, AgentStatus::Idle);
        r.until("the turn's end", T, || async {
            turns(&r, &worker).await > n
        })
        .await;
    }
    tokio::time::sleep(r.timings.rules_tick * 5).await;
    assert_eq!(nudges(&r, &worker).await, 0);
    assert!(breaker_cards(&r).await.is_empty());
    r.shutdown().await;
}

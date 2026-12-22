//! A judge before `nudge.continue` (profile.md section 6, "The judge"): on the fake herdr with
//! herdd in process, a worker rests without progress and herd asks a fake judge, a script
//! that records what it was given and answers as the test says.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herdr_client::AgentStatus;
use serde_json::Value;

const STUCK: Duration = Duration::from_millis(1500);
const T: Duration = Duration::from_secs(15);

/// The fake judge: appends its standard input as one line to `calls`, then runs `body`.
fn judge_tool(dir: &Path, calls: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("judge.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\nprintf '%s\\n' \"$in\" >> '{}'\n{body}\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// What the judge was given, one call per entry.
fn calls(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

struct Judged {
    r: Rig,
    worker: String,
    wpane: String,
    calls: PathBuf,
}

/// A started rig whose approved `rules.toml` names the fake judge running `body`, and a live
/// worker that rests: its first stretch without progress opens after [`STUCK`].
async fn judged(body: &str, timeout_s: u64) -> Judged {
    judged_at(body, timeout_s, None).await
}

/// [`judged`] with `nudge.continue` at `nudge` in the approved `policy.toml`.
async fn judged_at(body: &str, timeout_s: u64, nudge: Option<&str>) -> Judged {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        let b = b.set("policy.toml", "levels.\"session.start\"", "click".into());
        match nudge {
            Some(l) => b.set("policy.toml", "levels.\"nudge.continue\"", l.into()),
            None => b,
        }
    })
    .await;
    let calls = r.scratch.path().join("judge.calls");
    let tool = judge_tool(r.scratch.path(), &calls, body);
    std::fs::write(
        r.home.home.profile_dir().join("rules.toml"),
        format!(
            "schema = 0\n[judge]\nargv = [\"{}\"]\ntimeout_s = {timeout_s}\n",
            tool.display()
        ),
    )
    .unwrap();
    r.timings.idle_stuck_override = Some(STUCK);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    Judged {
        r,
        worker,
        wpane,
        calls,
    }
}

/// The `session.judged` payloads about `worker`, oldest first.
async fn answers(r: &Rig, worker: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.judged" && e.session_id.as_deref() == Some(worker))
        .map(|e| e.payload.to_value())
        .collect()
}

async fn wait_answers(r: &Rig, worker: &str, n: usize) -> Vec<Value> {
    r.until("the judge's answer", T, || async {
        answers(r, worker).await.len() >= n
    })
    .await;
    answers(r, worker).await
}

/// The `nudge.continue` commands herd filed.
async fn nudges(r: &Rig) -> Vec<herd_store::model::Command> {
    r.d()
        .store()
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "nudge.continue")
        .collect()
}

/// A few rule passes, for anything that should not happen.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1000)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_done_is_recorded_and_herd_stays_quiet_once_per_stretch() {
    // The judge gets the last turn of the worker that rests, once for the stretch, and says
    // it is done: no nudge, the session isn't touched. Before, herd nudged every resting
    // worker, finished or not.
    let j = judged(
        r#"echo '```json'; echo '{"verdict":"done","reason":"the draft PR is open"}'; echo '```'"#,
        10,
    )
    .await;
    let (r, worker) = (&j.r, &j.worker);
    let a = wait_answers(r, worker, 1).await;
    assert_eq!(a[0]["verdict"], "done", "{a:?}");
    assert_eq!(a[0]["reason"], "the draft PR is open");
    assert!(a[0].get("error").is_none(), "{a:?}");
    let input = calls(&j.calls);
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["session"], worker.as_str());
    assert_eq!(input[0]["item"], "demo/3b");
    assert_eq!(input[0]["state"], "running");
    assert_eq!(input[0]["role"], "worker");
    // The worker reported no milestone: the judge is told how long since herd started it.
    let since = input[0]["since_milestone"].as_str().unwrap();
    assert!(
        since.ends_with(" since it started, with no milestone yet"),
        "{since:?}"
    );
    let turn = input[0]["last_turn"].as_str().unwrap();
    assert!(!turn.is_empty() && turn.len() <= 4096, "{turn:?}");
    settle().await;
    assert!(nudges(r).await.is_empty(), "done: no nudge");
    assert!(r.session(worker).await.status.is_resting());
    assert_eq!(calls(&j.calls).len(), 1, "one call for the stretch");

    // A restart doesn't ask about the same stretch again.
    let mut j = j;
    j.r.shutdown().await;
    j.r.start().await;
    j.r.wait_connected().await;
    settle().await;
    let (r, worker) = (&j.r, &j.worker);
    assert_eq!(calls(&j.calls).len(), 1, "the stretch was answered before");
    assert!(nudges(r).await.is_empty());

    // A finished turn ends the stretch; the next one is asked about once more.
    r.fake.set_agent_status(&j.wpane, AgentStatus::Working);
    r.until("working", T, || async {
        r.session(worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&j.wpane, AgentStatus::Idle);
    let a = wait_answers(r, worker, 2).await;
    assert_eq!(a.len(), 2);
    assert_ne!(a[0]["incident"], a[1]["incident"]);
    settle().await;
    assert_eq!(calls(&j.calls).len(), 2);
    assert!(nudges(r).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_continue_files_the_one_nudge() {
    let j = judged(
        r#"echo '{"verdict":"continue","reason":"tests are still to write"}'"#,
        10,
    )
    .await;
    let (r, worker) = (&j.r, &j.worker);
    let a = wait_answers(r, worker, 1).await;
    assert_eq!(a[0]["verdict"], "continue");
    r.until("the nudge", T, || async { nudges(r).await.len() == 1 })
        .await;
    settle().await;
    let n = nudges(r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    let p = n[0].params.to_value();
    assert_eq!(p["session"], worker.as_str());
    assert_eq!(p["incident"], a[0]["incident"]);
    assert_eq!(calls(&j.calls).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_needs_user_raises_what_herd_ask_raises() {
    let j = judged(
        r#"echo '{"verdict":"needs_user","reason":"it asks which API to call"}'"#,
        10,
    )
    .await;
    let (r, worker) = (&j.r, &j.worker);
    wait_answers(r, worker, 1).await;
    r.until("blocked", T, || async {
        r.session(worker).await.status.as_str() == "blocked"
    })
    .await;
    let s = r.session(worker).await;
    assert_eq!(s.blocked_kind.map(|k| k.as_str()), Some("question"));
    assert_eq!(
        s.blocked_text.as_deref(),
        Some("herd's judge: it asks which API to call")
    );
    let w = worker.clone();
    let blocked = r
        .d()
        .store()
        .read(move |v| v.open_blocked(&w))
        .await
        .unwrap()
        .expect("an open session.blocked");
    assert_eq!(blocked.source, "ask", "the same attention as herd ask");
    settle().await;
    assert!(nudges(r).await.is_empty(), "needs_user: no nudge");
    // herdr still says idle: the question holds until the session works again.
    assert_eq!(r.session(worker).await.status.as_str(), "blocked");
    assert_eq!(calls(&j.calls).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_blocked_is_recorded_and_herd_stays_quiet() {
    let j = judged(
        r#"echo '{"verdict":"blocked","reason":"the test database is down"}'"#,
        10,
    )
    .await;
    let (r, worker) = (&j.r, &j.worker);
    let a = wait_answers(r, worker, 1).await;
    assert_eq!(a[0]["verdict"], "blocked");
    settle().await;
    assert!(nudges(r).await.is_empty(), "blocked: no nudge");
    assert!(r.session(worker).await.status.is_resting());
    assert_eq!(calls(&j.calls).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_no_judge_call_while_nudges_are_off() {
    // With `nudge.continue` off, no nudge can be sent, so asking the judge would only cost a
    // call: the stretch opens and the judge isn't run.
    let j = judged_at(
        r#"echo '{"verdict":"needs_user","reason":"should not be asked"}'"#,
        10,
        Some("off"),
    )
    .await;
    let (r, worker) = (&j.r, &j.worker);
    let stuck = || async {
        let w = worker.clone();
        r.d()
            .store()
            .read(move |v| v.incidents_of(None, Some(&w)))
            .await
            .unwrap()
            .into_iter()
            .filter(|i| i.kind == "session.idle_stuck")
            .count()
    };
    r.until("the stuck stretch", T, || async { stuck().await == 1 })
        .await;
    settle().await;
    assert!(calls(&j.calls).is_empty(), "the judge wasn't run");
    assert!(answers(r, worker).await.is_empty());
    assert!(r.session(worker).await.status.is_resting(), "not blocked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_a_judge_past_its_timeout_falls_back_to_one_nudge() {
    let j = judged("sleep 30", 1).await;
    let (r, worker) = (&j.r, &j.worker);
    let a = wait_answers(r, worker, 1).await;
    assert_eq!(a[0]["verdict"], Value::Null, "{a:?}");
    assert_eq!(a[0]["error"], "timeout");
    r.until("the nudge", T, || async { nudges(r).await.len() == 1 })
        .await;
    settle().await;
    assert_eq!(nudges(r).await.len(), 1, "one nudge, not a storm");
    assert_eq!(calls(&j.calls).len(), 1, "the judge isn't asked again");
    let notices: Vec<String> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "judge")
        .map(|p| p["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("killed after 1 s"), "{notices:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a20_a_malformed_answer_falls_back_to_one_nudge() {
    let j = judged("echo 'It looks finished to me.'", 10).await;
    let (r, worker) = (&j.r, &j.worker);
    let a = wait_answers(r, worker, 1).await;
    assert_eq!(a[0]["verdict"], Value::Null, "{a:?}");
    assert_eq!(a[0]["error"], "malformed");
    r.until("the nudge", T, || async { nudges(r).await.len() == 1 })
        .await;
    settle().await;
    assert_eq!(nudges(r).await.len(), 1, "one nudge, not a storm");
    assert_eq!(calls(&j.calls).len(), 1);
}

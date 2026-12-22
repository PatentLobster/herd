//! Two loose ends of hooks instead of keystrokes (harness.md section 5 and section 4), on the
//! fake herdr with herdd in process:
//!
//! - A reply that waits while a Claude session works goes in through the stop hook when the
//!   turn ends, also in a turn herd's waiter woke, where Claude's `Stop` payload says
//!   `stop_hook_active`. herd's waiter, started by the same stop, takes nothing meanwhile,
//!   and herd never blocks two stops in a row.
//! - The first prompt sends the agent to `herd contract`, and the contract keeps it out of
//!   herd's home: the two agree.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_store::model::Command;
use herd_testkit::{CleanCommand, Output};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const FIRST: &str = "Run the slow integration tests.";
const SECOND: &str = "Then update the changelog.";
const THIRD: &str = "Then open the pull request.";
const NO_HOME: &str = "Never read or write in the herd home directory.";
const RUN_CONTRACT: &str = "Run `herd contract` and follow it. ";

/// The payload Claude Code gives its `Stop` hooks.
fn stop_payload(harness_session: &str, stop_hook_active: bool) -> Vec<u8> {
    json!({
        "session_id": harness_session,
        "transcript_path": "/home/user/.claude/projects/demo/t.jsonl",
        "cwd": "/home/user/src/demo",
        "permission_mode": "default",
        "hook_event_name": "Stop",
        "stop_hook_active": stop_hook_active,
        "last_assistant_message": "The tests pass."
    })
    .to_string()
    .into_bytes()
}

/// herd's waiter as Claude Code runs it in the background (`asyncRewake`).
struct Waiter(tokio::task::JoinHandle<Output>);

impl Waiter {
    fn start(r: &Rig, pane: &str, session: &str, payload: &[u8]) -> Waiter {
        let bin = herd_bin();
        let c = CleanCommand::new(&bin, &r.home.home)
            .path_prepend(bin.parent().unwrap())
            .pane(pane)
            .herd_session(session)
            .stdin(payload)
            .timeout(T);
        Waiter(tokio::task::spawn_blocking(move || {
            c.run(&["hook", "claude", "wait"])
        }))
    }

    fn running(&self) -> bool {
        !self.0.is_finished()
    }

    async fn exit(self) -> (i32, String, String) {
        let out = self.0.await.unwrap();
        (out.code, out.stdout, out.stderr)
    }
}

/// `herd hook claude stop` in the session's pane, as Claude Code runs it at a stop.
async fn stop_hook(r: &Rig, pane: &str, session: &str, hs: &str, active: bool) -> Output {
    let out = r
        .herd_in(
            Some(pane),
            Some(session),
            Some(&stop_payload(hs, active)),
            &["hook", "claude", "stop"],
        )
        .await;
    assert_eq!(out.code, 0, "the stop hook exits 0: {out:?}");
    out
}

/// The owner's reply to `session` from the board; its status at submit.
async fn reply(r: &mut Rig, id: &str, session: &str, text: &str) -> String {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "pane.reply", "params": {"session": session, "text": text}}),
        )
        .await;
    v["result"]["command"]["status"]
        .as_str()
        .unwrap_or_else(|| panic!("reply {id}: {v}"))
        .to_string()
}

async fn delivery(r: &mut Rig, session: &str) -> Value {
    let v = r.rpc("sessions.list", json!({})).await;
    v["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == session)
        .map(|s| s["delivery"].clone())
        .unwrap_or_else(|| panic!("{session} not listed: {v}"))
}

async fn until_delivery(r: &mut Rig, session: &str, want: &str) {
    let deadline = Instant::now() + T;
    while delivery(r, session).await != want {
        assert!(Instant::now() < deadline, "delivery never {want}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn ended(r: &Rig, id: &str) -> Command {
    r.wait_status(id, &["done", "failed", "unknown", "refused", "expired"], T)
        .await
}

fn result_of(c: &Command) -> Value {
    c.result
        .as_ref()
        .map(|r| r.to_value())
        .unwrap_or(Value::Null)
}

/// The texts herd typed into `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a43_a_reply_waiting_when_a_woken_turn_ends_goes_through_the_stop_hook() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let s = r.session(&worker).await;
    let name = s.name.clone().unwrap();
    let hs = s.harness_session_id.clone().unwrap();

    // The first turn ends: the stop hook has nothing, and herd's waiter starts.
    let out = stop_hook(&r, &wpane, &worker, &hs, false).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    let waiter = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, false));
    until_delivery(&mut r, &worker, "hook").await;

    // A reply wakes the resting session through the waiter.
    let one = "c_a43wokenreply00001";
    assert_eq!(reply(&mut r, one, &worker, FIRST).await, "approved");
    let (code, _, err) = waiter.exit().await;
    assert_eq!((code, err.trim()), (2, FIRST));
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    let c = ended(&r, one).await;
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "wait"})
    );

    // While the woken turn runs, a second reply waits.
    let two = "c_a43wokenreply00002";
    assert_eq!(reply(&mut r, two, &worker, SECOND).await, "approved");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.command(two).await.status.as_str(), "approved");

    // The turn ends. Claude starts both Stop hooks at once, and herdr says `working` until
    // they are done. Here the waiter reaches herdd first: it takes nothing from a session
    // that doesn't rest.
    let next = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, true));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(next.running(), "the waiter took nothing");
    assert_eq!(r.command(two).await.status.as_str(), "approved");

    // The stop hook blocks the stop with the reply. Claude says `stop_hook_active`, since the
    // waiter that woke this turn is a Stop hook; herd's stop hook didn't block the last stop,
    // so it gives the reply: no rest and no wake in between.
    let out = stop_hook(&r, &wpane, &worker, &hs, true).await;
    let v: Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"));
    assert_eq!(v, json!({"decision": "block", "reason": SECOND}));
    let c = ended(&r, two).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "stop"})
    );
    assert!(next.running(), "the waiter still has nothing");

    // Claude goes on with it, and a third reply waits. At the next stop herd gives nothing,
    // since its stop hook blocked the last one: never two stops in a row.
    let three = "c_a43wokenreply00003";
    assert_eq!(reply(&mut r, three, &worker, THIRD).await, "approved");
    let out = stop_hook(&r, &wpane, &worker, &hs, true).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    let last = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, true));
    let (code, out, err) = next.exit().await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(r.command(three).await.status.as_str(), "approved");

    // Claude rests: the third reply goes to the new waiter.
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    let (code, _, err) = last.exit().await;
    assert_eq!((code, err.trim()), (2, THIRD));
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    let c = ended(&r, three).await;
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "wait"})
    );

    // Nothing was typed.
    assert!(prompts_to(&r, &name)
        .iter()
        .all(|t| t != FIRST && t != SECOND && t != THIRD));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a43_the_first_prompt_sends_the_agent_to_herd_contract_and_never_into_herds_home() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let home = r.home.home.root();
    let home = std::fs::canonicalize(&home).unwrap_or(home);
    for (sid, pane) in [(&planner, &ppane), (&worker, &wpane)] {
        let s = r.session(sid).await;
        let name = s.name.clone().unwrap();

        // The first prompt herd typed names no path in herd's home.
        let typed = prompts_to(&r, &name);
        let first = typed
            .first()
            .unwrap_or_else(|| panic!("{name}: nothing typed"));
        assert!(first.starts_with(RUN_CONTRACT), "{name}: {first}");
        for p in [path_str(&home), path_str(&r.home.home.root())] {
            assert!(!first.contains(&p), "{name}: {first}");
        }
        assert!(!first.contains("state/contracts"), "{name}: {first}");

        // The contract keeps the agent out of herd's home, and `herd contract` in the pane
        // prints it.
        let file = std::fs::read_to_string(r.home.home.contract_file(sid)).unwrap();
        assert!(file.contains(NO_HOME), "{name}: {file}");
        let out = r.herd(Some(pane), Some(sid), &["contract"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.stdout, file);
    }
}

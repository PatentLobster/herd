//! Hooks instead of keystrokes (harness.md section 5, "Hooks instead of keystrokes"): on the
//! fake herdr with herdd in process, herd's messages to a Claude session go through its
//! `Stop` hooks, run here as Claude Code runs them, and are not typed. The stop hook never
//! keeps a session going stop after stop; without a hook the message is typed through the
//! composer checks as before; a session the owner holds gets neither; the board says which.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_store::model::Command;
use herd_testkit::{CleanCommand, Output};
use herdr_client::fake::FakeHerdr;
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const REPLY: &str = "Use the staging config for the widget tests.";
const SECOND: &str = "Then update the changelog.";
const NOTE: &str = "I fixed the config by hand. Run the tests again.";

/// The payload Claude Code gives its `Stop` hooks.
fn stop_payload(harness_session: &str, stop_hook_active: bool) -> Vec<u8> {
    json!({
        "session_id": harness_session,
        "transcript_path": "/home/user/.claude/projects/demo/t.jsonl",
        "cwd": "/home/user/src/demo",
        "permission_mode": "default",
        "hook_event_name": "Stop",
        "stop_hook_active": stop_hook_active,
        "last_assistant_message": "The widget is in."
    })
    .to_string()
    .into_bytes()
}

/// herd's waiter as Claude Code runs it in the background (`asyncRewake`): `herd hook claude
/// wait` in the session's pane, with the `Stop` payload on stdin, killed after [`T`].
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

    /// Waits for the waiter to exit: its exit code, and what it printed on stdout and stderr.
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

/// The texts herd typed into `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// `cmd.submit` by the owner on the web.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

/// The owner's reply to `session` from the board; returns its status at submit (`approved`
/// and run at once, or `refused`).
async fn reply(r: &mut Rig, id: &str, session: &str, text: &str) -> String {
    let v = owner_submit(
        r,
        id,
        "pane.reply",
        json!({"session": session, "text": text}),
    )
    .await;
    v["result"]["command"]["status"]
        .as_str()
        .unwrap_or_else(|| panic!("reply {id}: {v}"))
        .to_string()
}

/// The session as `sessions.list` shows it to the board.
async fn listed(r: &mut Rig, session: &str) -> Value {
    let v = r.rpc("sessions.list", json!({})).await;
    v["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == session)
        .cloned()
        .unwrap_or_else(|| panic!("{session} not listed: {v}"))
}

/// Waits until the board shows `want` as the session's delivery.
async fn until_delivery(r: &mut Rig, session: &str, want: &str) {
    let deadline = Instant::now() + T;
    loop {
        let s = listed(r, session).await;
        if s["delivery"] == want {
            return;
        }
        assert!(Instant::now() < deadline, "delivery never {want}: {s}");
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

/// The pane's screen on the fake.
fn screen(r: &Rig, pane: &str) -> String {
    r.fake
        .with_model(|m| m.screen(pane).map(str::to_string))
        .unwrap_or_default()
}

fn plugin_hooks(r: &Rig) -> Value {
    let p = r
        .home
        .home
        .integration_dir("claude")
        .join("hooks/hooks.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a33_a_reply_to_a_resting_claude_session_goes_to_its_waiter_and_is_not_typed() {
    let mut r = Rig::ready().await;
    let (planner, _, worker, wpane, _) = r.worker().await;
    let s = r.session(&worker).await;
    let name = s.name.clone().unwrap();
    let hs = s.harness_session_id.clone().expect("a preassigned id");

    // herd's plugin registers its two Stop hooks: the stop hook, and the waiter in the
    // background with asyncRewake.
    let stop = &plugin_hooks(&r)["hooks"]["Stop"][0]["hooks"];
    assert!(stop[0]["command"]
        .as_str()
        .unwrap()
        .ends_with("hook claude stop"));
    assert!(stop[1]["command"]
        .as_str()
        .unwrap()
        .ends_with("hook claude wait"));
    assert_eq!(stop[1]["asyncRewake"], true);

    // No hook has asked yet: the board says herd types.
    assert_eq!(listed(&mut r, &worker).await["delivery"], "keys");
    assert_eq!(listed(&mut r, &planner).await["delivery"], "keys");

    // The worker's turn ended: Claude ran the stop hook, which had nothing to give, and
    // started herd's waiter.
    let out = stop_hook(&r, &wpane, &worker, &hs, false).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    let first = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, false));
    until_delivery(&mut r, &worker, "hook").await;
    // A later waiter of the session takes over; the first exits 0 with nothing.
    let waiter = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, false));
    let (code, out, err) = first.exit().await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert!(waiter.running());
    assert_eq!(listed(&mut r, &worker).await["delivery"], "hook");

    // The owner has a draft in the worker's input box, which holds anything herd types.
    let draft = sample("idle-unsent");
    r.fake.with_model(|m| m.set_screen(&wpane, &draft));

    // The owner's reply from the board goes to the waiter, which prints it and exits 2.
    let id = "c_a33waitreply000001";
    assert_eq!(reply(&mut r, id, &worker, REPLY).await, "approved");
    let (code, out, err) = waiter.exit().await;
    assert_eq!(code, 2, "exit 2 wakes the session: {err}");
    assert_eq!(err.trim(), REPLY);
    assert!(out.is_empty());
    // Claude wakes with it.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "wait"})
    );

    // Nothing was typed, the draft is as it was, and the pane is not marked dirty.
    assert!(prompts_to(&r, &name).iter().all(|t| t != REPLY));
    assert_eq!(screen(&r, &wpane), draft);
    let s = r.session(&worker).await;
    assert!(!s.composer_dirty);
    assert_eq!(s.status.as_str(), "working");
    // While it works, its stop hook takes herd's next message.
    assert_eq!(listed(&mut r, &worker).await["delivery"], "hook");

    // The turn ends and no waiter is connected: herd types again.
    r.fake.with_model(|m| m.set_screen(&wpane, &idle_screen()));
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    until_delivery(&mut r, &worker, "keys").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a33_the_stop_hook_blocks_one_stop_with_a_message_and_never_loops() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let s = r.session(&worker).await;
    let name = s.name.clone().unwrap();
    let hs = s.harness_session_id.clone().unwrap();

    // A turn runs; the owner's two replies wait for it to end.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("the worker works", T, || async {
        !r.session(&worker).await.status.is_resting()
    })
    .await;
    let (one, two) = ("c_a33stopreply000001", "c_a33stopreply000002");
    assert_eq!(reply(&mut r, one, &worker, REPLY).await, "approved");
    assert_eq!(reply(&mut r, two, &worker, SECOND).await, "approved");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.command(one).await.status.as_str(), "approved");

    // Claude stops: the stop hook blocks the stop with the older reply.
    let out = stop_hook(&r, &wpane, &worker, &hs, false).await;
    let v: Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"));
    assert_eq!(v, json!({"decision": "block", "reason": REPLY}));
    let c = ended(&r, one).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "stop"})
    );

    // Claude goes on and stops again, with stop_hook_active: the hook asks herdd, which
    // gives nothing after a stop herd blocked, though the second reply waits.
    let out = stop_hook(&r, &wpane, &worker, &hs, true).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(r.command(two).await.status.as_str(), "approved");
    assert!(prompts_to(&r, &name)
        .iter()
        .all(|t| t != REPLY && t != SECOND));

    // The session rests with no waiter: the second reply is typed, through the composer
    // checks, as without hooks.
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    let c = ended(&r, two).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c), json!({"session": worker, "typed": true}));
    assert_eq!(prompts_to(&r, &name).last().unwrap(), SECOND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a33_a_harness_without_a_way_in_is_typed_after_the_composer_checks_as_before() {
    // The same Claude, with a manifest that says `deliver = "keys"`.
    let fake = FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_with(fake).await;
    let p = r.home.home.profile_dir().join("harness/claude.toml");
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("deliver = \"hook\""));
    std::fs::write(&p, text.replace("deliver = \"hook\"", "deliver = \"keys\"")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let s = r.session(&worker).await;
    let name = s.name.clone().unwrap();
    let hs = s.harness_session_id.clone().unwrap();

    // The plugin registers no Stop hook, and one run anyway gets nothing.
    assert!(plugin_hooks(&r)["hooks"].get("Stop").is_none());
    let out = stop_hook(&r, &wpane, &worker, &hs, false).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    let waiter = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, false));
    let (code, out, err) = waiter.exit().await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(listed(&mut r, &worker).await["delivery"], "keys");

    // A draft in the input box holds the reply: nothing is typed over it.
    r.fake
        .with_model(|m| m.set_screen(&wpane, &sample("idle-unsent")));
    let id = "c_a33keysreply000001";
    assert_eq!(reply(&mut r, id, &worker, REPLY).await, "approved");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(r.command(id).await.status.as_str(), "approved");
    assert!(prompts_to(&r, &name).iter().all(|t| t != REPLY));

    // The input box empties: the reply is typed, once.
    r.fake.with_model(|m| m.set_screen(&wpane, &idle_screen()));
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c), json!({"session": worker, "typed": true}));
    assert_eq!(
        prompts_to(&r, &name)
            .iter()
            .filter(|t| t.as_str() == REPLY)
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a33_a_session_the_owner_holds_gets_neither_hooks_nor_keys() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let s = r.session(&worker).await;
    let name = s.name.clone().unwrap();
    let hs = s.harness_session_id.clone().unwrap();
    let waiter = Waiter::start(&r, &wpane, &worker, &stop_payload(&hs, false));
    until_delivery(&mut r, &worker, "hook").await;
    let typed_before = prompts_to(&r, &name).len();

    // The owner takes the worker over.
    let v = owner_submit(
        &mut r,
        "c_a33takeover0000001",
        "session.take_over",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(listed(&mut r, &worker).await["guard"]["mode"], "held");

    // A reply for it is refused: the waiter gets nothing, the stop hook gives nothing, and
    // nothing is typed.
    let id = "c_a33heldreply000001";
    assert_eq!(reply(&mut r, id, &worker, REPLY).await, "refused");
    assert_eq!(r.command(id).await.reason.as_deref(), Some("held"));
    let out = stop_hook(&r, &wpane, &worker, &hs, false).await;
    assert!(out.stdout.is_empty(), "{out:?}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(waiter.running(), "the waiter got nothing");
    assert_eq!(prompts_to(&r, &name).len(), typed_before);

    // The owner hands it back with a note: the note, and only the note, goes to the waiter.
    let v = owner_submit(
        &mut r,
        "c_a33handback0000001",
        "session.hand_back",
        json!({"session": worker, "note": NOTE}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let back = r.command("c_a33handback0000001").await;
    let note = result_of(&back)["reply"].as_str().unwrap().to_string();
    let (code, _, err) = waiter.exit().await;
    assert_eq!(code, 2, "{err}");
    assert_eq!(err.trim(), NOTE);
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    let c = ended(&r, &note).await;
    assert_eq!(
        result_of(&c),
        json!({"session": worker, "typed": false, "hook": "wait"})
    );
    assert_eq!(prompts_to(&r, &name).len(), typed_before);
}

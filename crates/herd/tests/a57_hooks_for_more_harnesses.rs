//! Hooks instead of keystrokes beyond Claude Code (harness.md section 5, "Hooks instead of
//! keystrokes"): on the fake herdr with herdd in process, a Pi session takes herd's messages
//! through the waiter herd's Pi extension runs (`herd hook pi wait`, run here as the
//! extension runs it), once and without a keystroke, while the owner's draft stays in the
//! input box. Without a waiter, or with a manifest that says `deliver = "keys"`, the message
//! is typed through the composer checks as before. Codex and Cursor have no way in and are
//! typed.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_composer::ReadKind;
use herd_store::model::Command;
use herd_testkit::{CleanCommand, Output};
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const MODEL: &str = "openai/gpt-5.6-luna";
const REPLY: &str = "Use the staging config for the widget tests.";
/// How the example profile's `nudge.continue` begins.
const NUDGE_TEXT: &str = "Continue with ";

fn pi_idle() -> String {
    herd_composer::samples::screen("pi", "1.6.1", "idle_empty", ReadKind::VisibleAnsi)
        .expect("Pi idle sample")
        .to_string()
}

/// Pi's idle screen with the owner's unsent text in its input box.
fn pi_draft() -> String {
    let idle = pi_idle();
    let cursor = "\x1b[0m\x1b[7m \x1b[0m";
    assert!(
        idle.contains(cursor),
        "the idle sample has no empty input line"
    );
    idle.replacen(cursor, "\x1b[0mfix the flaky test\x1b[7m \x1b[0m", 1)
}

/// A rig whose workers may run Pi unattended, with a plan `demo` and items `demo/p1` and
/// `demo/p2`. `keys`: the Pi manifest in the profile says `deliver = "keys"`.
async fn pi_rig(keys: bool) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(pi_idle()),
            session: None,
        },
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(300),
        then: AgentStatus::Idle,
        screen_after: Some(pi_idle()),
    });
    // herdr 0.9.5 reads Pi's argv0 and no argv: its node process renames itself.
    fake.with_model(|m| m.hide_argv("pi"));
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("profile.toml", "roles.worker.allow.pi", "unattended".into())
            .set("profile.toml", "roles.worker.models.pi", MODEL.into())
    })
    .await;
    if keys {
        let text = herd_profile::harness::builtin_text("pi").unwrap();
        assert!(text.contains("\ndeliver = \"hook\""));
        let p = r.home.home.profile_dir().join("harness/pi.toml");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            text.replace("\ndeliver = \"hook\"", "\ndeliver = \"keys\""),
        )
        .unwrap();
    }
    r.versions.set("pi", "1.6.1");
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo"],
        )
        .await;
    assert_eq!(out.code, 0, "register: {out:?}");
    for key in ["p1", "p2"] {
        let out = r
            .herd(
                None,
                None,
                &["item", "add", "demo", key, "--title", "W", "--kind", "task"],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
    }
    r
}

/// `herd spawn demo/<key> --harness pi --perm unattended`, approved; returns (session, pane,
/// Pi's own session id).
async fn spawn_pi(r: &mut Rig, key: &str) -> (String, String, String) {
    let item = format!("demo/{key}");
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "spawn",
                &item,
                "--harness",
                "pi",
                "--perm",
                "unattended",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "Pi start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    r.until("the first turn rests", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    (
        sid,
        s.pane_id.unwrap(),
        s.harness_session_id.expect("a preassigned id"),
    )
}

/// herd's waiter as herd's Pi extension runs it: `herd hook pi wait` in the session's pane,
/// with the extension's payload on stdin, killed after `timeout`.
struct Waiter(tokio::task::JoinHandle<Output>);

impl Waiter {
    fn start(r: &Rig, pane: &str, session: &str, pi_session: &str, timeout: Duration) -> Waiter {
        let bin = herd_bin();
        let payload = json!({"hook_event_name": "wait", "session_id": pi_session}).to_string();
        let c = CleanCommand::new(&bin, &r.home.home)
            .path_prepend(bin.parent().unwrap())
            .pane(pane)
            .herd_session(session)
            .stdin(payload.as_bytes())
            .timeout(timeout);
        Waiter(tokio::task::spawn_blocking(move || {
            c.run(&["hook", "pi", "wait"])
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

/// The texts herd typed into `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The owner's reply to `session` from the board; returns its status at submit.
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

fn screen(r: &Rig, pane: &str) -> String {
    r.fake
        .with_model(|m| m.screen(pane).map(str::to_string))
        .unwrap_or_default()
}

fn herd_json(r: &Rig) -> Value {
    let p = r.home.home.integration_dir("pi").join("herd.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a57_a_reply_to_a_resting_pi_session_goes_to_its_waiter_once_and_is_not_typed() {
    let mut r = pi_rig(false).await;
    let (sid, pane, hs) = spawn_pi(&mut r, "p1").await;
    let name = r.session(&sid).await.name.unwrap();

    // herd.json tells the extension to run herd's waiter. Until it does, herd types.
    assert_eq!(herd_json(&r)["deliver"], "hook");
    assert_eq!(listed(&mut r, &sid).await["delivery"], "keys");
    let typed_before = prompts_to(&r, &name).len();

    // The extension's waiter asks; the board says messages go by hook.
    let first = Waiter::start(&r, &pane, &sid, &hs, T);
    until_delivery(&mut r, &sid, "hook").await;
    // A later waiter of the session takes over; the first exits 0 with nothing.
    let waiter = Waiter::start(&r, &pane, &sid, &hs, T);
    let (code, out, err) = first.exit().await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert!(waiter.running());

    // The owner has a draft in Pi's input box, which holds anything herd types.
    r.fake.with_model(|m| m.set_screen(&pane, &pi_draft()));

    // The reply goes to the waiter, which prints it for the extension and exits 0.
    let id = "c_a57pireply00000001";
    assert_eq!(reply(&mut r, id, &sid, REPLY).await, "approved");
    let (code, out, err) = waiter.exit().await;
    assert_eq!(code, 0, "{err}");
    assert!(err.is_empty(), "{err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(v, json!({"text": REPLY}));
    // The extension gives it to Pi, which starts a run.
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        result_of(&c),
        json!({"session": sid, "typed": false, "hook": "wait"})
    );

    // Nothing was typed, the draft is as it was, and the pane is not marked dirty.
    assert_eq!(prompts_to(&r, &name).len(), typed_before);
    assert_eq!(screen(&r, &pane), pi_draft());
    let s = r.session(&sid).await;
    assert!(!s.composer_dirty);
    assert_eq!(s.status.as_str(), "working");

    // Once: the run ends and the next waiter gets nothing more, and nothing is typed.
    r.fake.set_agent_status(&pane, AgentStatus::Idle);
    let next = Waiter::start(&r, &pane, &sid, &hs, T);
    until_delivery(&mut r, &sid, "hook").await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(next.running(), "the next waiter got nothing");
    assert_eq!(prompts_to(&r, &name).len(), typed_before);
    assert_eq!(r.command(id).await.status.as_str(), "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a57_b_a_message_for_a_working_pi_session_waits_for_the_rest_then_goes_to_the_waiter() {
    let mut r = pi_rig(false).await;
    let (sid, pane, hs) = spawn_pi(&mut r, "p1").await;
    let name = r.session(&sid).await.name.unwrap();
    let typed_before = prompts_to(&r, &name).len();
    let waiter = Waiter::start(&r, &pane, &sid, &hs, T);
    until_delivery(&mut r, &sid, "hook").await;

    // A run is going: a nudge waits for it, and the waiter gets nothing meanwhile.
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("the worker works", T, || async {
        !r.session(&sid).await.status.is_resting()
    })
    .await;
    let id = "c_a57pinudge00000001";
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "nudge.continue", "params": {"session": sid}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(r.command(id).await.status.as_str(), "approved");
    assert!(waiter.running());

    // The run ends: the nudge goes to the waiter, never typed.
    r.fake.set_agent_status(&pane, AgentStatus::Idle);
    let (code, out, _) = waiter.exit().await;
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let text = v["text"].as_str().unwrap().to_string();
    assert!(text.starts_with(NUDGE_TEXT), "{text}");
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        result_of(&c),
        json!({"session": sid, "typed": false, "hook": "wait"})
    );
    assert_eq!(prompts_to(&r, &name).len(), typed_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a57_c_with_no_waiter_a_pi_reply_is_typed_after_the_composer_checks() {
    let mut r = pi_rig(false).await;
    let (sid, pane, hs) = spawn_pi(&mut r, "p1").await;
    let name = r.session(&sid).await.name.unwrap();

    // A waiter came and went (the extension stopped, say): herd types again.
    let gone = Waiter::start(&r, &pane, &sid, &hs, Duration::from_millis(1500));
    until_delivery(&mut r, &sid, "hook").await;
    let _ = gone.exit().await;
    until_delivery(&mut r, &sid, "keys").await;

    // A draft in the input box holds the reply: nothing is typed over it.
    r.fake.with_model(|m| m.set_screen(&pane, &pi_draft()));
    let id = "c_a57pityped0000001";
    assert_eq!(reply(&mut r, id, &sid, REPLY).await, "approved");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(r.command(id).await.status.as_str(), "approved");
    assert!(prompts_to(&r, &name).iter().all(|t| t != REPLY));

    // The input box empties: the reply is typed, once.
    r.fake.with_model(|m| m.set_screen(&pane, &pi_idle()));
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c), json!({"session": sid, "typed": true}));
    assert_eq!(
        prompts_to(&r, &name)
            .iter()
            .filter(|t| t.as_str() == REPLY)
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a57_d_a_pi_manifest_that_says_keys_runs_no_waiter_and_types() {
    let mut r = pi_rig(true).await;
    let (sid, pane, hs) = spawn_pi(&mut r, "p1").await;
    let name = r.session(&sid).await.name.unwrap();

    // herd.json says typed, so the extension runs no waiter; one run anyway gets nothing.
    assert_eq!(herd_json(&r)["deliver"], "keys");
    let waiter = Waiter::start(&r, &pane, &sid, &hs, T);
    let (code, out, err) = waiter.exit().await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(listed(&mut r, &sid).await["delivery"], "keys");

    let id = "c_a57pikeys00000001";
    assert_eq!(reply(&mut r, id, &sid, REPLY).await, "approved");
    let c = ended(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c), json!({"session": sid, "typed": true}));
    assert_eq!(
        prompts_to(&r, &name)
            .iter()
            .filter(|t| t.as_str() == REPLY)
            .count(),
        1
    );
}

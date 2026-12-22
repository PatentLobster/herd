//! Cursor starts, takes its first prompt and closes on the fake herdr, the way herdr 0.9.5 ran
//! Cursor's `cursor-agent` 2026.09.02-c22c1a3 in a live run on 29 Nov:
//! herdr types `cursor-agent` for kind `cursor`, the pane's process is the launcher's `node`
//! with `--use-system-ca` and its script before herd's arguments, and herdr lists the agent
//! with herd's name and no kind for a moment while it starts and again after `/quit`. The
//! screens are real captures (herd-composer's Cursor fixture).

mod common;

use std::time::Duration;

use common::*;
use herdr_client::fake::{FakeHerdr, KindLag, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::Value;

const FIXTURE: &str =
    include_str!("../../herd-composer/tests/fixtures/cursor-2026.09.02-c22c1a3.jsonl");
const VERSION: &str = "2026.09.02-c22c1a3";

/// The first captured screen with `state` and herdr status `status`.
fn screen(state: &str, status: &str) -> String {
    FIXTURE
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["state"] == state && v["herdr_status"] == status)
        .and_then(|v| v["visible_ansi"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("a captured {state} screen with status {status}"))
}

/// A rig whose workers may run Cursor (unattended), with a plan `demo` and an item `demo/3c`,
/// herdr listing Cursor with no kind for `lag`, and the first screen `first`.
async fn cursor_rig(lag: KindLag, first: String, version: &str) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(first),
            session: None,
        },
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(300),
        then: AgentStatus::Done,
        screen_after: Some(screen("idle-after-turn", "done")),
    });
    fake.set_kind_lag(lag);
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set(
                "profile.toml",
                "roles.worker.allow.cursor",
                "unattended".into(),
            )
    })
    .await;
    r.versions.set("cursor", version);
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
    let out = r
        .herd(
            None,
            None,
            &[
                "item", "add", "demo", "3c", "--title", "W", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    r
}

/// `herd spawn demo/3c --harness cursor --perm unattended` from a local shell, approved by the
/// owner; returns the command id.
async fn spawn_cursor(r: &mut Rig) -> String {
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "spawn",
                "demo/3c",
                "--harness",
                "cursor",
                "--perm",
                "unattended",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    id
}

async fn ended(r: &Rig, id: &str) -> herd_store::model::Command {
    r.wait_status(id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await
}

fn steps(c: &herd_store::model::Command) -> Vec<String> {
    c.result.clone().unwrap().to_value()["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_a_cursor_start_types_the_first_prompt_once_after_the_composer_check() {
    let mut r = cursor_rig(
        KindLag {
            at_start: Duration::from_millis(300),
            at_exit: Duration::ZERO,
        },
        screen("idle-empty", "idle"),
        VERSION,
    )
    .await;
    let id = spawn_cursor(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.clone().unwrap().to_value()["prompt_started"], true);
    let st = steps(&c);
    for step in ["cwd", "shell", "agent.start", "ready", "bound", "typed"] {
        assert!(st.iter().any(|s| s == step), "{step}: {st:?}");
    }
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    assert_eq!(s.harness, "cursor");
    assert_eq!(s.state.as_str(), "live", "{s:?}");
    // herdr's kind `cursor` with the unattended argv; the pane showed the launcher's argv,
    // which the start accepted (step `ready`)
    let start = r.requests("agent.start");
    assert_eq!(start.len(), 1);
    assert_eq!(start[0].params["kind"], "cursor");
    let args: Vec<&str> = start[0].params["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(args, ["--trust", "--force", "--sandbox", "disabled"]);
    // The first prompt once, typed after a fresh ANSI read of the pane.
    let prompts = r.requests("agent.prompt");
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    let reads: Vec<_> = r
        .requests("pane.read")
        .into_iter()
        .filter(|q| q.params["format"] == "ansi")
        .collect();
    assert!(!reads.is_empty(), "the composer was never read");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.session(&sid).await.state.as_str(), "live");
    assert_eq!(r.requests("agent.prompt").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_a_clean_cursor_close_types_quit_once_and_ends_exited() {
    let mut r = cursor_rig(
        KindLag {
            at_start: Duration::from_millis(200),
            at_exit: Duration::from_millis(400),
        },
        screen("idle-empty", "idle"),
        VERSION,
    )
    .await;
    let id = spawn_cursor(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let out = r.herd(None, None, &["--json", "close", &sid]).await;
    assert_eq!(out.code, 8, "close: {out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    let c = ended(&r, &cid).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.clone().unwrap().to_value()["forced"], false);
    let quits: Vec<_> = r
        .requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["text"] == "/quit")
        .collect();
    assert_eq!(quits.len(), 1);
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == pane.as_str()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.session(&sid).await.state.as_str(), "exited");
    let ends: Vec<String> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.ended" && e.session_id.as_deref() == Some(&sid))
        .map(|e| {
            e.payload.to_value()["state"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_eq!(ends, vec!["exited".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_cursor_types_nothing_into_a_draft_or_an_untested_build() {
    // A draft on screen: the composer check holds the first prompt until the manifest's
    // readiness deadline (20 s) and nothing is typed.
    let mut r = cursor_rig(KindLag::default(), screen("idle-unsent", "idle"), VERSION).await;
    let id = spawn_cursor(&mut r).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(40))
        .await;
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("composer_not_empty"), "{c:?}");
    assert!(r.requests("agent.prompt").is_empty());
    // The newer `agent` build on PATH: no tested patterns, so the start is refused before
    // anything reaches herdr.
    let mut r = cursor_rig(
        KindLag::default(),
        screen("idle-empty", "idle"),
        "2026.09.15-d2fe57e",
    )
    .await;
    r.fake.clear_requests();
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "spawn",
                "demo/3c",
                "--harness",
                "cursor",
                "--perm",
                "unattended",
            ],
        )
        .await;
    let refused = json_of(&out)["command"]["status"] == "refused";
    if !refused {
        let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
        r.approve(&id).await;
        let c = ended(&r, &id).await;
        assert_ne!(c.status.as_str(), "done", "{c:?}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("agent.prompt").is_empty());
    assert!(r.requests("agent.start").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_cursor_in_a_mode_its_manifest_does_not_offer_is_refused() {
    // Only `unattended`: `ask` and `reviewed` are refused at submit, before any approve.
    let r = cursor_rig(KindLag::default(), screen("idle-empty", "idle"), VERSION).await;
    r.fake.clear_requests();
    for perm in ["ask", "reviewed"] {
        let out = r
            .herd(
                None,
                None,
                &[
                    "--json",
                    "spawn",
                    "demo/3c",
                    "--harness",
                    "cursor",
                    "--perm",
                    perm,
                ],
            )
            .await;
        assert_ne!(out.code, 8, "{perm}: {out:?}");
        let c = &json_of(&out)["command"];
        assert_eq!(c["status"], "refused", "{perm}: {out:?}");
        assert_eq!(c["reason"], "not_allowed", "{perm}: {out:?}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("agent.start").is_empty());
}

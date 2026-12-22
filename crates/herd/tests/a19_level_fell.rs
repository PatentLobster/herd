//! What becomes of a command that herd approved by itself when its level falls before herd
//! acts (profile.md section 3, "How the effective level is decided"). On the fake herdr with
//! herdd in process.
//!
//! Each story has a worker that stops with a draft of the owner's in its composer, so the
//! continue nudge herdd files for it is held before it is typed: it stays `approved`. Then
//! what raised the nudge to `auto` goes (an away window ends, the lane's switch is revoked,
//! the item is forced Lit) and the pane comes to rest. The nudge is not typed: it goes back
//! to wait for the owner's click and says why, and the owner's click types it once. A
//! command the owner clicked is the owner's own decision and is typed all the same.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::format_ms;
use herdr_client::fake::{FakeHerdr, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// One lane for the task items, which dark lets nudge on its own.
const LANES: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// A started rig whose `policy.toml` puts the continue nudge at `click` and has the lane
/// above, and where a worker counts as stuck after 300 ms at rest.
async fn rig() -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"nudge.continue\"", "click".into())
    })
    .await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANES}")).unwrap();
    r.timings.idle_stuck_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": kind, "params": params}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{kind}: {v}");
    v
}

/// A worker for the task `demo/3b` whose first turn ends with a draft in its composer: a
/// typing act for it is held, `approved`, until the composer is empty. Returns its session
/// id, its pane and its herdr name.
async fn worker_with_a_draft(r: &mut Rig) -> (String, String, String) {
    let (planner, pane) = r.planner().await;
    r.fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(400),
        then: AgentStatus::Idle,
        screen_after: Some(sample("idle-unsent")),
    });
    let id = r.spawn_3b(&planner, &pane).await;
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let s = r.session(&sid).await;
    // What herd types from here on ends in an ordinary turn.
    r.fake.on_agent_prompt(turn_plan());
    (sid, s.pane_id.unwrap(), s.name.unwrap())
}

/// The owner empties the composer: the pane is at rest and takes a prompt.
fn clear_the_draft(r: &Rig, pane: &str) {
    r.fake.with_model(|m| m.set_screen(pane, &idle_screen()));
}

/// How many prompts herd typed into the agent.
fn typed(r: &Rig, name: &str) -> usize {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .count()
}

/// The continue nudges of a session, oldest first.
async fn nudges(r: &Rig, session: &str) -> Vec<herd_store::model::Command> {
    let s = session.to_string();
    r.d()
        .store()
        .read(move |v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "nudge.continue" && c.session_id.as_deref() == Some(&s))
        .collect()
}

/// Waits for the one continue nudge of the worker to be `status`; returns its id.
async fn the_nudge(r: &Rig, worker: &str, status: &str) -> String {
    r.until(&format!("a nudge is {status}"), T, || async {
        nudges(r, worker)
            .await
            .iter()
            .any(|c| c.status.as_str() == status)
    })
    .await;
    let all = nudges(r, worker).await;
    assert_eq!(all.len(), 1, "one nudge for the one incident: {all:#?}");
    all[0].id.clone()
}

async fn get(r: &mut Rig, id: &str) -> Value {
    r.rpc("cmd.get", json!({ "id": id })).await["result"]["command"].clone()
}

async fn level_now(r: &mut Rig) -> Value {
    r.rpc(
        "policy.show",
        json!({"kind": "nudge.continue", "item": "demo/3b"}),
    )
    .await["result"]["level"]
        .clone()
}

/// What took the level down in a story.
enum Fell {
    AwayWindowEnded,
    SwitchRevoked,
    HoldAdded,
}

/// herd approved the nudge by itself at `auto` and holds it while the owner's draft is in
/// the composer; before the pane is at rest, what raised it goes. The nudge is not typed.
async fn herd_approved_and_then_the_level_fell(fell: Fell) {
    let mut r = rig().await;
    // What raises the continue nudge to `auto`: an away window, or the lane's switch.
    match fell {
        Fell::AwayWindowEnded => {
            // Shorter than the ten minutes an approved nudge waits before it expires.
            let until = format_ms(r.clock.advance(0) + 5 * MIN);
            owner_submit(
                &mut r,
                "c_a19_away_000000001",
                "grant.create",
                json!({"origin": "away", "kinds": ["nudge.continue"], "expires_at": until}),
            )
            .await;
        }
        Fell::SwitchRevoked | Fell::HoldAdded => {
            let until = format_ms(r.clock.advance(0) + 2 * HOUR);
            owner_submit(
                &mut r,
                "c_a19_dark_tasks_001",
                "grant.create",
                json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
            )
            .await;
        }
    }
    let (worker, wpane, name) = worker_with_a_draft(&mut r).await;
    let before = typed(&r, &name);
    // herdd files the nudge when the worker is stuck, and at `auto` nobody is asked.
    let id = the_nudge(&r, &worker, "approved").await;
    let c = get(&mut r, &id).await;
    assert_eq!(c["level"], "auto", "{c}");
    assert_eq!(c["approved_by"], "herd", "{c}");
    // It is held: the owner's draft is in the composer.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(r.command(&id).await.status.as_str(), "approved");
    assert_eq!(typed(&r, &name), before);

    // Between the filing and the act, what raised it goes.
    let because = match fell {
        Fell::AwayWindowEnded => {
            // The window runs out; nobody ends it.
            r.clock.advance(6 * MIN);
            "the away window that raised it has ended"
        }
        Fell::SwitchRevoked => {
            owner_submit(
                &mut r,
                "c_a19_revoke_0000001",
                "grant.revoke",
                json!({"grant": "c_a19_dark_tasks_001"}),
            )
            .await;
            "the switch of lane tasks has ended"
        }
        Fell::HoldAdded => {
            owner_submit(
                &mut r,
                "c_a19_force_00000001",
                "lit.force",
                json!({"item": "demo/3b", "reason": "a look first"}),
            )
            .await;
            "its item was forced Lit"
        }
    };
    assert_eq!(level_now(&mut r).await, "click");
    // The pane comes to rest: herd would type now.
    clear_the_draft(&r, &wpane);
    let back = r
        .wait_status(&id, &["suggested", "done", "running"], T)
        .await;
    assert_eq!(back.status.as_str(), "suggested", "{back:?}");
    assert_eq!(typed(&r, &name), before, "nothing was typed");
    // The card is one the owner can approve, and it says why it waits.
    let c = get(&mut r, &id).await;
    assert_eq!(c["level"], "click", "{c}");
    assert_eq!(
        c["reason"],
        format!("its level fell from auto to click before herd acted: {because}"),
        "{c}"
    );
    assert!(c.get("approved_by").is_none(), "{c}");
    // The stored trace ends with the decision that sent it back.
    let last = c["trace"].as_array().and_then(|t| t.last()).cloned();
    assert_eq!(
        last,
        Some(
            json!({"layer": "sent_back", "level": "click", "from": "auto",
                    "approved_by": "herd", "why": c["reason"]})
        ),
        "{c}"
    );
    // It stays there: herd neither approves it again nor files another, tick after tick.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(r.command(&id).await.status.as_str(), "suggested");
    assert_eq!(nudges(&r, &worker).await.len(), 1);
    assert_eq!(typed(&r, &name), before);
    // The owner's click types it, once.
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.approved_by.as_deref(), Some("owner"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(typed(&r, &name), before + 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a19_a_nudge_that_outlives_its_away_window_waits_for_the_owner() {
    herd_approved_and_then_the_level_fell(Fell::AwayWindowEnded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a19_a_nudge_whose_lane_switch_was_revoked_waits_for_the_owner() {
    herd_approved_and_then_the_level_fell(Fell::SwitchRevoked).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a19_a_nudge_whose_item_was_forced_lit_waits_for_the_owner() {
    herd_approved_and_then_the_level_fell(Fell::HoldAdded).await;
}

/// The owner clicks Approve on the card while an away window has the nudge at `auto`, so
/// the command is stored at `auto` as herd's own would be. The window ends before herd
/// types. The click was the owner's decision: the nudge is typed at `click`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a19_what_the_owner_clicked_is_typed_after_the_window_ended() {
    let mut r = rig().await;
    let (worker, wpane, name) = worker_with_a_draft(&mut r).await;
    let before = typed(&r, &name);
    // No window is open: the nudge is a card at `click`.
    let id = the_nudge(&r, &worker, "suggested").await;
    let c = get(&mut r, &id).await;
    assert_eq!(c["level"], "click", "{c}");
    assert!(c.get("approved_by").is_none(), "{c}");
    // A window opens. herd approves no stored command by itself: the card still waits.
    let until = format_ms(r.clock.advance(0) + HOUR);
    owner_submit(
        &mut r,
        "c_a19_away_000000002",
        "grant.create",
        json!({"origin": "away", "kinds": ["nudge.continue"], "expires_at": until}),
    )
    .await;
    assert_eq!(level_now(&mut r).await, "auto");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(r.command(&id).await.status.as_str(), "suggested");
    // The owner clicks. The row holds the level of that moment, and who approved it.
    r.approve(&id).await;
    let c = get(&mut r, &id).await;
    assert_eq!(c["status"], "approved", "{c}");
    assert_eq!(c["level"], "auto", "{c}");
    assert_eq!(c["approved_by"], "owner", "{c}");
    // Held by the draft, and the window ends.
    owner_submit(
        &mut r,
        "c_a19_revoke_0000002",
        "grant.revoke",
        json!({"origin": "away"}),
    )
    .await;
    assert_eq!(level_now(&mut r).await, "click");
    assert_eq!(r.command(&id).await.status.as_str(), "approved");
    assert_eq!(typed(&r, &name), before);
    // The pane comes to rest: it is typed, once.
    clear_the_draft(&r, &wpane);
    let c = r
        .wait_status(&id, &["done", "failed", "unknown", "suggested"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.approved_by.as_deref(), Some("owner"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(typed(&r, &name), before + 1);
    r.shutdown().await;
}

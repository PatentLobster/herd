//! What a hand back does with the acts herd parked (wire.md section 8, "Take over and hand
//! back"; profile.md section 3, "`[hand_back]`"): on the fake herdr with herdd in process, the
//! owner takes a resting worker over, posts it a message, so herd's wake for that message is
//! parked, and hands it back with a note. The note is always typed first. Then:
//!
//! - `cards`, also with no `[hand_back]` table: herd files the wake again, but it waits for
//!   the owner's click as a card on the board, though `session.wake` is at `auto`. Nothing is
//!   typed after the note until the owner approves it.
//! - `type`: herd files the wake again at its level, and types it after the note by itself.
//! - `drop`: herd files nothing again. The wake is listed as `dropped`, and the note is all
//!   the worker gets.

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::{Command, CommandFilter};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const NOTE: &str = "I fixed the config by hand. Run the tests again.";
const BACK: &str = "c_a63handback00000001";

/// A started rig: `session.wake` at `auto`, `[hand_back] parked` set to `parked` (or no
/// table), and a worker resting.
async fn rig(parked: Option<&str>) -> (Rig, String) {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let parked = parked.map(str::to_string);
    let mut r = Rig::prepared_profile(fake, move |b| {
        let b = b
            .set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"session.wake\"", "auto".into());
        match parked {
            Some(p) => b.set("policy.toml", "hand_back.parked", p.into()),
            None => b,
        }
    })
    .await;
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    (r, worker)
}

/// The texts herd typed into `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Every wake of `session`, oldest first.
async fn wakes(r: &Rig, session: &str) -> Vec<Command> {
    let s = r.d().store().clone();
    let mut all: Vec<Command> = s
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "session.wake" && c.session_id.as_deref() == Some(session))
        .collect();
    all.sort_by_key(|c| c.created_at);
    all
}

async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": kind, "params": params}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    v
}

/// The hand back's result, once herd has looked again at what it parked.
async fn looked_again(r: &Rig) -> Value {
    r.until("herd looks again", T, || async {
        r.command(BACK)
            .await
            .result
            .is_some_and(|v| v.to_value()["again"].is_array())
    })
    .await;
    r.command(BACK).await.result.unwrap().to_value()
}

/// The owner takes `worker` over, posts it a message so herd's wake is parked, and hands it
/// back with [`NOTE`]. Returns the parked wake's id, the hand back's result once herd looked
/// again, and what herd typed into the worker from the take over on.
async fn hold_and_hand_back(r: &mut Rig, worker: &str) -> (String, Value, usize) {
    let name = r.session(worker).await.name.unwrap();
    owner_submit(
        r,
        "c_a63takeover00000001",
        "session.take_over",
        json!({"session": worker, "reason": "fixing the config by hand"}),
    )
    .await;
    let before = prompts_to(r, &name).len();
    owner_submit(
        r,
        "c_a63message000000001",
        "message.post",
        json!({"to": worker, "text": "the spec changed"}),
    )
    .await;
    r.until("the wake parked", T, || async {
        wakes(r, worker)
            .await
            .iter()
            .any(|c| c.status.as_str() == "refused" && c.reason.as_deref() == Some("held"))
    })
    .await;
    let parked = wakes(r, worker).await.remove(0);
    owner_submit(
        r,
        BACK,
        "session.hand_back",
        json!({"session": worker, "note": NOTE}),
    )
    .await;
    let result = looked_again(r).await;
    (parked.id, result, before)
}

/// The one entry of `result.again`, about the parked wake.
fn the_wake(result: &Value, parked: &str) -> Value {
    let again = result["again"].as_array().unwrap();
    assert_eq!(again.len(), 1, "{result}");
    assert_eq!(again[0]["parked"], parked, "{result}");
    assert_eq!(again[0]["kind"], "session.wake", "{result}");
    again[0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a63_cards_files_the_parked_wake_again_as_a_card_and_types_only_the_note() {
    // No `[hand_back]` table: `cards`.
    let (mut r, worker) = rig(None).await;
    let name = r.session(&worker).await.name.unwrap();
    let (parked, result, before) = hold_and_hand_back(&mut r, &worker).await;
    assert_eq!(result["parked_acts"], "cards", "{result}");
    let entry = the_wake(&result, &parked);
    let id = entry["command"].as_str().expect("filed again").to_string();
    assert_eq!(entry["status"], "suggested", "{entry}");

    // It waits for the click, at `click` though the level is `auto`, and says why.
    let c = r.command(&id).await;
    assert_eq!(c.status.as_str(), "suggested", "{c:?}");
    assert_eq!(c.level.as_deref(), Some("click"), "{c:?}");
    assert_eq!(c.cause.as_deref(), Some(parked.as_str()), "{c:?}");
    assert!(
        c.reason
            .as_deref()
            .is_some_and(|x| x.contains("parked = \"cards\"")),
        "{c:?}"
    );
    // The board's Inbox shows it as a decision card with an Approve.
    let b = r.rpc("board.get", json!({})).await;
    let row = b["result"]["sections"]["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["key"] == format!("command:{id}"))
        .cloned()
        .unwrap_or_else(|| panic!("no Inbox row for {id}: {b}"));
    assert_eq!(row["card"]["kind"], "approval", "{row}");
    assert_eq!(row["card"]["options"], json!(["approve", "deny"]), "{row}");

    // Only the note is typed until the owner clicks.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(prompts_to(&r, &name)[before..], [NOTE.to_string()]);
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let typed = prompts_to(&r, &name)[before..].to_vec();
    assert_eq!(typed.len(), 2, "{typed:?}");
    assert_eq!(typed[0], NOTE);
    assert!(
        typed[1].starts_with("herd: there is news for you"),
        "{typed:?}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a63_type_files_the_parked_wake_again_and_types_it_after_the_note() {
    let (mut r, worker) = rig(Some("type")).await;
    let name = r.session(&worker).await.name.unwrap();
    let (parked, result, before) = hold_and_hand_back(&mut r, &worker).await;
    assert_eq!(result["parked_acts"], "type", "{result}");
    let entry = the_wake(&result, &parked);
    let id = entry["command"].as_str().expect("filed again").to_string();
    let c = r
        .wait_status(&id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.cause.as_deref(), Some(parked.as_str()), "{c:?}");
    assert_ne!(c.approved_by.as_deref(), Some("owner"), "no click: {c:?}");
    r.until("the wake typed after the note", T, || async {
        prompts_to(&r, &name).len() >= before + 2
    })
    .await;
    let typed = prompts_to(&r, &name)[before..].to_vec();
    assert_eq!(typed[0], NOTE);
    assert!(
        typed[1].starts_with("herd: there is news for you"),
        "{typed:?}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a63_drop_files_nothing_again_and_the_note_is_all_the_worker_gets() {
    let (mut r, worker) = rig(Some("drop")).await;
    let name = r.session(&worker).await.name.unwrap();
    let (parked, result, before) = hold_and_hand_back(&mut r, &worker).await;
    assert_eq!(result["parked_acts"], "drop", "{result}");
    let entry = the_wake(&result, &parked);
    assert_eq!(entry["withdrawn"], "dropped", "{entry}");
    assert!(entry.get("command").is_none(), "{entry}");
    assert!(
        entry["why"]
            .as_str()
            .is_some_and(|w| w.contains("parked = \"drop\"")),
        "{entry}"
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let all = wakes(&r, &worker).await;
    assert_eq!(all.len(), 1, "nothing filed again: {all:?}");
    assert_eq!(prompts_to(&r, &name)[before..], [NOTE.to_string()]);
    r.shutdown().await;
}

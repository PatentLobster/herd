//! A hand back sent again with the same command id (wire.md section 8: submitting an id again
//! with the same kind and params returns the stored command). On the fake herdr with herdd in
//! process, the owner takes a worker over and hands it back with a note, then sends that same
//! hand back again, as a board that never saw the first answer would. The repeat gets the first
//! answer, and herd files nothing new: one `pane.reply` of the note, typed once, and one
//! `session.handed_back`.

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::CommandFilter;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const NOTE: &str = "I fixed the config by hand. Run the tests again.";
const BACK: &str = "c_a60handback00000001";

/// How many times herd typed the note into `name`.
fn notes_typed(r: &Rig, name: &str) -> usize {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name && q.params["text"] == NOTE)
        .count()
}

/// The `pane.reply` commands about `session`.
async fn replies(r: &Rig, session: &str) -> Vec<String> {
    let s = r.d().store().clone();
    s.read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "pane.reply" && c.session_id.as_deref() == Some(session))
        .map(|c| c.id)
        .collect()
}

async fn submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a60_a_hand_back_sent_again_answers_as_before_and_files_its_note_once() {
    let mut r = Rig::ready().await;
    let (_, _, worker, _, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();

    let v = submit(
        &mut r,
        "c_a60takeover00000001",
        "session.take_over",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");

    // The hand back with a note: herd files the note as the owner's reply and types it.
    let params = json!({"session": worker, "note": NOTE});
    let v = submit(&mut r, BACK, "session.hand_back", params.clone()).await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let reply = v["result"]["command"]["result"]["reply"]
        .as_str()
        .expect("the note's reply")
        .to_string();
    let c = r
        .wait_status(&reply, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    r.until("the note typed", T, || async {
        notes_typed(&r, &name) == 1
    })
    .await;
    let stored = r.rpc("cmd.get", json!({"id": BACK})).await["result"]["command"].clone();
    assert_eq!(stored["result"]["reply"], reply.as_str(), "{stored}");

    // The same id, kind and params again: the stored hand back, as it was.
    let v = submit(&mut r, BACK, "session.hand_back", params).await;
    assert_eq!(v["result"]["command"], stored, "{v}");

    // Nothing new: no second reply, no second hand back, and the note typed once.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        replies(&r, &worker).await,
        vec![reply],
        "one reply of the note"
    );
    assert_eq!(count(&r, "session.handed_back").await, 1);
    assert_eq!(notes_typed(&r, &name), 1, "the note is typed once");
    r.shutdown().await;
}

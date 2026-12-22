//! Comments on an artifact go back to the session that made it, one message per burst
//! (board.md, "Library"; wire.md section 7): on the fake herdr with herdd in process. The owner
//! comments in the board's Library; herd keeps each comment in the artifacts store and, once an
//! artifact's comments have been quiet for `comment_quiet`, posts one message to the open session
//! that made it. Its wake rule then points the resting session at that news once. A comment on an
//! artifact whose session ended, or that no herd session made, waits on the board and is sent
//! nowhere.

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::{CommandFilter, Event, NewSession, Origin, SessionEnd};
use serde_json::{json, Value};

/// Writes an artifact folder into the rig's store, as `artifacts new` and `touch` leave it.
fn put_artifact(r: &Rig, cat: &str, slug: &str, sessions: Value) -> std::path::PathBuf {
    let dir = r.scratch.path().join("artifacts/root").join(cat).join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    let meta = json!({
        "title": format!("The {slug} page"), "category": cat, "harness": "claude",
        "created": "2026-12-20T10:00:00Z", "updated": "2026-12-20T10:05:00Z",
        "sessions": sessions, "version": 2,
        "versions": [{"n": 2, "at": "2026-12-20T10:05:00Z", "op": "touch", "harness": "claude", "session": "0b5c1a2f-aaaa"}],
    });
    std::fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><p>page</p>").unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// Waits until the Library serves the store.
async fn library_up(r: &mut Rig) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let v = r.rpc("library.list", json!({})).await;
        if v["result"]["available"] == json!(true) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "no Library: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The messages posted to `session`.
async fn messages_to(r: &Rig, session: &str) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "message.posted" && e.session_id.as_deref() == Some(session))
        .collect()
}

async fn comment(r: &mut Rig, path: &str, text: &str) -> Value {
    let v = r
        .rpc("library.comment", json!({"path": path, "text": text}))
        .await;
    assert!(v.get("result").is_some(), "library.comment: {v}");
    v["result"]["comment"].clone()
}

async fn thread(r: &mut Rig, path: &str) -> Value {
    let v = r.rpc("library.get", json!({"path": path})).await;
    v["result"]["artifact"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a59_two_quick_comments_make_one_message_and_one_wake_for_the_session_that_made_it() {
    let mut r = Rig::prepared().await;
    r.timings.comment_quiet = Duration::from_millis(1500);
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    // The worker published a page: `artifacts` recorded herd's session id.
    let folder = put_artifact(
        &r,
        "reviews",
        "widget",
        json!([{"id": "0b5c1a2f-aaaa", "harness": "claude", "herd": worker}]),
    );
    library_up(&mut r).await;
    let before: Vec<String> = r
        .d()
        .store()
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();

    // Two quick comments, the second while the first waits.
    let first = comment(&mut r, "reviews/widget", "Make the header smaller.").await;
    assert_eq!(first["state"], "waiting", "{first}");
    assert_eq!(first["author"], "owner");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let second = comment(&mut r, "reviews/widget", "The legend <overlaps> on phones.").await;
    assert_eq!(second["state"], "waiting");
    let page = thread(&mut r, "reviews/widget").await;
    assert_eq!(page["comment_to"]["id"], json!(worker), "{page}");
    assert_eq!(page["comment_note"], Value::Null);
    assert_eq!(page["version"], 2);
    assert_eq!(page["author"]["session"], "0b5c1a2f-aaaa");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        messages_to(&r, &worker).await.is_empty(),
        "nothing before the burst is quiet"
    );

    // One message once they are quiet, naming both comments and the folder.
    r.until("the burst's message", Duration::from_secs(10), || async {
        !messages_to(&r, &worker).await.is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let posted = messages_to(&r, &worker).await;
    assert_eq!(posted.len(), 1, "one message per burst: {posted:#?}");
    let text = posted[0].payload.to_value()["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.starts_with("The owner left 2 comments on the artifact you made, reviews/widget."),
        "{text}"
    );
    assert!(
        text.contains(&format!("Folder: {}", folder.display())),
        "{text}"
    );
    assert!(text.contains("\n1. Make the header smaller.\n"), "{text}");
    assert!(
        text.ends_with("\n2. The legend <overlaps> on phones."),
        "{text}"
    );
    assert_eq!(posted[0].payload.to_value()["from"], "herdd");
    let page = thread(&mut r, "reviews/widget").await;
    let cs = page["comments"].as_array().unwrap();
    assert_eq!(cs.len(), 2);
    assert!(
        cs.iter()
            .all(|c| c["state"] == "sent" && c["delivery"]["to"] == json!(worker)),
        "{page}"
    );
    assert_eq!(
        cs[0]["delivery"]["command"], cs[1]["delivery"]["command"],
        "one message for both"
    );
    let msg = r
        .command(cs[0]["delivery"]["command"].as_str().unwrap())
        .await;
    assert_eq!(
        (msg.kind.as_str(), msg.actor_kind.as_str()),
        ("message.post", "herdd")
    );

    // herd's wake rule points the resting worker at its news once, under its policy level.
    let wakes = |r: &Rig| {
        let store = r.d().store().clone();
        let w = worker.clone();
        async move {
            store
                .read(move |v| v.commands(&CommandFilter::default()))
                .await
                .unwrap()
                .into_iter()
                .filter(|c| c.kind == "session.wake" && c.session_id.as_deref() == Some(&w))
                .collect::<Vec<_>>()
        }
    };
    r.until("a wake for the news", Duration::from_secs(10), || async {
        !wakes(&r).await.is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let w = wakes(&r).await;
    assert_eq!(w.len(), 1, "one wake per burst: {w:#?}");
    assert_eq!(
        (w[0].actor_kind.as_str(), w[0].status.as_str()),
        ("herdd", "suggested"),
        "session.wake is click"
    );
    // The planner may get a wake of its own for its news of the worker; that is not the
    // comments' doing.
    let mut new: Vec<String> = r
        .d()
        .store()
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| !before.contains(&c.id))
        .filter(|c| c.kind != "session.wake" || c.session_id.as_deref() == Some(&worker))
        .map(|c| c.kind)
        .collect();
    new.sort();
    assert_eq!(
        new,
        ["message.post", "session.wake"],
        "the message and the wake, nothing else"
    );
    // The worker reads the comments in its news.
    let wpane = r.session(&worker).await.pane_id.unwrap();
    let out = r
        .herd(Some(&wpane), Some(&worker), &["--json", "events"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("Make the header smaller."),
        "{}",
        out.stdout
    );

    // A later comment is a burst of its own.
    comment(&mut r, "reviews/widget", "Thanks, better now.").await;
    r.until(
        "the second burst's message",
        Duration::from_secs(10),
        || async { messages_to(&r, &worker).await.len() == 2 },
    )
    .await;
    let posted = messages_to(&r, &worker).await;
    assert!(posted[1].payload.to_value()["text"]
        .as_str()
        .unwrap()
        .contains("left a comment"));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a59_a_comment_whose_session_is_gone_waits_on_the_board_and_is_sent_nowhere() {
    let mut r = Rig::ready().await;
    // A session herd started that has ended, and an artifact it made.
    let gone = r
        .d()
        .store()
        .write(Origin::herdd(), |tx| {
            let s =
                tx.create_session(NewSession::new("claude", Some(herd_protocol::Role::Worker)))?;
            tx.end_session(&s.id, SessionEnd::Exited, "test")?;
            Ok::<_, herd_store::Error>(s.id)
        })
        .await
        .unwrap();
    put_artifact(
        &r,
        "plans",
        "ended",
        json!([{"harness": "claude", "herd": gone}]),
    );
    // And one no herd session made.
    put_artifact(
        &r,
        "plans",
        "foreign",
        json!([{"id": "9a9a-2222", "harness": "claude"}]),
    );
    library_up(&mut r).await;
    let page = thread(&mut r, "plans/ended").await;
    assert_eq!(page["comment_to"], Value::Null);
    assert!(
        page["comment_note"].as_str().unwrap().contains("has ended"),
        "{page}"
    );

    let c = comment(&mut r, "plans/ended", "Is this still right?").await;
    assert_eq!(c["state"], "not_sent", "{c}");
    assert_eq!(
        c["note"],
        "The session that made this artifact has ended, so herd sent it nothing."
    );
    let c = comment(&mut r, "plans/foreign", "Who made this?").await;
    assert_eq!(c["state"], "not_sent");
    assert_eq!(
        c["note"],
        "No session herd started made this artifact, so herd sent it nothing."
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(count(&r, "message.posted").await, 0, "nothing was sent");
    // The comments wait on the board, with the note.
    let page = thread(&mut r, "plans/ended").await;
    assert_eq!(page["comments"][0]["text"], "Is this still right?");
    assert_eq!(page["comments"][0]["state"], "not_sent");
    let list = r.rpc("library.list", json!({})).await;
    let row = list["result"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["path"] == "plans/ended")
        .unwrap()
        .clone();
    assert_eq!(row["comment_count"], 1);
    // What the owner may not send: no text, too much, control characters, no such artifact.
    for (path, text, code) in [
        ("plans/ended", "   ", "bad_request"),
        ("plans/ended", &"x".repeat(5000) as &str, "bad_request"),
        ("plans/ended", "bell\u{7}", "bad_request"),
        ("plans/nothing", "hello", "not_found"),
        ("../etc", "hello", "bad_request"),
    ] {
        let v = r
            .rpc("library.comment", json!({"path": path, "text": text}))
            .await;
        assert_eq!(v["error"]["code"], code, "{path} {text:.20}: {v}");
    }
    r.shutdown().await;
}

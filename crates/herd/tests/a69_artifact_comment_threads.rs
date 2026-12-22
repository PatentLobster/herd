//! A burst of comments has a most it waits, and a thread belongs to one artifact (board.md,
//! "Library"; wire.md section 7): on the fake herdr with herdd in process. A steady stream of
//! comments that never goes quiet is still sent, ten quiet periods after its first comment. An
//! artifact made again under a name whose old artifact went to the trash starts with no comments,
//! and the old artifact's waiting comments are never sent to anyone.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_store::model::Event;
use serde_json::{json, Value};

/// Writes an artifact folder into the rig's store, as `artifacts new` and `touch` leave it, with
/// the id `new` gives it.
fn put_artifact(r: &Rig, path: &str, id: &str, worker: &str) -> std::path::PathBuf {
    let dir = r.scratch.path().join("artifacts/root").join(path);
    std::fs::create_dir_all(&dir).unwrap();
    let (cat, slug) = path.split_once('/').unwrap();
    let meta = json!({
        "title": format!("The {slug} page"), "category": cat, "id": id, "harness": "claude",
        "created": "2026-12-20T10:00:00Z", "updated": "2026-12-20T10:05:00Z",
        "sessions": [{"id": "0b5c1a2f-aaaa", "harness": "claude", "herd": worker}],
        "version": 1,
    });
    std::fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><p>page</p>").unwrap();
    std::fs::canonicalize(dir).unwrap()
}

async fn library_up(r: &mut Rig) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let v = r.rpc("library.list", json!({})).await;
        if v["result"]["available"] == json!(true) {
            return;
        }
        assert!(Instant::now() < deadline, "no Library: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn messages_to(r: &Rig, session: &str) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "message.posted" && e.session_id.as_deref() == Some(session))
        .collect()
}

fn text_of(e: &Event) -> String {
    e.payload.to_value()["text"].as_str().unwrap().to_string()
}

async fn comment(r: &mut Rig, path: &str, text: &str) -> Value {
    let v = r
        .rpc("library.comment", json!({"path": path, "text": text}))
        .await;
    assert!(v.get("result").is_some(), "library.comment: {v}");
    v["result"]["comment"].clone()
}

async fn page(r: &mut Rig, path: &str) -> Value {
    let v = r.rpc("library.get", json!({"path": path})).await;
    v["result"]["artifact"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a69_a_steady_stream_of_comments_is_sent_within_ten_quiet_periods() {
    let mut r = Rig::prepared().await;
    // Quiet for 500 ms; a burst waits 5 s at most.
    r.timings.comment_quiet = Duration::from_millis(500);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    put_artifact(&r, "reviews/widget", "00000000000000a1", &worker);
    library_up(&mut r).await;

    // A comment every 200 ms, never 500 ms of quiet, for 8 s.
    let start = Instant::now();
    let mut n = 0;
    let mut first_seen: Option<Duration> = None;
    while start.elapsed() < Duration::from_secs(8) {
        comment(&mut r, "reviews/widget", &format!("Note {n}.")).await;
        n += 1;
        if first_seen.is_none() && !messages_to(&r, &worker).await.is_empty() {
            first_seen = Some(start.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let first_seen = first_seen.expect("a message while the comments kept coming");
    assert!(
        first_seen >= Duration::from_millis(4500) && first_seen < Duration::from_millis(7000),
        "sent at the most a burst waits, 5 s: {first_seen:?}"
    );
    let posted = messages_to(&r, &worker).await;
    assert_eq!(posted.len(), 1, "{posted:#?}");
    assert!(
        text_of(&posted[0]).contains("\n1. Note 0.\n"),
        "{}",
        text_of(&posted[0])
    );

    // Once the stream stops, the rest go in one more message, once quiet.
    r.until(
        "the rest of the comments",
        Duration::from_secs(10),
        || async { messages_to(&r, &worker).await.len() == 2 },
    )
    .await;
    let artifact = page(&mut r, "reviews/widget").await;
    let cs = artifact["comments"].as_array().unwrap();
    assert_eq!(cs.len(), n);
    assert!(cs.iter().all(|c| c["state"] == "sent"), "{cs:#?}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a69_an_artifact_made_again_under_a_trashed_name_starts_with_no_comments() {
    let mut r = Rig::prepared().await;
    r.timings.comment_quiet = Duration::from_millis(800);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    let old = put_artifact(&r, "reviews/widget", "00000000000000a1", &worker);
    library_up(&mut r).await;
    let c = comment(&mut r, "reviews/widget", "A note on the old page.").await;
    assert_eq!(c["state"], "waiting");

    // Before the comment is sent, the page goes to the trash and a new one is made in its place.
    let trash = r.scratch.path().join("artifacts/root/.trash");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::rename(&old, trash.join("20261222T100000Z-reviews__widget")).unwrap();
    put_artifact(&r, "reviews/widget", "00000000000000b2", &worker);
    let fresh = page(&mut r, "reviews/widget").await;
    assert_eq!(fresh["comments"], json!([]), "{fresh}");

    // The old comment is never sent, to the new page's session or any other.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(messages_to(&r, &worker).await.is_empty());

    // A comment on the new page goes alone.
    comment(&mut r, "reviews/widget", "A note on the new page.").await;
    r.until(
        "the new page's message",
        Duration::from_secs(10),
        || async { !messages_to(&r, &worker).await.is_empty() },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let posted = messages_to(&r, &worker).await;
    assert_eq!(posted.len(), 1, "{posted:#?}");
    let text = text_of(&posted[0]);
    assert!(text.starts_with("The owner left a comment on"), "{text}");
    assert!(
        text.contains("A note on the new page.") && !text.contains("old page"),
        "{text}"
    );
    let fresh = page(&mut r, "reviews/widget").await;
    assert_eq!(fresh["comments"].as_array().unwrap().len(), 1, "{fresh}");
    r.shutdown().await;
}

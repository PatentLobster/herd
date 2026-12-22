//! Closing an item (data.md section 4, "Closing an item"): the owner closes an item herd will
//! never finish, from a shell with `herd item close` and from the board with `item.close`.
//! On the fake herdr with herdr in process: an item whose plan note went away, and a running
//! item whose worker was lost. A session may not close one, an item a session works on stays
//! open, a done item stays done, and a closed one stays closed.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_store::model::{Event, Item};
use serde_json::{json, Value};

const WAIT: Duration = Duration::from_secs(15);

/// The plan source of the test profile: `scratch/notes/plans`.
fn source(r: &Rig) -> PathBuf {
    r.scratch.path().join("notes/plans").canonicalize().unwrap()
}

fn note(fm: &str) -> String {
    format!("---\n{fm}\n---\nWhat the work is.\n")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn item(r: &Rig, id: &str) -> Option<Item> {
    let id = id.to_string();
    r.d().store().read(move |v| v.item(&id)).await.unwrap()
}

/// Waits until the item exists and `f` holds for it.
async fn until_item(r: &Rig, id: &str, what: &str, f: impl Fn(&Item) -> bool) -> Item {
    let mut last = None;
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if let Some(i) = item(r, id).await {
            if f(&i) {
                return i;
            }
            last = Some(i);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {id}: {what}; last {last:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn notices(r: &Rig, kind: &str) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .map(|p| p["text"].as_str().unwrap_or("").to_string())
        .collect()
}

/// The item's moves to `closed`, oldest first.
async fn closings(r: &Rig, id: &str) -> Vec<Event> {
    r.events()
        .await
        .into_iter()
        .filter(|e| {
            e.kind == "item.state"
                && e.item_id.as_deref() == Some(id)
                && e.payload.to_value()["to"] == "closed"
        })
        .collect()
}

/// `cmd.submit` of `item.close` by the owner on the web.
async fn board_close(r: &mut Rig, id: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "item.close", "params": params}),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a42_items_whose_notes_went_away_close_from_the_shell_and_the_board() {
    let mut r = Rig::ready().await;
    let plan = source(&r).join("Widget Rollout");
    let (pr1, pr2) = (plan.join("PR 1 - Core.md"), plan.join("PR 2 - Edges.md"));
    write(&pr1, &note("title: PR 1 - Core\nid: 1"));
    write(&pr2, &note("title: PR 2 - Edges\nid: 2"));
    write(
        &plan.join("PR 3 - Docs.md"),
        &note("title: PR 3 - Docs\nid: 3\ndepends_on: [2]"),
    );
    write(
        &plan.join("Shipped.md"),
        &note("title: Shipped\nprs:\n  - id: 4\n    repo: example-org/app\n    status: merged"),
    );
    for id in ["wr/1", "wr/2", "wr/3"] {
        until_item(&r, id, "created", |_| true).await;
    }
    until_item(&r, "wr/4", "created done", |i| i.state.as_str() == "done").await;

    // The note of 2 goes away: the notice names the verb that closes it.
    std::fs::remove_file(&pr2).unwrap();
    until_item(&r, "wr/2", "note_lost", |i| {
        i.extra.to_value()["note_lost"] == "removed"
    })
    .await;
    r.until("the notice", WAIT, || async {
        !notices(&r, "note_lost").await.is_empty()
    })
    .await;
    let n = notices(&r, "note_lost").await;
    assert!(
        n[0].ends_with("if it is abandoned, close it with herd item close wr/2"),
        "{n:?}"
    );

    // From the owner's shell, with a reason: closed at once. The item that waits on it is
    // named, since it won't start while 2 is closed.
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "item",
                "close",
                "wr/2",
                "--reason",
                "dropped from the plan",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "done", "{v}");
    assert_eq!(v["command"]["result"]["from"], "todo", "{v}");
    assert_eq!(v["command"]["result"]["dependants"], json!(["wr/3"]), "{v}");
    assert!(
        out.stderr
            .contains("wr/3 depends on wr/2 and won't start while it is closed"),
        "{out:?}"
    );
    assert!(
        out.stderr.contains("herd item set wr/3 --depends-on -wr/2"),
        "{out:?}"
    );
    assert_eq!(item(&r, "wr/2").await.unwrap().state.as_str(), "closed");
    let c = closings(&r, "wr/2").await;
    assert_eq!(c.len(), 1, "{c:?}");
    let p = c[0].payload.to_value();
    assert_eq!(p["from"], "todo", "{p}");
    assert_eq!(p["why"], "dropped from the plan", "{p}");
    assert_eq!(c[0].actor_kind, "local", "{:?}", c[0]);
    let v = r.rpc("items.get", json!({"item": "wr/3"})).await;
    assert_eq!(v["result"]["item"]["startable"], false, "{v}");

    // A closed item stays closed: closing it again changes nothing, and says so.
    let out = r.herd(None, None, &["item", "close", "wr/2"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stderr.contains("wr/2 was closed already"), "{out:?}");
    assert_eq!(closings(&r, "wr/2").await.len(), 1);

    // The note of 1 goes away too, and the owner closes it on the board, without a reason.
    std::fs::remove_file(&pr1).unwrap();
    until_item(&r, "wr/1", "note_lost", |i| {
        i.extra.to_value()["note_lost"] == "removed"
    })
    .await;
    let v = board_close(&mut r, "c_a42boardclose000001", json!({"item": "wr/1"})).await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(v["result"]["command"]["result"]["dependants"], json!([]));
    let c = closings(&r, "wr/1").await;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].payload.to_value()["why"], "closed by hand");
    assert_eq!(c[0].actor_kind, "owner", "{:?}", c[0]);
    let v = r.rpc("board.get", json!({})).await;
    let wr = v["result"]["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "wr")
        .cloned()
        .unwrap();
    assert_eq!(wr["counts"]["closed"], 2, "{wr}");

    // A done item stays done, from the shell and on the board; an unknown one is not found.
    let out = r.herd(None, None, &["item", "close", "wr/4"]).await;
    assert_eq!(out.code, 6, "{out:?}");
    assert!(out.stderr.contains("wr/4 is done"), "{out:?}");
    let v = board_close(&mut r, "c_a42boardclosedone01", json!({"item": "wr/4"})).await;
    assert_eq!(v["error"]["detail"]["reason"], "state", "{v}");
    assert_eq!(item(&r, "wr/4").await.unwrap().state.as_str(), "done");
    let out = r.herd(None, None, &["item", "close", "wr/9"]).await;
    assert_eq!(out.code, 5, "{out:?}");

    // The note of 2 comes back: herd clears the mark, and the item stays closed.
    write(&pr2, &note("title: PR 2 - Edges\nid: 2"));
    let i = until_item(&r, "wr/2", "note back", |i| {
        i.extra.to_value().get("note_lost").is_none()
    })
    .await;
    assert_eq!(i.state.as_str(), "closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a42_a_running_item_closes_once_its_worker_is_lost_and_never_from_a_session() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    assert_eq!(item(&r, "demo/3b").await.unwrap().state.as_str(), "running");

    // While its worker is live the item stays open, for the owner too.
    let v = board_close(&mut r, "c_a42boardcloselive01", json!({"item": "demo/3b"})).await;
    assert_eq!(v["error"]["code"], "precondition", "{v}");
    assert_eq!(v["error"]["detail"]["reason"], "live_session", "{v}");
    assert_eq!(v["error"]["detail"]["sessions"], json!([worker]), "{v}");
    assert_eq!(v["error"]["next"], format!("herd close {worker}"), "{v}");
    let out = r.herd(None, None, &["item", "close", "demo/3b"]).await;
    assert_eq!(out.code, 6, "{out:?}");

    // No session closes an item: not its own worker, not its plan's planner.
    for (pane, sid, who) in [
        (wpane.as_str(), worker.as_str(), "worker"),
        (ppane.as_str(), planner.as_str(), "planner"),
    ] {
        let out = r
            .herd(
                Some(pane),
                Some(sid),
                &["--json", "item", "close", "demo/3b"],
            )
            .await;
        assert_eq!(out.code, 3, "{who}: {out:?}");
        let v = json_of(&out);
        assert_eq!(v["command"]["status"], "refused", "{who}: {v}");
        assert_eq!(v["command"]["reason"], "not_allowed", "{who}: {v}");
    }
    assert_eq!(item(&r, "demo/3b").await.unwrap().state.as_str(), "running");
    assert!(closings(&r, "demo/3b").await.is_empty());

    // herdr restarts and the worker's agent is gone: its row ends lost, the item stays
    // running, and nothing will ever finish it.
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("herdr back", WAIT, || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    r.until("worker lost", WAIT, || async {
        r.session(&worker).await.state.as_str() == "lost"
    })
    .await;
    assert_eq!(item(&r, "demo/3b").await.unwrap().state.as_str(), "running");

    // From the owner's shell it closes now.
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "item",
                "close",
                "demo/3b",
                "--reason",
                "abandoned: its worker is gone",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["result"]["from"], "running", "{v}");
    let i = item(&r, "demo/3b").await.unwrap();
    assert_eq!(i.state.as_str(), "closed");
    let c = closings(&r, "demo/3b").await;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(
        c[0].payload.to_value()["why"],
        "abandoned: its worker is gone"
    );
    // The board shows it closed, and the close among the item's commands.
    let v = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(v["result"]["item"]["state"], "closed", "{v}");
    assert!(
        v["result"]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "item.close" && c["status"] == "done"),
        "{v}"
    );
}

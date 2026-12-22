//! A herdd restart keeps herd's own sessions (data.md section 5): on the fake herdr with
//! herdd in process. herdr makes a new terminal id for every terminal it opens, also for each
//! pane it brings back after a restart, and never gives one out again. So when herdr lists a
//! stored terminal again after herdd restarts, it is the same terminal in the same herdr: herd
//! reads, focuses and closes the session it started before the restart, at once, without
//! waiting out the reconnect grace. The close ends clean while Claude shuts down with no kind,
//! as Claude Code did on 20 Dec, instead of asking the agent to exit and then refusing to close
//! its pane. A herdr restart that gives the session's pane id back with a new terminal still
//! refuses: nothing is read, focused, typed into or closed (`stale_binding`).

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::Command;
use herdd::HerdrView;
use herdr_client::fake::KindLag;
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);

/// A reconnect grace no step below waits out: only the terminal tells herd that a binding
/// from before the restart is current.
const LONG_GRACE: Duration = Duration::from_secs(120);

/// `cmd.submit` by the owner on the web.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

async fn done(r: &Rig, id: &str) -> Command {
    r.wait_status(id, &["done", "failed", "unknown", "refused", "expired"], T)
        .await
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

/// The board's read of one pane: its text, or null.
async fn peek(r: &mut Rig, pane: &str) -> Value {
    let v = r.rpc("pane.peek", json!({"panes": [pane]})).await;
    v["result"]["panes"][0]["text"].clone()
}

/// Waits for a `herdr.connected` after the first `before`, then for two of herdr's answers.
async fn connected_again(r: &Rig, before: usize) {
    r.until("herdr connected again", T, || async {
        count(r, "herdr.connected").await > before
            && matches!(r.d().herdr(), HerdrView::Connected { .. })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// The texts herd typed into the agent `name`.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a41_after_a_herdd_restart_herd_reads_focuses_and_closes_its_session() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let before = r.session(&worker).await;
    let name = before.name.clone().unwrap();
    // Claude lists no kind for a while after `/exit`, as it did on 20 Dec.
    r.fake.set_kind_lag(KindLag {
        at_start: Duration::ZERO,
        at_exit: Duration::from_millis(600),
    });

    // herdd restarts; herdr keeps running, with the worker in its terminal.
    let connected = count(&r, "herdr.connected").await;
    r.shutdown().await;
    r.timings.reconnect_grace = LONG_GRACE;
    r.start().await;
    connected_again(&r, connected).await;
    let row = r.session(&worker).await;
    assert_eq!(
        (
            row.state.as_str(),
            row.terminal_id.as_deref(),
            row.pane_id.as_deref()
        ),
        ("live", before.terminal_id.as_deref(), Some(wpane.as_str())),
        "the binding is kept as it was: {row:?}"
    );
    assert_eq!(row.bound_at, before.bound_at, "and not made again");

    // The board reads the pane and offers to open it, within the grace.
    let text = peek(&mut r, &wpane).await;
    assert!(
        text.as_str().is_some_and(|t| !t.is_empty()),
        "herd reads its pane: {text}"
    );
    let s = listed(&mut r, &worker).await;
    assert_eq!(s["focusable"], true, "{s}");
    assert!(s["unavailable"].get("pane.focus").is_none(), "{s}");
    assert!(s.get("restored").is_none_or(|v| v == false), "{s}");

    // Open pane, by the session's id and by its pane id.
    for (i, reference) in [worker.as_str(), wpane.as_str()].into_iter().enumerate() {
        let id = format!("c_a41focus{i:016}");
        let v = owner_submit(&mut r, &id, "pane.focus", json!({"session": reference})).await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
        let c = done(&r, &id).await;
        assert_eq!(c.status.as_str(), "done", "{reference}: {c:?}");
        assert_eq!(c.session_id.as_deref(), Some(worker.as_str()));
    }
    let focused: Vec<String> = r
        .requests("pane.focus")
        .iter()
        .map(|q| q.params["pane_id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(focused, vec![wpane.clone(); 2]);

    // Close: herd types `/exit`, waits while herdr lists the agent with no kind, then closes
    // the pane the agent left.
    let id = "c_a41close0000000000001";
    let v = owner_submit(&mut r, id, "session.close", json!({"session": worker})).await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let result = c.result.unwrap().to_value();
    assert_eq!(
        (&result["forced"], &result["pane_closed"]),
        (&json!(false), &json!(true)),
        "{result}"
    );
    assert_eq!(
        prompts_to(&r, &name)
            .iter()
            .filter(|t| t.as_str() == "/exit")
            .count(),
        1,
        "one exit line"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
    assert!(
        !r.fake.with_model(|m| m.pane_exists(&wpane)),
        "no shell is left behind"
    );
    let ev = r.events().await;
    assert!(
        !ev.iter()
            .any(|e| e.session_id.as_deref() == Some(worker.as_str())
                && (e.kind == "signal.session.gone"
                    || e.kind == "notice.raised" && e.payload.to_value()["kind"] == "replaced")),
        "the session was never taken for lost"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a41_a_herdr_restart_that_gives_the_pane_id_back_still_refuses() {
    let mut r = Rig::prepared().await;
    // The observer never counts the worker absent: only the executor's checks stand between
    // the owner's close and the pane.
    r.timings.gone_after_misses = 100_000;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let before = r.session(&worker).await;
    let name = before.name.clone().unwrap();

    // herdr restarts: the pane ids come back, each with a new terminal. herdr brings Claude
    // back in the worker's pane with herd's name, and doesn't show its kind yet.
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    connected_again(&r, connected).await;
    r.fake.with_model(|m| {
        assert!(m.add_agent(&wpane, Some(&name), "claude", AgentStatus::Idle));
        assert!(m.set_agent_kind_reported(&wpane, false));
        m.set_screen(&wpane, &idle_screen());
    });
    tokio::time::sleep(r.timings.reconnect_grace + Duration::from_millis(300)).await;
    let row = r.session(&worker).await;
    assert_eq!(
        (row.state.as_str(), row.terminal_id.as_deref()),
        ("live", before.terminal_id.as_deref()),
        "the stored binding stays: {row:?}"
    );
    let now_terminal = r.fake.with_model(|m| {
        m.snapshot()
            .panes
            .items
            .into_iter()
            .find(|p| p.pane_id == wpane)
            .map(|p| p.terminal_id)
            .unwrap()
    });
    assert_ne!(Some(now_terminal), before.terminal_id, "a new terminal");

    // The board doesn't read the pane.
    assert_eq!(peek(&mut r, &wpane).await, Value::Null);
    // The owner's close (forced, so no exit line can be the reason) closes nothing.
    let from = r.requests("pane.close").len();
    let typed = prompts_to(&r, &name).len();
    let id = "c_a41stale0000000000001";
    let v = owner_submit(
        &mut r,
        id,
        "session.close",
        json!({"session": worker, "force": true}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("stale_binding")),
        "{c:?}"
    );
    let why = c.result.unwrap().to_value()["why"].clone();
    assert!(
        why.as_str()
            .is_some_and(|w| w.contains("terminal") && w.contains(&wpane)),
        "the pane holds another terminal: {why}"
    );
    assert_eq!(r.requests("pane.close").len(), from, "no pane.close");
    assert!(r.fake.with_model(|m| m.pane_exists(&wpane)));
    assert_eq!(prompts_to(&r, &name).len(), typed, "nothing typed");
    assert_ne!(r.session(&worker).await.state.as_str(), "exited");
}

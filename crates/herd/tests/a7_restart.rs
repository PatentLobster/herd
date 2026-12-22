//! Story step 7: restarts.

mod common;

use std::time::Duration;

use common::*;
use herdd::HerdrView;
use herdr_client::fake::{LaunchOutcome, LaunchPlan};
use herdr_client::AgentStatus;
use serde_json::json;

fn notices_naming(events: &[herd_store::model::Event], id: &str) -> usize {
    events
        .iter()
        .filter(|e| e.kind == "notice.raised" && e.payload.as_str().contains(id))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_herdd_restart_keeps_everything() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    // The owner's inbox cursor and the planner's consumer.
    let read = r
        .rpc(
            "events.read",
            json!({"inbox": true, "ack": true, "limit": 1000}),
        )
        .await;
    assert!(read.get("result").is_some(), "{read}");
    assert_eq!(
        r.herd(Some(&ppane), Some(&planner), &["events"]).await.code,
        0
    );
    let store = r.d().store().clone();
    let cursors = |s: herd_store::Store, planner: String| async move {
        s.read(move |v| Ok::<_, herd_store::Error>((v.consumer("inbox")?, v.consumer(&planner)?)))
            .await
            .unwrap()
    };
    let before = cursors(store.clone(), planner.clone()).await;
    assert!(before.0.is_some() && before.1.is_some());
    // An approved command held for the next poll: close the worker while its composer
    // shows a draft (the gate holds it).
    r.fake
        .with_model(|m| m.set_screen(&wpane, &sample("idle-unsent")));
    let out = r.herd(None, None, &["--json", "close", &worker]).await;
    let close_id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&close_id).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        r.command(&close_id).await.status.as_str(),
        "approved",
        "held by the gate"
    );
    // A start held by a hanging agent.start.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3c", "--title", "c", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0);
    r.fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Hang,
    });
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3c"],
        )
        .await;
    let hang = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&hang).await;
    r.wait_status(&hang, &["running"], Duration::from_secs(10))
        .await;
    r.until("agent.start sent", Duration::from_secs(10), || async {
        r.requests("agent.start")
            .iter()
            .any(|q| q.params["name"] == "demo-3c")
    })
    .await;
    let epoch = store.identity().epoch.clone();
    let head = store.head();
    let (sessions, items) = (
        r.sessions()
            .await
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        r.d()
            .store()
            .read(|v| v.items(&Default::default()))
            .await
            .unwrap()
            .len(),
    );
    let report = r.shutdown().await;
    assert_eq!(report.dropped_running, vec![hang.clone()], "{report:?}");
    // Start again on the same home.
    r.fake.on_agent_start(ready_plan());
    r.start().await;
    let c = r.command(&hang).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("unknown", Some("shutdown")),
        "{c:?}"
    );
    let ev = r.events().await;
    assert_eq!(
        notices_naming(&ev, &hang),
        1,
        "exactly one notice naming it"
    );
    assert_eq!(r.d().store().identity().epoch, epoch, "same epoch");
    assert!(r.d().store().head().seq > head.seq, "seq continues");
    assert_eq!(
        r.d()
            .store()
            .read(|v| v.items(&Default::default()))
            .await
            .unwrap()
            .len(),
        items
    );
    let after = cursors(r.d().store().clone(), planner.clone()).await;
    assert_eq!(
        after.0.as_ref().map(|c| c.seq),
        before.0.as_ref().map(|c| c.seq),
        "the owner's inbox cursor"
    );
    assert_eq!(
        after.1.as_ref().map(|c| c.seq),
        before.1.as_ref().map(|c| c.seq),
        "the planner's consumer"
    );
    r.until("herdr again", Duration::from_secs(10), || async {
        matches!(r.d().herdr(), HerdrView::Connected { .. })
    })
    .await;
    // Every row is kept, and nothing from before the restart lands after it. herdd's last look
    // at herdr before it stopped may have come after the start ended `unknown`, and then bound
    // the agent the hanging `agent.start` left in herd's pane to the start's row (data.md
    // section 5, order 3). If it did not, herd placed that pane before this connection to
    // herdr, so once herdr lists the agent it is a new row herd did not start, and the start's
    // row stays unbound.
    let sid = c.session_id.clone().unwrap();
    let restarted = ev
        .iter()
        .find(|e| e.seq > head.seq && e.kind == "herdd.started")
        .unwrap()
        .seq;
    let bound_before = ev.iter().any(|e| {
        e.kind == "session.bound"
            && e.session_id.as_deref() == Some(sid.as_str())
            && e.seq > head.seq
            && e.seq < restarted
    });
    let polls = r.requests("agent.list").len();
    if bound_before {
        // Two more polls: the first one since herdr was connected again is written.
        r.until("herd looked at herdr", Duration::from_secs(10), || async {
            r.requests("agent.list").len() >= polls + 2
        })
        .await;
    } else {
        r.until(
            "the agent left in herd's pane",
            Duration::from_secs(10),
            || async { r.sessions().await.len() > sessions.len() },
        )
        .await;
    }
    let rows = r.sessions().await;
    assert!(
        sessions.iter().all(|id| rows.iter().any(|s| &s.id == id)),
        "{rows:?}"
    );
    let start = r.session(&sid).await;
    if bound_before {
        assert_eq!(rows.len(), sessions.len(), "{rows:?}");
        assert_eq!(start.state.as_str(), "live", "{start:?}");
        assert!(start.terminal_id.is_some(), "{start:?}");
    } else {
        assert_eq!(rows.len(), sessions.len() + 1, "{rows:?}");
        let left = rows.iter().find(|s| !sessions.contains(&s.id)).unwrap();
        assert_eq!(left.name.as_deref(), Some("demo-3c"), "{left:?}");
        assert_eq!(left.role, None, "{left:?}");
        assert_eq!(left.pane_id, start.pane_id, "{left:?}");
        assert_eq!(start.terminal_id, None, "{start:?}");
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        notices_naming(&r.events().await, &hang),
        1,
        "no second notice after the restart"
    );
    // The approved close runs after the start once the gate lets it.
    r.fake.with_model(|m| m.set_screen(&wpane, &idle_screen()));
    let c = r
        .wait_status(
            &close_id,
            &["done", "failed", "unknown"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        c.result.unwrap().to_value()["forced"],
        false,
        "a clean exit"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_herdr_restart_rebinds_by_pane() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("lost and back", Duration::from_secs(10), || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    assert!(count(&r, "herdr.lost").await >= 1);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !r.kinds().await.iter().any(|k| k == "signal.session.gone"),
        "no session.gone in the grace"
    );
    // The worker's agent comes back in its pane: re-bound by order 2c, restored.
    assert!(r
        .fake
        .with_model(|m| m.add_agent(&wpane, Some(&name), "claude", AgentStatus::Idle)));
    r.until("re-bound", Duration::from_secs(5), || async {
        r.events().await.iter().any(|e| {
            e.kind == "session.bound"
                && e.session_id.as_deref() == Some(worker.as_str())
                && e.payload.to_value()["restored"] == true
        })
    })
    .await;
    let w = r.session(&worker).await;
    assert_eq!(w.state.as_str(), "live");
    assert_eq!(w.pane_id.as_deref(), Some(wpane.as_str()));
    assert_eq!(w.perm, None, "perm NULL after a restore herd did not start");
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.session_id.as_deref() == Some(worker.as_str())
        && e.payload.to_value()["kind"] == "restored"));
    // The planner's agent never returns: lost (pane kept) and session.gone after the grace.
    r.until("planner lost", Duration::from_secs(10), || async {
        r.session(&planner).await.state.as_str() == "lost"
    })
    .await;
    let p = r.session(&planner).await;
    assert_eq!(
        p.pane_id.as_deref(),
        Some(ppane.as_str()),
        "a lost row keeps its pane"
    );
    assert!(r
        .events()
        .await
        .iter()
        .any(|e| e.kind == "signal.session.gone"
            && e.session_id.as_deref() == Some(planner.as_str())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_spool_replays_after_restart() {
    let mut r = Rig::ready().await;
    let (_planner, _ppane, worker, wpane, _) = r.worker().await;
    r.shutdown().await;
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["--json", "item", "set", "demo/3b", "ticket=ACME-123"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["spooled"], true);
    assert!(out.stderr.contains("not checked yet"), "{out:?}");
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["milestone", "draft", "demo/3b", "-m", "offline"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["milestone", "ready", "demo/3b"],
        )
        .await;
    assert_eq!(out.code, 4, "a ready milestone is never spooled: {out:?}");
    // wire.md section 9: a record without its item is never spooled (nothing is resolved
    // at replay, when the pane may belong to another session).
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["milestone", "blocked", "-m", "x"],
        )
        .await;
    assert_eq!(out.code, 4, "{out:?}");
    assert!(out.stderr.contains("name the item"), "{out:?}");
    let spool = r.home.home.spool_dir();
    assert_eq!(
        std::fs::read_dir(&spool)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().is_file())
            .count(),
        2
    );
    std::fs::write(spool.join("c_01JBADBADBADBADBADBADBAD00.json"), "{not json").unwrap();
    // A file of another revision (written by an upgraded CLI) waits for a herdd that speaks
    // it; a hand-made milestone without its item is rejected.
    let ctx = herd_protocol::Ctx {
        session: Some(worker.clone()),
        pane: Some(wpane.clone()),
        ..herd_protocol::Ctx::default()
    };
    let spooled = |id: &str, params: serde_json::Value| {
        herd_protocol::spool::SpoolFile::new(
            "cli-1",
            herd_protocol::types::CmdSubmitParams {
                id: id.to_string(),
                kind: "item.milestone".into(),
                params: params.as_object().cloned().unwrap(),
                expires_at: None,
                wait_ms: None,
                dry_run: false,
            },
            Some(ctx.clone()),
            herd_protocol::format_ms(herd_store::inject::Clock::now_ms(
                &herd_store::inject::SystemClock,
            )),
        )
    };
    let mut newer = spooled(
        "c_01JNEWERREVISION00000001",
        json!({"milestone": "blocked", "item": "demo/3b"}),
    );
    newer.rev += 1;
    let newer_path = spool.join("c_01JNEWERREVISION00000001.json");
    std::fs::write(&newer_path, serde_json::to_vec(&newer).unwrap()).unwrap();
    let no_item = spooled(
        "c_01JNOITEMSPOOLED00000001",
        json!({"milestone": "blocked"}),
    );
    std::fs::write(
        spool.join("c_01JNOITEMSPOOLED00000001.json"),
        serde_json::to_vec(&no_item).unwrap(),
    )
    .unwrap();
    r.start().await;
    let item = r
        .d()
        .store()
        .read(|v| v.item("demo/3b"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.ticket.as_deref(), Some("ACME-123"));
    assert_eq!(item.state.as_str(), "draft");
    let ev = r.events().await;
    let changed = ev
        .iter()
        .find(|e| e.kind == "item.changed" && e.channel == "spool")
        .expect("item.changed on spool");
    assert!(changed.payload.to_value()["spooled_at"].is_string());
    assert_eq!(changed.actor_kind, "session");
    let ms = ev.iter().find(|e| e.kind == "item.milestone").unwrap();
    assert_eq!(ms.channel, "spool");
    assert!(ms.payload.to_value()["spooled_at"].is_string());
    assert!(ev.iter().any(|e| e.kind == "spool.rejected"));
    assert!(spool
        .join("rejected/c_01JBADBADBADBADBADBADBAD00.json")
        .exists());
    assert!(spool
        .join("rejected/c_01JNOITEMSPOOLED00000001.json")
        .exists());
    tokio::time::sleep(Duration::from_millis(600)).await;
    let left: Vec<_> = std::fs::read_dir(&spool)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            p.is_file().then_some(p)
        })
        .collect();
    assert_eq!(
        left,
        vec![newer_path],
        "applied files are removed; the newer one waits"
    );
    assert!(
        !r.events().await.iter().any(|e| e.kind == "spool.rejected"
            && e.payload.as_str().contains("c_01JNEWERREVISION00000001")),
        "a version is no reason to reject"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_a_session_keeps_its_start_version_across_a_herdd_restart() {
    // Claude updates itself to a version without a composer set while a worker
    // runs, and herdd restarts. The worker's row keeps the version it started with, so a
    // close still types the exit line (`forced: false`) instead of failing closed into a
    // pane kill; a new start probes the binary again and is refused `no_composer`.
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, _wpane, _) = r.worker().await;
    assert_eq!(
        r.session(&worker).await.harness_version.as_deref(),
        Some(CLAUDE)
    );
    r.versions.set("claude", "2.1.331");
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &worker])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    let c = r
        .wait_status(
            &cid,
            &["done", "failed", "unknown"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        c.result.unwrap().to_value()["forced"],
        false,
        "typed, not killed"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3c", "--title", "c", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3c"],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(json_of(&out)["command"]["reason"], "no_composer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_a_report_blocked_by_the_sandbox_is_spooled() {
    // harness.md section 6: a sandboxed agent cannot reach herdd's socket (the connect
    // fails with EACCES or EPERM) and reports through the spool. herd starts Codex outside
    // its sandbox; the spool path stays for any sandboxed agent. Verbs that cannot be
    // spooled still exit 4 with the sandbox message.
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::prepared().await;
    let run = r.home.home.run_dir();
    std::fs::create_dir_all(&run).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = r
        .herd(
            None,
            Some("s_01JSANDBOXEDWORKER000001"),
            &[
                "--json",
                "milestone",
                "draft",
                "demo/3b",
                "-m",
                "from the sandbox",
            ],
        )
        .await;
    let blocked = r
        .herd(None, None, &["--json", "events", "--since", "0"])
        .await;
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["spooled"], true, "{out:?}");
    assert!(out.stderr.contains("sandbox"), "{out:?}");
    let files: Vec<_> = std::fs::read_dir(r.home.home.spool_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(files.len(), 1, "one spool file");
    assert_eq!(blocked.code, 4, "{blocked:?}");
    assert!(blocked.stderr.contains("sandbox"), "{blocked:?}");
}

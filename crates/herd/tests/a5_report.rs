//! Story step 5: the started session reports back.

mod common;

use std::time::Duration;

use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_worker_reports_and_planner_wakes_by_wait() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let me = |args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        (wpane.clone(), worker.clone(), a)
    };
    let (p, s, a) = me(&["--json", "whoami"]);
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let out = r.herd(Some(&p), Some(&s), &a).await;
    assert_eq!(out.code, 0);
    let v = json_of(&out);
    assert_eq!(v["actor"]["kind"], "session");
    assert_eq!(v["actor"]["id"], worker.as_str());
    assert_eq!(v["session"]["id"], worker.as_str());
    assert_eq!(v["role"], "worker");
    assert_eq!(v["item"], "demo/3b");
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["item", "set", "demo/3b", "ticket=ACME-123"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let item = r
        .d()
        .store()
        .read(|v| v.item("demo/3b"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.ticket.as_deref(), Some("ACME-123"));
    // The planner's inbox is read up to now, then a wait starts before the milestone.
    let out = r.herd(Some(&ppane), Some(&planner), &["events"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let wait = r.herd_bg(
        Some(&ppane),
        Some(&planner),
        &["events", "--wait", "--wait-timeout", "10", "--jsonl"],
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["milestone", "draft", "-m", "draft ready"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let item = r
        .d()
        .store()
        .read(|v| v.item("demo/3b"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.state.as_str(), "draft", "running -> draft");
    let got = tokio::time::timeout(Duration::from_secs(8), wait)
        .await
        .expect("the wait returns")
        .unwrap();
    assert_eq!(got.code, 0, "{got:?}");
    assert!(got.stdout.contains("\"item.milestone\""), "{got:?}");
    assert!(
        got.elapsed < Duration::from_secs(5),
        "woke at the milestone: {:?}",
        got.elapsed
    );
    // The worker's own events do not show its milestone.
    let own = r
        .herd(Some(&wpane), Some(&worker), &["events", "--jsonl"])
        .await;
    assert_eq!(own.code, 0);
    assert!(!own.stdout.contains("\"item.milestone\""), "{own:?}");
    // A report reaches the planner's inbox.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(b"the widget is added\n"),
            &["report"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let inbox = r
        .herd(Some(&ppane), Some(&planner), &["events", "--jsonl"])
        .await;
    assert!(inbox.stdout.contains("\"item.report\""), "{inbox:?}");
    // Nothing new: the wait times out with exit 10.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["events", "--wait", "--wait-timeout", "1"],
        )
        .await;
    assert_eq!(out.code, 10, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_identity_comes_from_the_pane() {
    let mut r = Rig::ready().await;
    let (planner, _ppane, worker, wpane, _) = r.worker().await;
    // A wrong HERD_SESSION in a session's pane: local, and its events say ctx_mismatch.
    let out = r
        .herd(Some(&wpane), Some(&planner), &["--json", "whoami"])
        .await;
    assert_eq!(json_of(&out)["actor"]["kind"], "local");
    let out = r
        .herd(
            Some(&wpane),
            Some(&planner),
            &["item", "set", "demo/3b", "note=x"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let ev = r.events().await;
    let changed = ev
        .iter()
        .rev()
        .find(|e| e.kind == "item.changed")
        .expect("item.changed");
    assert_eq!(
        changed.payload.to_value()["ctx_mismatch"],
        true,
        "{}",
        changed.payload.as_str()
    );
    assert_eq!(changed.actor_kind, "local");
    // An unknown pane: local.
    let out = r.herd(Some("w9:p9"), None, &["--json", "whoami"]).await;
    assert_eq!(json_of(&out)["actor"]["kind"], "local");
    // The right pane and session: the worker.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["--json", "whoami"])
        .await;
    assert_eq!(json_of(&out)["actor"]["id"], worker.as_str());
    // A local caller without REF: exit 5.
    let out = r.herd(None, None, &["milestone", "draft"]).await;
    assert_eq!(out.code, 5, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_rights_and_owner_confirmed_records() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let plan_planner = |r: &Rig| {
        let store = r.d().store().clone();
        async move {
            store
                .read(|v| v.plan("demo"))
                .await
                .unwrap()
                .unwrap()
                .planner_session_id
        }
    };
    // data.md section 4: a planner moves items, but sends no milestones or reports.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "milestone", "draft", "demo/3b"],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(json_of(&out)["command"]["reason"], "not_allowed");
    // A worker creates no items.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &[
                "item", "add", "demo", "9z", "--title", "x", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    // plan.register over a live planner is owner-confirmed: suggested, nothing changes.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["--json", "register", "demo"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(plan_planner(&r).await.as_deref(), Some(planner.as_str()));
    // The planner keeps its rights meanwhile.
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
    // The owner approves it: the worker becomes the planner.
    let a = r.approve(&cid).await;
    assert_eq!(a["result"]["command"]["status"], "done", "{a}");
    assert_eq!(plan_planner(&r).await.as_deref(), Some(worker.as_str()));
    // The planner registering its own plan again changes nothing and needs no owner.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["--json", "register", "demo"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_a_register_from_a_session_that_ended_is_not_applied() {
    // The worker asks to take the plan over; it exits before the owner looks. Approving
    // would hand the plan to an exited session and strip the live planner for nothing.
    let mut r = Rig::ready().await;
    let (planner, _ppane, worker, wpane, _) = r.worker().await;
    let out = r
        .herd(Some(&wpane), Some(&worker), &["--json", "register", "demo"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.fake.with_model(|m| m.exit_agent(&wpane));
    r.until("the worker ended", Duration::from_secs(5), || async {
        r.session(&worker).await.state.as_str() != "live"
    })
    .await;
    let a = r.rpc("cmd.approve", serde_json::json!({"id": cid})).await;
    assert_eq!(a["error"]["code"], "precondition", "{a}");
    assert_eq!(a["error"]["detail"]["reason"], "state", "{a}");
    assert_eq!(r.command(&cid).await.status.as_str(), "suggested");
    let plan = r
        .d()
        .store()
        .read(|v| v.plan("demo"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.planner_session_id.as_deref(), Some(planner.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_herd_ask_puts_the_session_under_needs_you() {
    let mut r = Rig::ready().await;
    let (_planner, _ppane, worker, wpane, _) = r.worker().await;
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let s = r.session(&worker).await;
    assert_eq!(s.status.as_str(), "blocked");
    assert_eq!(s.blocked_kind.map(|k| k.as_str()), Some("question"));
    assert_eq!(s.blocked_text.as_deref(), Some("which database?"));
    let board = r.rpc("board.get", serde_json::json!({})).await;
    let rows = board["result"]["sections"]["needs_you"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["why"] == "blocked" && row["session"]["id"] == worker.as_str()),
        "{board}"
    );
    // From a shell: not a herd session.
    let out = r.herd(None, None, &["ask", "-m", "hello"]).await;
    assert_eq!(out.code, 5, "{out:?}");
    // `herd tell` is a built-in verb now, not the extension lookup: the
    // worker leaves its planner a message (a5_verbs has the whole story).
    let out = r
        .herd(Some(&wpane), Some(&worker), &["tell", "demo", "-m", "hi"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
}

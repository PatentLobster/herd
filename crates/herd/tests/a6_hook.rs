//! Story step 6: `herd hook <harness> <event>`.

mod common;

use std::time::Duration;

use common::*;
use herdr_client::AgentStatus;
use serde_json::{json, Value};

fn hook_log(r: &Rig) -> Vec<String> {
    std::fs::read_to_string(r.home.home.hook_log())
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn elapsed_of(line: &str) -> f64 {
    line.split("elapsed_ms=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no elapsed_ms in {line}"))
}

fn permission_request(harness_session: &str) -> Vec<u8> {
    json!({
        "hook_event_name": "PermissionRequest",
        "session_id": harness_session,
        "transcript_path": "/home/user/.claude/projects/x/t.jsonl",
        "permission_mode": "auto",
        "tool_name": "Bash",
        "tool_input": {"command": "rm -rf build"}
    })
    .to_string()
    .into_bytes()
}

async fn run_case(
    r: &Rig,
    args: &[&str],
    pane: Option<&str>,
    session: Option<&str>,
    stdin: Vec<u8>,
    what: &str,
) {
    let before = hook_log(r).len();
    let out = r.herd_in(pane, session, Some(&stdin), args).await;
    assert_eq!(out.code, 0, "{what}: {out:?}");
    assert!(out.stdout.is_empty(), "{what}: {out:?}");
    assert!(
        out.elapsed < Duration::from_secs(1),
        "{what}: wall clock {:?}",
        out.elapsed
    );
    let log = hook_log(r);
    assert_eq!(log.len(), before + 1, "{what}: one log line");
    let ms = elapsed_of(log.last().unwrap());
    assert!(ms < 150.0, "{what}: herd's own time {ms} ms");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a6_hook_fails_open_within_budget() {
    let mut r = Rig::ready().await;
    let pr = permission_request("00000000-0000-4000-8000-000000000000");
    type Case<'a> = (
        &'a str,
        Vec<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Vec<u8>,
    );
    let cases: Vec<Case> = vec![
        (
            "bad stdin",
            vec!["hook", "claude", "blocked"],
            Some("w9:p9"),
            None,
            b"not json".to_vec(),
        ),
        (
            "unknown harness",
            vec!["hook", "nope", "blocked"],
            Some("w9:p9"),
            None,
            pr.clone(),
        ),
        (
            "a non-herd pane",
            vec!["hook", "claude", "blocked"],
            Some("w9:p9"),
            None,
            pr.clone(),
        ),
    ];
    for (what, args, pane, session, stdin) in cases {
        run_case(&r, &args, pane, session, stdin, what).await;
    }
    // Daemon down.
    r.shutdown().await;
    run_case(
        &r,
        &["hook", "claude", "blocked"],
        Some("w9:p9"),
        Some("s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"),
        pr.clone(),
        "daemon down",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a6_hook_records_permission_request_as_blocked() {
    let mut r = Rig::ready().await;
    let (_planner, _ppane, worker, wpane, _) = r.worker().await;
    let hs = r.session(&worker).await.harness_session_id.unwrap();
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&permission_request(&hs)),
            &["hook", "claude", "blocked"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.is_empty());
    let s = r.session(&worker).await;
    assert_eq!(s.status.as_str(), "blocked");
    assert_eq!(s.blocked_kind.map(|k| k.as_str()), Some("permission"));
    let sid = worker.clone();
    let inc = r
        .d()
        .store()
        .read(move |v| v.open_blocked(&sid))
        .await
        .unwrap()
        .expect("open blocked");
    assert_eq!(inc.source, "report");
    let ev = r.events().await;
    assert!(ev.iter().any(|e| e.kind == "session.status"
        && e.session_id.as_deref() == Some(worker.as_str())
        && e.payload.to_value()["status"] == "blocked"
        && e.payload.to_value()["blocked_kind"] == "permission"));
    // It stays blocked across three polls where herdr says idle; needs_you each time.
    assert_eq!(
        r.fake
            .with_model(|m| m.snapshot())
            .agents
            .items
            .iter()
            .find(|a| a.pane_id == wpane)
            .unwrap()
            .agent_status,
        AgentStatus::Idle
    );
    for _ in 0..3 {
        let mut polls = 0;
        let start = r.requests("agent.list").len();
        while polls < 1 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            polls = r.requests("agent.list").len() - start;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(r.session(&worker).await.status.as_str(), "blocked");
        let b = r.rpc("board.get", json!({})).await;
        let rows = b["result"]["sections"]["needs_you"]
            .as_array()
            .unwrap()
            .clone();
        assert!(
            rows.iter()
                .any(|row| row["why"] == "blocked" && row["key"] == format!("session:{worker}")),
            "{b}"
        );
    }
    // herdr working closes it.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    let sid = worker.clone();
    assert!(
        r.d()
            .store()
            .read(move |v| v.open_blocked(&sid))
            .await
            .unwrap()
            .is_none(),
        "closed at working"
    );
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until("idle", Duration::from_secs(5), || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;
    // A fresh block, then `herd close` (no force): the pane closes at once, no prompt.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&permission_request(&hs)),
            &["hook", "claude", "blocked"],
        )
        .await;
    assert_eq!(out.code, 0);
    r.until("blocked again", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "blocked"
    })
    .await;
    r.fake.clear_requests();
    let out = r.herd(None, None, &["--json", "close", &worker]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed"], Duration::from_secs(5))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.as_ref().unwrap().to_value()["forced"], true);
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == wpane.as_str()));
    assert!(
        r.requests("agent.prompt").is_empty(),
        "no clean exit typed into a blocked session"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a6_hook_prints_contract_on_session_start() {
    let mut r = Rig::ready().await;
    let (_planner, _ppane, worker, wpane, _) = r.worker().await;
    let hs = r.session(&worker).await.harness_session_id.unwrap();
    let payload = |id: &str, source: &str, mode: &str| {
        json!({"hook_event_name": "SessionStart", "session_id": id, "source": source,
               "transcript_path": "/home/user/.claude/projects/x/t.jsonl", "permission_mode": mode})
        .to_string()
        .into_bytes()
    };
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&payload(&hs, "startup", "bypassPermissions")),
            &["hook", "claude", "session-start"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v: Value =
        serde_json::from_str(out.stdout.trim()).unwrap_or_else(|_| panic!("JSON: {out:?}"));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    let contract = std::fs::read_to_string(r.home.home.contract_file(&worker)).unwrap();
    assert!(
        ctx.contains(contract.lines().next().unwrap()),
        "the contract header is printed"
    );
    assert!(
        ctx.contains(contract.trim_end()),
        "the whole contract is printed"
    );
    let seen = std::fs::read_to_string(r.home.home.seen_sessions_log()).unwrap();
    assert!(seen.contains(&worker) && seen.contains(&hs));
    // The report reached herdd: the permission mode it carried is stored.
    r.until("perm from the report", Duration::from_secs(5), || async {
        r.session(&worker).await.perm.as_deref() == Some("unattended")
    })
    .await;
    // Another harness session id with source startup: nothing printed (H5).
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&payload(
                "11111111-1111-4111-8111-111111111111",
                "startup",
                "auto",
            )),
            &["hook", "claude", "session-start"],
        )
        .await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.is_empty(), "{out:?}");
    // A mode the manifest does not map ([hooks.perm_map]): NULL and a notice.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(&payload(&hs, "resume", "acceptEdits")),
            &["hook", "claude", "session-start"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("perm unknown", Duration::from_secs(5), || async {
        r.session(&worker).await.perm.is_none()
    })
    .await;
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.session_id.as_deref() == Some(worker.as_str())
        && e.payload.to_value()["kind"] == "perm_unknown"));
}

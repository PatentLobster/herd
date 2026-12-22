//! Pi as a worker on the fake herdr: herd's own extension
//! installed per session with `-e`, the gate herdd answers (`herd hook pi gate`), a failed
//! model call reported from Pi's stopReason so herd does not read the turn as done, the
//! session file kept for a resume, and no typed wake for a harness that has its own channel.

mod common;

use std::time::Duration;

use common::*;
use herd_composer::ReadKind;
use herd_protocol::IncidentKind;
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const MODEL: &str = "openai/gpt-5.6-luna";

fn pi_idle() -> String {
    herd_composer::samples::screen("pi", "1.6.1", "idle_empty", ReadKind::VisibleAnsi)
        .expect("Pi idle sample")
        .to_string()
}

/// A rig whose workers may run Pi in mode `allow`, with the profile's model, a plan `demo`
/// and items `demo/p1` and `demo/p2` made from a local shell.
async fn pi_rig(allow: &str, wake_grace: Option<Duration>) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(pi_idle()),
            session: None,
        },
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(300),
        then: AgentStatus::Idle,
        screen_after: Some(pi_idle()),
    });
    // herdr 0.9.5 reads Pi's argv0 and no argv: its node process renames itself.
    fake.with_model(|m| m.hide_argv("pi"));
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("profile.toml", "roles.worker.allow.pi", allow.into())
            .set("profile.toml", "roles.worker.models.pi", MODEL.into())
    })
    .await;
    r.versions.set("pi", "1.6.1");
    r.timings.wake_grace_override = wake_grace;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo"],
        )
        .await;
    assert_eq!(out.code, 0, "register: {out:?}");
    for key in ["p1", "p2"] {
        let out = r
            .herd(
                None,
                None,
                &["item", "add", "demo", key, "--title", "W", "--kind", "task"],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
    }
    r
}

/// `herd spawn demo/<key> --harness pi --perm <perm>`, approved; returns (session, pane).
async fn spawn_pi(r: &mut Rig, key: &str, perm: &str) -> (String, String) {
    let item = format!("demo/{key}");
    let out = r
        .herd(
            None,
            None,
            &["--json", "spawn", &item, "--harness", "pi", "--perm", perm],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await;
    assert_eq!(c.status.as_str(), "done", "Pi start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    r.until("the first turn rests", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    (sid, pane)
}

/// `herd hook pi <event>` from the worker's pane with `payload` on stdin.
async fn hook(r: &Rig, pane: &str, sid: &str, event: &str, payload: Value) -> String {
    let body = payload.to_string();
    let out = r
        .herd_in(
            Some(pane),
            Some(sid),
            Some(body.as_bytes()),
            &["hook", "pi", event],
        )
        .await;
    assert_eq!(out.code, 0, "a hook always exits 0: {out:?}");
    out.stdout
}

async fn decision(r: &Rig, pane: &str, sid: &str, payload: Value) -> Option<String> {
    let out = hook(r, pane, sid, "gate", payload).await;
    let line = out.lines().next()?.to_string();
    let v: Value = serde_json::from_str(&line).expect("one JSON line");
    Some(v["decision"].as_str().unwrap().to_string())
}

async fn open_incidents(r: &Rig, sid: &str, kind: IncidentKind) -> usize {
    let sid = sid.to_string();
    r.d()
        .store()
        .read(move |v| v.incidents_of(None, Some(&sid)))
        .await
        .unwrap()
        .iter()
        .filter(|i| i.closed_at.is_none() && i.kind == kind.as_str())
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_a_a_pi_worker_starts_with_herds_extension_and_the_contract_flag() {
    let mut r = pi_rig("ask", None).await;
    let (sid, _pane) = spawn_pi(&mut r, "p1", "ask").await;
    let s = r.session(&sid).await;
    assert_eq!(s.harness, "pi");
    // The argv herdr could not read is a step of the result, not a mismatch.
    let start_cmd = r
        .d()
        .store()
        .read(|v| {
            v.commands(&herd_store::model::CommandFilter {
                kind: Some(herd_protocol::CommandKind::SessionStart),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    let res = start_cmd[0].result.clone().unwrap().to_value();
    assert!(
        res["steps"]
            .as_array()
            .unwrap()
            .contains(&json!({"argv": "unreadable"})),
        "{res}"
    );
    assert_eq!(s.model.as_deref(), Some(MODEL));
    // The extension, word for word, and herd.json naming the daemon's own binary.
    let integ = r.home.home.integration_dir("pi");
    let shipped =
        std::fs::read_to_string(herd_testkit::workspace_root().join("extensions/pi/herd.ts"))
            .unwrap();
    assert_eq!(
        std::fs::read_to_string(integ.join("herd.ts")).unwrap(),
        shipped
    );
    let j: Value =
        serde_json::from_str(&std::fs::read_to_string(integ.join("herd.json")).unwrap()).unwrap();
    assert_eq!(j["herd"], path_str(&herd_bin()));
    // The start argv: name, trust skipped, the extension, its gate, the contract, the
    // pre-assigned id, the model. Nothing under Pi's own configuration.
    let start = r.requests("agent.start");
    assert_eq!(start.len(), 1);
    let p = &start[0].params;
    assert_eq!(p["kind"], "pi");
    let args: Vec<String> = p["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    let canon = std::fs::canonicalize(&integ).unwrap();
    let contract = std::fs::canonicalize(r.home.home.contract_file(&sid)).unwrap();
    let hs = s.harness_session_id.clone().expect("pre-assigned id");
    assert_eq!(
        args,
        vec![
            "--name".to_string(),
            s.name.clone().unwrap(),
            "--no-approve".into(),
            "-e".into(),
            format!("{}/herd.ts", path_str(&canon)),
            "--herd-gate".into(),
            "ask".into(),
            "--append-system-prompt".into(),
            path_str(&contract),
            "--session-id".into(),
            hs,
            "--model".into(),
            MODEL.into(),
        ]
    );
    assert!(!args.iter().any(|a| a.contains(".pi/agent")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_b_the_gate_answers_from_the_stricter_mode_and_fails_closed() {
    let mut r = pi_rig("reviewed", None).await;
    let (ask_sid, ask_pane) = spawn_pi(&mut r, "p1", "ask").await;
    let (rev_sid, rev_pane) = spawn_pi(&mut r, "p2", "reviewed").await;
    let hs_ask = r.session(&ask_sid).await.harness_session_id.unwrap();
    let hs_rev = r.session(&rev_sid).await.harness_session_id.unwrap();
    let q = |hs: &str, tool: &str, gate: &str, builtin: bool| json!({"session_id": hs, "tool_name": tool, "gate": gate, "builtin": builtin, "parent": false});
    // Mode ask: every tool asks, a read included; the extension's `off` cannot loosen it.
    for (tool, gate) in [
        ("bash", "ask"),
        ("read", "reviewed"),
        ("write", "off"),
        ("codemode", "ask"),
        ("mcp__srv__touch_file", "off"),
    ] {
        assert_eq!(
            decision(
                &r,
                &ask_pane,
                &ask_sid,
                q(&hs_ask, tool, gate, tool == "read")
            )
            .await
            .as_deref(),
            Some("ask"),
            "{tool} at --herd-gate {gate}"
        );
    }
    // Mode reviewed: Pi's own read-only tools pass, everything else asks, and a tool that
    // only carries a built-in's name asks too.
    for (tool, builtin, want) in [
        ("read", true, "allow"),
        ("grep", true, "allow"),
        ("find", true, "allow"),
        ("ls", true, "allow"),
        ("read", false, "ask"),
        ("bash", true, "ask"),
        ("edit", true, "ask"),
        ("codemode", true, "ask"),
    ] {
        assert_eq!(
            decision(
                &r,
                &rev_pane,
                &rev_sid,
                q(&hs_rev, tool, "reviewed", builtin)
            )
            .await
            .as_deref(),
            Some(want),
            "{tool} builtin={builtin}"
        );
    }
    // The extension's stricter flag wins over the stored reviewed.
    assert_eq!(
        decision(&r, &rev_pane, &rev_sid, q(&hs_rev, "read", "ask", true))
            .await
            .as_deref(),
        Some("ask")
    );
    // Denied: another harness session, an unknown mode.
    assert_eq!(
        decision(
            &r,
            &rev_pane,
            &rev_sid,
            q("someone-else", "read", "reviewed", true)
        )
        .await
        .as_deref(),
        Some("deny")
    );
    assert_eq!(
        decision(&r, &rev_pane, &rev_sid, q(&hs_rev, "read", "loose", true))
            .await
            .as_deref(),
        Some("deny")
    );
    // Nothing printed (the extension refuses): no herd session, a payload without a tool,
    // stdin that is not JSON, herdd down.
    let body = q(&hs_ask, "bash", "ask", true).to_string();
    let out = r
        .herd_in(None, None, Some(body.as_bytes()), &["hook", "pi", "gate"])
        .await;
    assert_eq!((out.code, out.stdout.as_str()), (0, ""), "{out:?}");
    assert_eq!(
        hook(
            &r,
            &ask_pane,
            &ask_sid,
            "gate",
            json!({"session_id": hs_ask, "gate": "ask"})
        )
        .await,
        ""
    );
    let out = r
        .herd_in(
            Some(&ask_pane),
            Some(&ask_sid),
            Some(b"not json"),
            &["hook", "pi", "gate"],
        )
        .await;
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
    // A Claude manifest has no gate: herd prints nothing for `hook claude gate`.
    let out = r
        .herd_in(
            Some(&ask_pane),
            Some(&ask_sid),
            Some(body.as_bytes()),
            &["hook", "claude", "gate"],
        )
        .await;
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
    r.shutdown().await;
    assert_eq!(
        hook(
            &r,
            &ask_pane,
            &ask_sid,
            "gate",
            q(&hs_ask, "bash", "off", true)
        )
        .await,
        ""
    );
    let log = std::fs::read_to_string(r.home.home.hook_log()).unwrap();
    assert!(log.contains("hook pi gate"), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_c_a_failed_model_call_is_no_finished_turn() {
    let mut r = pi_rig("ask", None).await;
    let (sid, pane) = spawn_pi(&mut r, "p1", "ask").await;
    let hs = r.session(&sid).await.harness_session_id.unwrap();
    // The first prompt's turn ended normally.
    r.until(
        "turn_done of the first turn",
        Duration::from_secs(5),
        || async { open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await == 1 },
    )
    .await;

    // Report first, then herdr's done (the extension reports before herdr sees the turn end).
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&sid).await.status.as_str() == "working"
    })
    .await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await,
        0
    );
    hook(
        &r,
        &pane,
        &sid,
        "turn-failed",
        json!({"session_id": hs, "text": "OpenAI API error (400): model_not_found"}),
    )
    .await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnFailed).await,
        1
    );
    r.fake.set_agent_status(&pane, AgentStatus::Done);
    r.until("resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await,
        0,
        "no finished turn"
    );
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnFailed).await,
        1
    );
    // The owner sees it under needs_you, with the error, and not as finished.
    let board = r.rpc("board.get", json!({})).await["result"].clone();
    let rows = board["sections"]["needs_you"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|x| x["why"] == "turn_failed")
        .expect("a turn_failed row");
    assert!(
        row["text"].as_str().unwrap().contains("model_not_found"),
        "{row}"
    );
    assert_eq!(row["session"]["id"], sid);
    assert!(
        board["sections"]["finished"].as_array().unwrap().is_empty(),
        "{board}"
    );
    // A second report of the same failure adds nothing.
    hook(
        &r,
        &pane,
        &sid,
        "turn-failed",
        json!({"session_id": hs, "text": "again"}),
    )
    .await;
    let notices = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised" && e.payload.as_str().contains("turn_failed"))
        .count();
    assert_eq!(notices, 1);

    // The next run starts: the extension reports it and the failure is over; that turn ends
    // normally and is finished.
    hook(&r, &pane, &sid, "turn-start", json!({"session_id": hs})).await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnFailed).await,
        0
    );
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("working again", Duration::from_secs(5), || async {
        r.session(&sid).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&pane, AgentStatus::Done);
    r.until("finished", Duration::from_secs(5), || async {
        open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await == 1
    })
    .await;

    // herdr's done first, then the report: the turn_done herd opened closes.
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("working a third time", Duration::from_secs(5), || async {
        r.session(&sid).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&pane, AgentStatus::Done);
    r.until("turn_done again", Duration::from_secs(5), || async {
        open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await == 1
    })
    .await;
    hook(
        &r,
        &pane,
        &sid,
        "turn-failed",
        json!({"session_id": hs, "text": "late"}),
    )
    .await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnDone).await,
        0
    );
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnFailed).await,
        1
    );
    // A report from another harness session (a nested Pi) is dropped.
    hook(
        &r,
        &pane,
        &sid,
        "turn-start",
        json!({"session_id": "nested-pi"}),
    )
    .await;
    assert_eq!(
        open_incidents(&r, &sid, IncidentKind::SessionTurnFailed).await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_d_reports_keep_the_session_file_and_a_dialog_blocks() {
    let mut r = pi_rig("ask", None).await;
    let (sid, pane) = spawn_pi(&mut r, "p1", "ask").await;
    let hs = r.session(&sid).await.harness_session_id.unwrap();
    let file = r
        .scratch
        .path()
        .join(format!("2026-11-29T10-00-00-000Z_{hs}.jsonl"));
    // A hook gives herdd 150 ms and then leaves (cli.md section 5, H1), so under load herdd
    // may write a report after the hook returned: wait for what the report says.
    hook(&r, &pane, &sid, "session-start", json!({"hook_event_name": "session_start", "session_id": hs, "source": "startup", "transcript_path": path_str(&file)})).await;
    r.until("the session file", Duration::from_secs(5), || async {
        r.session(&sid).await.harness_session_path == Some(path_str(&file))
    })
    .await;
    // The gate's dialog: blocked, a permission, with the dialog's title.
    hook(&r, &pane, &sid, "blocked", json!({"hook_event_name": "tool_call", "session_id": hs, "tool_name": "bash", "text": "herd gate: allow bash? touch a.txt"})).await;
    r.until("blocked", Duration::from_secs(5), || async {
        r.session(&sid).await.status.as_str() == "blocked"
    })
    .await;
    let s = r.session(&sid).await;
    assert_eq!(
        s.blocked_kind.map(|k| k.as_str().to_string()).as_deref(),
        Some("permission")
    );
    assert_eq!(
        s.blocked_text.as_deref(),
        Some("herd gate: allow bash? touch a.txt")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_e_herd_types_no_wake_into_pi_its_extension_delivers_news() {
    let mut r = pi_rig("ask", Some(Duration::from_millis(100))).await;
    let (sid, _pane) = spawn_pi(&mut r, "p1", "ask").await;
    let id = format!("c_{}", "01PIWAKE0000000000000000AA");
    let posted = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "message.post", "params": {"to": sid, "text": "news for pi"}}),
        )
        .await;
    assert!(posted.get("result").is_some(), "{posted}");
    // The news is there for the extension's `herd events --wait --no-ack` ...
    let out = r
        .herd(
            Some(&r.session(&sid).await.pane_id.unwrap()),
            Some(&sid),
            &[
                "--json",
                "events",
                "--wait",
                "--no-ack",
                "--limit",
                "1",
                "--wait-timeout",
                "5",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let page = json_of(&out);
    assert_eq!(page["events"][0]["kind"], "message.posted");
    // ... and stays unread (no ack), but herdd files no session.wake for a Pi session.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let wakes = r
        .d()
        .store()
        .read(|v| {
            v.commands(&herd_store::model::CommandFilter {
                kind: Some(herd_protocol::CommandKind::SessionWake),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    assert!(wakes.is_empty(), "{wakes:?}");
    let again = r
        .herd(
            Some(&r.session(&sid).await.pane_id.unwrap()),
            Some(&sid),
            &[
                "--json",
                "events",
                "--wait",
                "--no-ack",
                "--limit",
                "1",
                "--wait-timeout",
                "1",
            ],
        )
        .await;
    assert_eq!(
        json_of(&again)["events"][0]["cursor"],
        page["events"][0]["cursor"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_f_an_unread_argv_passes_only_for_the_pi_extension_dialect() {
    let mut r = pi_rig("ask", None).await;
    r.fake.with_model(|m| m.hide_argv("claude"));
    let out = r
        .herd(
            None,
            None,
            &["--json", "spawn", "demo/p2", "--harness", "claude"],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("argv_mismatch"), "{c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_g_the_extensions_wait_wakes_when_news_arrives() {
    let mut r = pi_rig("ask", None).await;
    let (sid, pane) = spawn_pi(&mut r, "p1", "ask").await;
    // The extension's wait, started before the news.
    let wait = r.herd_bg(
        Some(&pane),
        Some(&sid),
        &[
            "--json",
            "events",
            "--wait",
            "--no-ack",
            "--limit",
            "1",
            "--wait-timeout",
            "30",
        ],
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    let t0 = std::time::Instant::now();
    let posted = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_01PIWAIT000000000000000AAA", "kind": "message.post", "params": {"to": sid, "text": "news"}}),
        )
        .await;
    assert!(posted.get("result").is_some(), "{posted}");
    let out = wait.await.unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "the wait slept on: {:?}",
        t0.elapsed()
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["events"][0]["kind"], "message.posted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a11_h_a_busy_answer_for_herds_new_pane_is_asked_again() {
    // Live check, 29 Nov: herdr answered `agent_pane_busy` for the pane herd had just made
    // while its shell still started; that refusal launches nothing, so herd asks again.
    let mut r = pi_rig("ask", None).await;
    r.fake.script(
        "agent.start",
        herdr_client::fake::Reply::error("agent_pane_busy", "pane busy"),
    );
    let (sid, _pane) = spawn_pi(&mut r, "p1", "ask").await;
    assert_eq!(r.requests("agent.start").len(), 2);
    assert_eq!(r.session(&sid).await.state.as_str(), "live");
}

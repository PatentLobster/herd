//! Story step 4: `herd spawn` starts a worker.

mod common;

use std::time::Duration;

use common::*;
use herd_profile::harness::{canonical, Manifests, Vars};
use herd_protocol::{PermMode, Role};
use herdr_client::fake::{LaunchOutcome, LaunchPlan, PromptPlan};
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_spawn_waits_for_click_then_starts_and_types_once() {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    r.fake.clear_requests();
    let id = r.spawn_3b(&planner, &ppane).await;
    // Waiting for the click: nothing reached herdr.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("tab.create").is_empty() && r.requests("agent.start").is_empty());
    let suggested = r.command(&id).await;
    assert_eq!(suggested.status.as_str(), "suggested");
    assert_eq!(suggested.level.as_deref(), Some("click"));
    // wire.md section 7: the owner sees harness and permission mode before approving.
    let shown = suggested.params.to_value();
    assert_eq!(shown["harness"], "claude", "{shown}");
    assert_eq!(shown["perm"], "reviewed", "{shown}");
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let result = c.result.as_ref().unwrap().to_value();
    assert_eq!(result["prompt_started"], true);
    let sid = c.session_id.clone().expect("subject.session");
    assert_eq!(
        result["session"],
        sid.as_str(),
        "the session id is the one fixed at submit"
    );
    let s = r.session(&sid).await;
    let home = r.home.home.clone();

    // The worker splits the planner's pane in the plan's tab (`pane.split`), with
    // HERD_SESSION and HERD_HOME.
    assert!(r.requests("tab.create").is_empty(), "no tab of its own");
    let splits = r.requests("pane.split");
    assert_eq!(splits.len(), 1, "one pane.split");
    let env = &splits[0].params["env"];
    assert_eq!(env["HERD_SESSION"], sid.as_str());
    assert_eq!(env["HERD_HOME"], path_str(&home.root()).as_str());
    assert!(
        env["PATH"]
            .as_str()
            .unwrap()
            .starts_with(path_str(herd_bin().parent().unwrap()).as_str()),
        "herd's own bin folder comes first on the worker's PATH"
    );
    assert!(!r.requests("pane.process_info").is_empty());

    // agent.start with exactly the manifest argv for (worker, reviewed).
    let starts = r.requests("agent.start");
    assert_eq!(starts.len(), 1, "one agent.start");
    let m = Manifests::builtin().get("claude").unwrap().clone();
    let vars = Vars {
        name: s.name.clone(),
        herd_session: Some(sid.clone()),
        harness_session: s.harness_session_id.clone(),
        contract_file: Some(canonical(&home.contract_file(&sid)).unwrap()),
        integration_dir: Some(canonical(&home.integration_dir("claude")).unwrap()),
        herd_home: Some(canonical(&home.root()).unwrap()),
        cwd: Some(canonical(&r.scratch.path().join("repos")).unwrap()),
        ..Vars::default()
    };
    let want = m
        .start_args(Role::Worker, PermMode::Reviewed, &vars)
        .unwrap();
    let got: Vec<String> = serde_json::from_value(starts[0].params["args"].clone()).unwrap();
    assert_eq!(got, want);
    assert!(
        got.contains(&"auto".to_string()),
        "reviewed is --permission-mode auto"
    );

    // pane.read as ANSI before typing, then one prompt with the stored text.
    let reads = r.requests("pane.read");
    assert!(reads
        .iter()
        .any(|q| q.params["format"] == "ansi" && q.params["strip_ansi"] == false));
    let prompts = r.requests("agent.prompt");
    assert_eq!(prompts.len(), 1, "typed once");
    let rendered = c.rendered.clone().unwrap();
    assert_eq!(prompts[0].params["text"], rendered.as_str());
    // The prompt sends the agent to `herd contract`, never into herd's home.
    let contract = path_str(&home.contract_file(&sid));
    assert!(
        rendered.starts_with("Run `herd contract` and follow it. ")
            && !rendered.contains(&contract),
        "{rendered}"
    );
    assert!(contract.ends_with(&format!("state/contracts/{sid}.md")));
    assert!(std::fs::read_to_string(&contract)
        .unwrap()
        .starts_with("<!-- herd: session="));

    // The hook command is the absolute herd binary.
    let hooks =
        std::fs::read_to_string(home.integration_dir("claude").join("hooks/hooks.json")).unwrap();
    assert!(hooks.contains(&path_str(&herd_bin())), "{hooks}");

    // Event order.
    let events = r.events().await;
    let mine: Vec<_> = events
        .iter()
        .filter(|e| {
            e.cause.as_deref() == Some(id.as_str()) || e.session_id.as_deref() == Some(sid.as_str())
        })
        .collect();
    let pos = |pred: &dyn Fn(&herd_store::model::Event) -> bool| {
        mine.iter().position(|e| pred(e)).unwrap_or_else(|| {
            panic!(
                "missing event in {:#?}",
                mine.iter()
                    .map(|e| (&e.kind, e.payload.as_str()))
                    .collect::<Vec<_>>()
            )
        })
    };
    let decided = pos(&|e| e.kind == "cmd.decided");
    let approved = pos(&|e| e.kind == "cmd.approved");
    let started = pos(&|e| e.kind == "cmd.started");
    let sstarted = pos(&|e| e.kind == "session.started");
    let bound = pos(&|e| e.kind == "session.bound");
    let working =
        pos(&|e| e.kind == "session.status" && e.payload.to_value()["status"] == "working");
    let finished = pos(&|e| e.kind == "cmd.finished");
    assert!(decided < approved && approved < started.min(sstarted));
    assert!(started.max(sstarted) < bound && bound < working && working < finished);
    assert_eq!(
        mine.iter().filter(|e| e.kind == "session.bound").count(),
        1,
        "exactly one bind"
    );
    // data.md section 4: the item runs when its worker becomes live, in the transaction
    // that binds the row (whatever becomes of the start afterwards).
    let bound_ev = mine[bound];
    let item_running = events
        .iter()
        .find(|e| e.kind == "item.state" && e.payload.to_value()["to"] == "running")
        .expect("item.state to running");
    assert_eq!(
        item_running.seq,
        bound_ev.seq + 1,
        "bind and item move together"
    );
    assert_eq!(item_running.ts, bound_ev.ts);
    assert_eq!(item_running.payload.to_value()["from"], "todo");
}

/// One fresh rig per row: the planner, `demo/3b` added, a fake set up by `prepare`, then
/// the spawn approved. Returns the rig, the command and the planner.
async fn spawn_with(prepare: impl FnOnce(&Rig)) -> (Rig, herd_store::model::Command) {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    prepare(&r);
    r.fake.clear_requests();
    let id = r.spawn_3b(&planner, &ppane).await;
    r.approve(&id).await;
    let c = r
        .wait_status(
            &id,
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(20),
        )
        .await;
    (r, c)
}

async fn item_state(r: &Rig) -> String {
    r.d()
        .store()
        .read(|v| v.item("demo/3b"))
        .await
        .unwrap()
        .unwrap()
        .state
        .as_str()
        .to_string()
}

/// A local `cmd.submit` over the socket, as the CLI sends it (no pane).
async fn local_submit(r: &Rig, params: Value) -> Value {
    let socket = r.home.home.socket();
    tokio::task::spawn_blocking(move || {
        let req =
            herd_protocol::Request::new("t1", "cmd.submit", params.as_object().unwrap().clone());
        match herd::client::call(&socket, &req, Duration::from_secs(5)).unwrap() {
            herd_protocol::Response::Ok { result, .. } => result,
            herd_protocol::Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

fn now() -> i64 {
    herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_start_fails_closed() {
    // A draft in the composer: failed composer_not_empty, no prompt, row live, a notice.
    let draft = sample("idle-unsent");
    let (r, c) = spawn_with(|r| {
        r.fake.on_agent_start(LaunchPlan {
            delay: Duration::ZERO,
            outcome: LaunchOutcome::Ready {
                status: herdr_client::AgentStatus::Idle,
                screen: Some(draft.clone()),
                session: None,
            },
        })
    })
    .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("composer_not_empty")),
        "{c:?}"
    );
    assert!(r.requests("agent.prompt").is_empty(), "no prompt");
    let s = r.session(c.session_id.as_deref().unwrap()).await;
    assert_eq!(s.state.as_str(), "live");
    assert_eq!(
        item_state(&r).await,
        "running",
        "the worker is live: its item runs"
    );
    assert!(r
        .events()
        .await
        .iter()
        .any(|e| e.kind == "notice.raised" && e.session_id.as_deref() == Some(s.id.as_str())));
    drop(r);

    // Garbled argv: failed argv_mismatch, pane closed, row exited.
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    r.fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(800),
        outcome: LaunchOutcome::Ready {
            status: herdr_client::AgentStatus::Idle,
            screen: Some(idle_screen()),
            session: None,
        },
    });
    r.fake.clear_requests();
    let id = r.spawn_3b(&planner, &ppane).await;
    r.approve(&id).await;
    r.until("agent.start seen", Duration::from_secs(10), || async {
        !r.requests("agent.start").is_empty()
    })
    .await;
    let pane = r.requests("agent.start")[0].params["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(r.fake.with_model(
        |m| m.set_process_argv(&pane, vec!["claude".into(), "--something-else".into()])
    ));
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("argv_mismatch")),
        "{c:?}"
    );
    assert!(
        r.requests("pane.close")
            .iter()
            .any(|q| q.params["pane_id"] == pane.as_str()),
        "pane closed"
    );
    assert_eq!(
        r.session(c.session_id.as_deref().unwrap())
            .await
            .state
            .as_str(),
        "exited"
    );
    assert_eq!(item_state(&r).await, "todo");
    assert!(r.requests("agent.prompt").is_empty());
    drop(r);

    // Trust dialog: failed trust, no prompt, no key, row live; `herd close --force` closes it.
    let trust = sample("trust");
    let (mut r, c) = spawn_with(|r| {
        r.fake.on_agent_start(LaunchPlan {
            delay: Duration::from_millis(200),
            outcome: LaunchOutcome::BlockedAtDialog {
                screen: trust.clone(),
            },
        })
    })
    .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("trust")),
        "{c:?}"
    );
    assert!(r.requests("agent.prompt").is_empty());
    assert!(
        r.requests("pane.send_keys").is_empty()
            && r.requests("pane.send_input").is_empty()
            && r.requests("pane.send_text").is_empty()
    );
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    assert_eq!(s.state.as_str(), "live");
    // The owner answers the dialog and types the task; the worker can report progress
    // (the item runs, so `draft` is a legal move).
    assert_eq!(item_state(&r).await, "running");
    let wpane = s.pane_id.clone().unwrap();
    let out = r
        .herd(
            Some(&wpane),
            Some(&sid),
            &["milestone", "draft", "-m", "up"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(item_state(&r).await, "draft");
    let out = r
        .herd(None, None, &["--json", "close", &sid, "--force"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    let cc = r
        .wait_status(&cid, &["done", "failed"], Duration::from_secs(10))
        .await;
    assert_eq!(cc.status.as_str(), "done", "{cc:?}");
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| Some(q.params["pane_id"].as_str().unwrap()) == s.pane_id.as_deref()));
    assert_eq!(r.session(&sid).await.state.as_str(), "exited");
    drop(r);

    // An untested version: refused no_composer at submit.
    let mut r = Rig::prepared().await;
    let hdir = r.home.home.profile_dir().join("harness");
    std::fs::write(
        hdir.join("claude.toml"),
        claude_manifest(4000).replace("tested = \"=2.1.351\"", "tested = \"=2.1.300\""),
    )
    .unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    assert_eq!(
        r.herd(None, None, &["register", "demo", "--create"])
            .await
            .code,
        0
    );
    assert_eq!(
        r.herd(
            None,
            None,
            &["item", "add", "demo", "3b", "--title", "x", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let out = r.herd(None, None, &["--json", "spawn", "demo/3b"]).await;
    assert_eq!(out.code, 3, "refused at submit: {out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "refused");
    assert_eq!(v["command"]["reason"], "no_composer");
    assert!(r.requests("agent.start").is_empty());
    assert_eq!(item_state(&r).await, "todo");
    drop(r);

    // Expired before approval: expired, no agent.start.
    let mut r = Rig::ready().await;
    assert_eq!(
        r.herd(None, None, &["register", "demo", "--create"])
            .await
            .code,
        0
    );
    assert_eq!(
        r.herd(
            None,
            None,
            &["item", "add", "demo", "3b", "--title", "x", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let id = "c_01JEXPIREDTEST0000000001";
    let v = local_submit(
        &r,
        json!({"id": id, "kind": "session.start",
        "params": {"role": "worker", "item": "demo/3b", "plan": "demo"},
        "expires_at": herd_protocol::format_ms(now() + 600)}),
    )
    .await;
    assert_eq!(v["command"]["status"], "suggested", "{v}");
    tokio::time::sleep(Duration::from_millis(900)).await;
    let a = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(a["error"]["code"], "precondition", "{a}");
    assert_eq!(a["error"]["detail"]["reason"], "expired");
    r.wait_status(id, &["expired"], Duration::from_secs(5))
        .await;
    assert!(r.requests("agent.start").is_empty() && r.requests("tab.create").is_empty());
    assert_eq!(item_state(&r).await, "todo");

    // Paused: the spawn stays suggested, an approval while paused runs nothing, and nothing
    // runs after the resume.
    assert_eq!(
        r.herd(None, None, &["pause", "--reason", "lunch"])
            .await
            .code,
        0
    );
    let out = r.herd(None, None, &["--json", "spawn", "demo/3b"]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let sid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let a = r.rpc("cmd.approve", json!({"id": sid})).await;
    assert_eq!(a["result"]["command"]["status"], "suggested", "{a}");
    let out = r.herd(None, None, &["--json", "resume"]).await;
    assert_eq!(out.code, 8, "resume waits for the owner: {out:?}");
    let rid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    // A loosening filed by a non-owner takes a second confirmation (wire.md section 7).
    let a = r.rpc("cmd.approve", json!({"id": rid})).await;
    assert_eq!(a["error"]["detail"]["reason"], "confirm", "{a}");
    assert_eq!(r.command(&rid).await.status.as_str(), "suggested");
    let a = r
        .rpc("cmd.approve", json!({"id": rid, "confirm": true}))
        .await;
    assert_eq!(a["result"]["command"]["status"], "done", "{a}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(r.command(&sid).await.status.as_str(), "suggested");
    assert!(
        r.requests("agent.start").is_empty(),
        "nothing runs after resume"
    );
    assert_eq!(item_state(&r).await, "todo");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_unknown_outcome_is_never_retried() {
    // agent.start hangs: unknown, exactly one agent.start, row left starting, later handled
    // by observation (here: session.gone, the agent never answers its name).
    let (r, c) = spawn_with(|r| {
        r.fake.on_agent_start(LaunchPlan {
            delay: Duration::ZERO,
            outcome: LaunchOutcome::Hang,
        })
    })
    .await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    assert_eq!(r.requests("agent.start").len(), 1);
    let sid = c.session_id.clone().unwrap();
    // The hung start's agent is listed with its name: order 3 binds the row.
    r.until(
        "observer takes the row",
        Duration::from_secs(10),
        || async { r.session(&sid).await.state.as_str() != "starting" },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.requests("agent.start").len(), 1, "never retried");
    let events = r.events().await;
    assert!(events
        .iter()
        .any(|e| e.kind == "notice.raised" && e.payload.as_str().contains(&c.id)));

    // agent.prompt connection dropped: unknown, composer_dirty, one prompt.
    let (r, c) = spawn_with(|r| r.fake.on_agent_prompt(PromptPlan::DropConnection)).await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    assert_eq!(r.requests("agent.prompt").len(), 1);
    let s = r.session(c.session_id.as_deref().unwrap()).await;
    assert!(s.composer_dirty);
    assert_eq!(s.state.as_str(), "live");

    // No turn within start_timeout_ms: unknown.
    let (r, c) = spawn_with(|r| r.fake.on_agent_prompt(PromptPlan::NoTurn)).await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    assert_eq!(r.requests("agent.prompt").len(), 1);
    let events = r.events().await;
    assert!(events
        .iter()
        .any(|e| e.kind == "notice.raised" && e.payload.as_str().contains(&c.id)));
    // In the owner's inbox: the notice and cmd.finished unknown.
    let mut r = r;
    let inbox = r
        .rpc(
            "events.read",
            json!({"since": "0", "inbox": true, "limit": 1000}),
        )
        .await;
    let kinds: Vec<Value> = inbox["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].clone())
        .collect();
    assert!(kinds.contains(&json!("notice.raised")) && kinds.contains(&json!("cmd.finished")));
    // The board shows the unknown command under needs_you (the store's one inbox rule).
    let board = r.rpc("board.get", json!({})).await;
    let rows = board["result"]["sections"]["needs_you"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["why"] == "unknown"
            && row["text"].as_str().is_some_and(|t| t.contains(&c.id))),
        "{board}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_close_acts_only_on_managed_sessions_and_exits_cleanly() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    // herd names its own agent by name in `agent.prompt`: herdr resolves names first.
    let wname = r.session(&worker).await.name.unwrap();
    // An agent herd did not start: an unmanaged row (role NULL).
    let other = r.fake.with_model(|m| {
        let ws = m.add_workspace("mine");
        let (_, pane) = m.add_tab(&ws, None).unwrap();
        m.add_agent(
            &pane,
            Some("mine"),
            "claude",
            herdr_client::AgentStatus::Idle,
        );
        m.set_screen(&pane, &idle_screen());
        pane
    });
    r.until("unmanaged row", Duration::from_secs(5), || async {
        r.sessions()
            .await
            .iter()
            .any(|s| s.pane_id.as_deref() == Some(other.as_str()) && s.role.is_none())
    })
    .await;
    let unmanaged = r
        .sessions()
        .await
        .into_iter()
        .find(|s| s.pane_id.as_deref() == Some(other.as_str()))
        .unwrap();
    r.fake.clear_requests();
    // I14: refused for every caller, the owner included; nothing reaches herdr.
    let out = r
        .herd(None, None, &["--json", "close", &unmanaged.id])
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(json_of(&out)["command"]["reason"], "not_allowed");
    let owner = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_01JUNMANAGEDCLOSE00000001", "kind": "session.close",
                   "params": {"session": unmanaged.id, "force": true},
                   "expires_at": herd_protocol::format_ms(now() + 60_000)}),
        )
        .await;
    assert_eq!(owner["result"]["command"]["status"], "refused", "{owner}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("agent.prompt").is_empty() && r.requests("pane.close").is_empty());

    // The preflight: a worker row for a todo item answers worker_exists.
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
    r.d()
        .store()
        .write(herd_store::model::Origin::herdd(), |tx| {
            let mut s = herd_store::model::NewSession::new("claude", Some(Role::Worker));
            s.plan_id = Some("demo".into());
            s.item_id = Some("demo/3c".into());
            tx.create_session(s).map(drop)
        })
        .await
        .unwrap();
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3c"],
        )
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(json_of(&out)["error"]["detail"]["reason"], "worker_exists");

    // A clean close (harness.md section 3): the exit line once, the agent leaves, then the
    // leftover shell pane is closed; forced is false.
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
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let res = c.result.unwrap().to_value();
    assert_eq!(res["forced"], false, "{res}");
    let prompts: Vec<_> = r
        .requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == wname.as_str())
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].params["text"], "/exit");
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == wpane.as_str()));
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_a_planner_closes_its_worker_by_name_or_pane() {
    // planner.md: "`herd close NAME` asks to close a worker whose item is
    // done". herdd resolves the name (or the pane) to the worker's id before the act's
    // checks run, so the stored command names the session by id.
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let wname = r.session(&worker).await.name.unwrap();
    // A name nobody has resolves to nothing: not found, and nothing is stored.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "close", "demo-nobody"],
        )
        .await;
    assert_eq!(out.code, 5, "{out:?}");
    assert_eq!(json_of(&out)["error"]["code"], "not_found");
    // By pane: stored with the worker's id, waiting for the owner; dismissed here.
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &wpane])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let by_pane = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let c = r.command(&by_pane).await;
    assert_eq!(c.params.to_value()["session"], worker.as_str(), "{c:?}");
    let v = r.rpc("cmd.dismiss", json!({"id": by_pane})).await;
    assert!(v.get("result").is_some(), "{v}");
    // By name: the owner approves and the worker closes cleanly.
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &wname])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let c = r.command(&cid).await;
    assert_eq!(c.params.to_value()["session"], worker.as_str(), "{c:?}");
    assert_eq!(c.session_id.as_deref(), Some(worker.as_str()), "{c:?}");
    r.approve(&cid).await;
    let c = r
        .wait_status(
            &cid,
            &["done", "failed", "unknown"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.unwrap().to_value()["forced"], false);
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == wpane.as_str()));
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
    // An exited worker's name resolves to nothing any more.
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &wname])
        .await;
    assert_eq!(out.code, 5, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_a_clean_close_is_not_counted_as_gone() {
    // Live smoke, 27 Nov 2026: after `/exit` the agent left herdr's list, and the observer
    // counted it absent and ended the row `lost` with a `session.gone` incident before the
    // executor closed the leftover pane and ended it `exited`. While a `session.close` runs,
    // the executor alone ends that row.
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    // The leftover pane's close answers late, well after two absent polls.
    r.fake.script(
        "pane.close",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(800),
            Box::new(herdr_client::fake::Reply::Result(json!({"type": "ok"}))),
        ),
    );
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
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.unwrap().to_value()["forced"], false);
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == wpane.as_str()));
    // A few more polls: nothing more happens to the ended row.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let ended: Vec<String> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.ended" && e.session_id.as_deref() == Some(&worker))
        .map(|e| {
            e.payload.to_value()["state"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_eq!(
        ended,
        vec!["exited".to_string()],
        "one end, by the executor"
    );
    assert!(
        !r.events()
            .await
            .iter()
            .any(|e| e.kind == "signal.session.gone" && e.session_id.as_deref() == Some(&worker)),
        "no session.gone for a session herd closed"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "exited");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_approval_and_policy_show_run_decide() {
    // policy.toml: session.close at suggest, merge asked for auto (above its maximum).
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text: Vec<String> = std::fs::read_to_string(&pfile)
        .unwrap()
        .lines()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with("\"session.close\"") {
                "\"session.close\" = \"suggest\"".to_string()
            } else if t.starts_with("[levels]") {
                // The reserved kind, raised past its compiled maximum.
                "[levels]\n\"merge\" = \"auto\"".to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    let text = text.join("\n");
    assert!(text.contains("\"session.close\" = \"suggest\""), "{text}");
    std::fs::write(&pfile, text).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    // policy.show is decide(): the file's level, and merge clamped to click (I8).
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        show["result"]["levels"]["session.close"], "suggest",
        "{show}"
    );
    assert_eq!(show["result"]["levels"]["merge"], "click", "{show}");
    let one = r.rpc("policy.show", json!({"kind": "merge"})).await;
    assert_eq!(one["result"]["level"], "click", "{one}");
    assert!(one["result"]["trace"].is_array(), "{one}");
    // A close at suggest can only be dismissed: approval is refused and writes nothing.
    let (planner, ppane) = r.planner().await;
    let s = r.session(&planner).await;
    let out = r.herd(None, None, &["--json", "close", &s.id]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["level"], "suggest");
    let cid = v["command"]["id"].as_str().unwrap().to_string();
    let a = r.rpc("cmd.approve", json!({"id": cid})).await;
    assert_eq!(a["error"]["code"], "precondition", "{a}");
    assert_eq!(a["error"]["detail"]["reason"], "level", "{a}");
    assert_eq!(r.command(&cid).await.status.as_str(), "suggested");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r
        .requests("agent.prompt")
        .iter()
        .all(|q| q.params["text"] != "/exit"));
    assert_eq!(
        r.session(&s.id).await.pane_id.as_deref(),
        Some(ppane.as_str())
    );
    // The owner's own request on the web is the click (profile.md step 6). Stored
    // suggested only because herd was paused, it can be approved by the owner after the
    // resume although the kind is at suggest; intent agrees (owner_web).
    assert_eq!(
        r.herd(None, None, &["pause", "--reason", "lunch"])
            .await
            .code,
        0
    );
    let own = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_01JOWNERCLOSEATSUGGEST001", "kind": "session.close",
                   "params": {"session": s.id},
                   "expires_at": herd_protocol::format_ms(now() + 60_000)}),
        )
        .await;
    assert_eq!(own["result"]["command"]["status"], "suggested", "{own}");
    let resume = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_01JOWNERRESUMEAFTERPAUSE1", "kind": "policy.resume", "params": {}}),
        )
        .await;
    assert_eq!(resume["result"]["command"]["status"], "done", "{resume}");
    let evs = r.events().await;
    assert!(
        evs.iter()
            .any(|e| e.kind == "policy.loosened" && e.payload.as_str().contains("resume")),
        "I4: the owner's own resume appends its event"
    );
    assert!(
        !evs.iter()
            .any(|e| e.kind == "notice.raised" && e.payload.as_str().contains("herd resumed")),
        "I4: the owner's own resume raises no notice"
    );
    let a = r
        .rpc("cmd.approve", json!({"id": "c_01JOWNERCLOSEATSUGGEST001"}))
        .await;
    assert_eq!(a["result"]["command"]["status"], "approved", "{a}");
    let c = r
        .wait_status(
            "c_01JOWNERCLOSEATSUGGEST001",
            &["done", "failed", "unknown", "suggested", "refused"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
}

/// Rewrites the first line of a live profile file that starts with `prefix` and returns
/// the new text.
fn rewrite_line(path: &std::path::Path, prefix: &str, line: &str) -> String {
    let mut done = false;
    let text: Vec<String> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| {
            if !done && l.trim_start().starts_with(prefix) {
                done = true;
                line.to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    assert!(done, "no line {prefix:?} in {}", path.display());
    let text = text.join("\n") + "\n";
    std::fs::write(path, &text).unwrap();
    text
}

/// Waits until the acknowledged copy of a profile file contains `needle` (a free or
/// tightening change is installed by the next scan).
async fn wait_acked(r: &Rig, file: &str, needle: &str) {
    let path = r.home.home.acked_dir().join(file);
    r.until("the change installed", Duration::from_secs(5), || async {
        std::fs::read_to_string(&path).is_ok_and(|t| t.contains(needle))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_a_held_close_runs_decide_again_at_intent() {
    // data.md section 7: the intent transaction runs the full decide() again. A close is
    // approved at click and held (the worker is in a turn); meanwhile the owner lowers
    // session.close to suggest. When the turn ends the close is retried, and its intent
    // sends it back to suggested: no exit line, no pane closed.
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let wrow = r.session(&worker).await;
    let (wterm, wname) = (wrow.terminal_id.unwrap(), wrow.name.unwrap());
    r.fake
        .set_agent_status(&wpane, herdr_client::AgentStatus::Working);
    r.until("worker working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.clear_requests();
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &worker])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.command(&cid).await.status.as_str(), "approved", "held");
    let pfile = r.home.home.profile_dir().join("policy.toml");
    rewrite_line(
        &pfile,
        "\"session.close\"",
        "\"session.close\"    = \"suggest\"",
    );
    wait_acked(&r, "policy.toml", "\"session.close\"    = \"suggest\"").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let show = r.rpc("policy.show", json!({"kind": "session.close"})).await;
        if show["result"]["level"] == "suggest" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{show}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.fake
        .set_agent_status(&wpane, herdr_client::AgentStatus::Idle);
    let c = r
        .wait_status(
            &cid,
            &["suggested", "refused", "done", "failed", "unknown"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "suggested", "{c:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        r.requests("agent.prompt")
            .iter()
            .all(|q| [&wterm, &wpane, &wname]
                .iter()
                .all(|t| q.params["target"] != t.as_str())),
        "no exit line"
    );
    assert!(r
        .requests("pane.close")
        .iter()
        .all(|q| q.params["pane_id"] != wpane.as_str()));
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_a_permission_mode_the_profile_no_longer_allows_is_refused() {
    // The spawn was stored with perm `reviewed` (wire.md section 7: the owner sees it).
    // Before the click, [roles.worker].allow is lowered to `ask`: the stored mode is above
    // what the profile allows now, so the approval refuses the command and nothing starts.
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    r.fake.clear_requests();
    let id = r.spawn_3b(&planner, &ppane).await;
    herd_testkit::ProfileBuilder::from_dir(&r.home.home.profile_dir())
        .unwrap()
        .set("profile.toml", "roles.worker.allow.claude", "ask".into())
        .write(&r.home.home)
        .unwrap();
    // profile.toml is guarded as a whole: the next scan files an ack, the owner approves it.
    let live = std::fs::read(r.home.home.profile_dir().join("profile.toml")).unwrap();
    let acked = r.home.home.acked_dir().join("profile.toml");
    tokio::time::sleep(Duration::from_millis(400)).await;
    r.ack_all().await;
    assert_eq!(std::fs::read(&acked).unwrap(), live, "installed");
    let a = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(a["result"]["command"]["status"], "refused", "{a}");
    assert_eq!(a["result"]["command"]["reason"], "not_allowed", "{a}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("agent.start").is_empty() && r.requests("tab.create").is_empty());
    assert_eq!(item_state(&r).await, "todo");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_auto_needs_an_acknowledgement_the_owner_made() {
    // profile.md section 9. With session.start at auto, acknowledged by the owner on the
    // web, a planner's spawn runs without a click.
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    rewrite_line(&pfile, "\"session.start\"", "\"session.start\" = \"auto\"");
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    // Starting the planner is a local `herd plan`: only a planner's own spawn
    // runs at auto, so this one gets one approve.
    let (planner, ppane) = r.planner().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3b", "--title", "x", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3b"],
        )
        .await;
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "approved", "{out:?}");
    assert_eq!(v["command"]["level"], "auto");
    r.wait_status(
        v["command"]["id"].as_str().unwrap(),
        &["done"],
        Duration::from_secs(15),
    )
    .await;

    // Now a process rewrites the acknowledged copy itself (and the live file, so no scan
    // installs over it); here one comment line more, which is enough to make it content
    // the owner never acknowledged. herdd starts again: the acknowledgement no longer
    // points at the owner's event with this content. Levels still apply, but nothing runs
    // at auto: the spawn waits for a click, with a notice.
    let mut text = std::fs::read_to_string(&pfile).unwrap();
    text.push_str("# written by something that is not the owner\n");
    std::fs::write(&pfile, &text).unwrap();
    std::fs::write(r.home.home.acked_dir().join("policy.toml"), &text).unwrap();
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3c", "--title", "y", "--kind", "task",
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
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click");
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.payload
            .as_str()
            .contains("not one the owner acknowledged")));

    // A free change on top of that copy (one more comment line in the live file) is
    // installed by the scan, but it does not vouch for the copy it replaced: still no auto.
    text.push_str("# and one more\n");
    std::fs::write(&pfile, &text).unwrap();
    let acked = r.home.home.acked_dir().join("policy.toml");
    r.until(
        "the free change installed",
        Duration::from_secs(5),
        || async { std::fs::read_to_string(&acked).is_ok_and(|t| t == text) },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3d", "--title", "z", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3d"],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    assert_eq!(json_of(&out)["command"]["level"], "click");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_a_start_right_after_herdd_connects_is_typed_within_the_grace() {
    // Live smoke, second run: the reconnect grace also follows herdd's first connection,
    // and the gate held the first prompt of a session herd had just bound (12.7 s, 3.4 s
    // from failing with the wrong reason `composer_not_empty`). That row's terminal comes
    // from the herdr that answers, so the grace does not apply to it.
    let mut r = Rig::prepared().await;
    r.timings.reconnect_grace = Duration::from_secs(30);
    r.start().await;
    r.ack_all().await;
    let t = std::time::Instant::now();
    r.until("herdr connected", Duration::from_secs(10), || async {
        matches!(r.d().herdr(), herdd::HerdrView::Connected { .. })
    })
    .await;
    assert_eq!(
        r.herd(None, None, &["register", "demo", "--create"])
            .await
            .code,
        0
    );
    let out = r.herd(None, None, &["--json", "plan", "demo"]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.unwrap().to_value()["prompt_started"], true);
    assert!(
        t.elapsed() < Duration::from_secs(20),
        "typed well inside the 30 s grace: {:?}",
        t.elapsed()
    );
    assert_eq!(r.requests("agent.prompt").len(), 1);
}

/// The planner adds `demo/<key>` and spawns it; returns `herd --json spawn`'s output.
async fn planner_spawns(r: &Rig, planner: &str, pane: &str, key: &str) -> herd_testkit::Output {
    let out = r
        .herd(
            Some(pane),
            Some(planner),
            &[
                "item", "add", "demo", key, "--title", "Widget", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let item = format!("demo/{key}");
    r.herd(Some(pane), Some(planner), &["--json", "spawn", &item])
        .await
}

/// Whether the owner approved this command (a `cmd.approved` event that names it).
async fn owner_approved(r: &Rig, id: &str) -> bool {
    r.events()
        .await
        .iter()
        .any(|e| e.kind == "cmd.approved" && e.payload.as_str().contains(id))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_the_example_profile_runs_a_planners_spawn_without_an_approve() {
    // profiles/example sets session.start to auto. Once
    // the owner has acknowledged the profile, a planner's `herd spawn` runs to done with no
    // approve. The CLI still exits 8 because the command is approved and not finished when
    // it answers (wire.md section 10); the point is that nobody has to click. Starting the
    // planner itself is a local `herd plan`, which stays at click and gets one approve.
    let mut r = Rig::prepared_example().await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    r.fake.clear_requests();
    let out = planner_spawns(&r, &planner, &ppane, "3b").await;
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "approved", "{out:?}");
    assert_eq!(v["command"]["level"], "auto", "{out:?}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        c.result.as_ref().unwrap().to_value()["prompt_started"],
        true
    );
    assert!(!owner_approved(&r, &id).await, "no approve was needed");
    assert_eq!(r.requests("agent.start").len(), 1);
    assert_eq!(r.requests("agent.prompt").len(), 1);
    // session.close stays at click: the planner's close of its worker waits for the owner.
    let worker = c.session_id.clone().unwrap();
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &worker])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click", "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_the_examples_auto_is_for_a_planners_spawn_only() {
    // The example's auto covers a planner's `herd spawn`. A start from any other
    // caller the rights allow stops at click: a `local` caller with no pane, which is also
    // what a worker that drops HERDR_PANE_ID looks like, and what a command rule's own herd
    // call is. policy.show gives session.start for a planner, so it says auto.
    let mut r = Rig::prepared_example().await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(show["result"]["levels"]["session.start"], "auto", "{show}");
    // The owner's terminal is a local caller too: `herd plan` waits for one approve.
    let out = r.herd(None, None, &["register", "demo", "--create"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r.herd(None, None, &["--json", "plan", "demo"]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click", "{out:?}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "planner start: {c:?}");
    let planner = c.session_id.clone().unwrap();
    let ppane = r.session(&planner).await.pane_id.unwrap();
    let out = r
        .herd(Some(&ppane), Some(&planner), &["register", "demo"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("planner resting", Duration::from_secs(5), || async {
        r.session(&planner).await.status.is_resting()
    })
    .await;
    // The planner's spawn runs at auto.
    let out = planner_spawns(&r, &planner, &ppane, "3b").await;
    let v = json_of(&out);
    assert_eq!(v["command"]["level"], "auto", "{out:?}");
    let c = r
        .wait_status(
            v["command"]["id"].as_str().unwrap(),
            &["done", "failed", "unknown"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let worker = c.session_id.clone().unwrap();
    // The worker drops its pane and keeps HERD_SESSION: herdd sees a local caller, and
    // its spawn waits for a click.
    let out = r
        .herd(
            None,
            None,
            &[
                "item", "add", "demo", "3d", "--title", "Widget", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    r.fake.clear_requests();
    let out = r
        .herd(None, Some(&worker), &["--json", "spawn", "demo/3d"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click", "{out:?}");
    assert_eq!(r.requests("agent.start").len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_auto_waits_for_the_owners_acknowledgement() {
    // Auto takes effect only once the owner has
    // acknowledged it. Before the first acknowledgement herdd runs on compiled defaults,
    // where session.start is click, although the live example says auto. (No spawn can be
    // stored then: its first prompt renders only from acknowledged templates.)
    let mut r = Rig::prepared_example().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let live = std::fs::read_to_string(&pfile).unwrap();
    assert!(
        live.lines()
            .any(|l| l.starts_with("\"session.start\"") && l.contains("\"auto\"")),
        "{live}"
    );
    r.start().await;
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(show["result"]["levels"]["session.start"], "click", "{show}");
    r.shutdown().await;

    // The same holds for a later edit: on a profile acknowledged at click, a live edit to
    // auto is a loosening that waits for the owner, and until the owner approves it the
    // planner's spawn waits for a click.
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    rewrite_line(&pfile, "\"session.start\"", "\"session.start\" = \"auto\"");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let show = r.rpc("policy.show", json!({})).await;
        let pending = show["result"]["pending"].as_array().cloned();
        if pending.is_some_and(|p| p.iter().any(|f| f["file"] == "policy.toml")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no pending ack: {show}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let out = planner_spawns(&r, &planner, &ppane, "3b").await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click", "{out:?}");
    // The owner approves the edit: the next spawn runs at auto.
    r.ack_all().await;
    let out = planner_spawns(&r, &planner, &ppane, "3c").await;
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "approved", "{out:?}");
    assert_eq!(v["command"]["level"], "auto", "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_the_examples_auto_drops_to_click_when_the_ack_check_fails() {
    // The ack check clamps auto: when the acknowledged policy.toml is content the owner
    // never acknowledged on the web, a planner's spawn waits for a click, with a notice.
    let mut r = Rig::prepared_example().await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    // A process writes the acknowledged copy and the live file itself (one comment line
    // more), then herdd starts again.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let mut text = std::fs::read_to_string(&pfile).unwrap();
    text.push_str("# written by something that is not the owner\n");
    std::fs::write(&pfile, &text).unwrap();
    std::fs::write(r.home.home.acked_dir().join("policy.toml"), &text).unwrap();
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    let out = planner_spawns(&r, &planner, &ppane, "3c").await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{out:?}");
    assert_eq!(v["command"]["level"], "click", "{out:?}");
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.payload
            .as_str()
            .contains("not one the owner acknowledged")));
}

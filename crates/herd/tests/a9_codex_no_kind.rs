//! Codex starts and closes on the fake herdr, the way herdr 0.9.5 lists Codex 0.154.0:
//! with herd's name and no kind
//! (`agent: null`) while it starts, and again while it shuts down after `/quit`. The composer
//! is the 28 Nov one, with its background colour (herd-composer `codex_background.rs`), and
//! the built-in Codex manifest starts in `worker_cwd`.
//!
//! herd's agent with no kind is herd's only in herd's own pane, in this herdr lifetime, with
//! herd's exact name and the terminal herd recorded (before any was recorded, the one the start
//! placed), and a kind that shows up must be the manifest's. Every other agent with no kind is
//! foreign: the attack variants at the end.

mod common;

use std::time::Duration;

use common::*;
use herdr_client::fake::{FakeHerdr, KindLag, LaunchOutcome, LaunchPlan, PromptPlan, Reply};
use herdr_client::AgentStatus;
use serde_json::Value;

/// The rebuilt 28 Nov screens; the first is the idle 119x40 screen with the background.
const BG: &str = include_str!("../../herd-composer/tests/fixtures/codex-0.154.0-bg.jsonl");

fn codex_idle() -> String {
    BG.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["state"] == "idle" && v["variant"] == "bg")
        .and_then(|v| v["visible_ansi"].as_str().map(str::to_string))
        .expect("the rebuilt idle screen")
}

/// A rig whose workers may run Codex (unattended), with a plan `demo` and an
/// item `demo/3c` made from a local shell, and herdr listing Codex with no kind for `lag`.
async fn codex_rig(lag: KindLag) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(codex_idle()),
            session: None,
        },
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(300),
        then: AgentStatus::Idle,
        screen_after: Some(codex_idle()),
    });
    fake.set_kind_lag(lag);
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set(
                "profile.toml",
                "roles.worker.allow.codex",
                "unattended".into(),
            )
            .set(
                "profile.toml",
                "roles.worker.models.codex",
                "gpt-5.6-luna".into(),
            )
    })
    .await;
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
    let out = r
        .herd(
            None,
            None,
            &[
                "item", "add", "demo", "3c", "--title", "W", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    r
}

/// `herd spawn demo/3c --harness codex` from a local shell, approved by the owner; returns the
/// command id.
async fn spawn_codex(r: &mut Rig) -> String {
    let out = r
        .herd(
            None,
            None,
            &[
                "--json",
                "spawn",
                "demo/3c",
                "--harness",
                "codex",
                "--perm",
                "unattended",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    id
}

async fn ended(r: &Rig, id: &str) -> herd_store::model::Command {
    r.wait_status(id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await
}

/// herdd's `agent.get` answers that named `name` with no kind.
fn kindless_answers(r: &Rig, name: &str) -> usize {
    r.fake
        .exchanges()
        .iter()
        .filter(|x| x.request.id.starts_with("herdd") && x.request.method == "agent.get")
        .filter_map(|x| x.answer.clone())
        .filter(|a| {
            a.pointer("/result/agent/name") == Some(&Value::String(name.to_string()))
                && a.pointer("/result/agent/agent").is_none_or(Value::is_null)
        })
        .count()
}

async fn notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.as_str().to_string())
        .collect()
}

async fn bound(r: &Rig, sid: &str) -> bool {
    r.events()
        .await
        .iter()
        .any(|e| e.kind == "session.bound" && e.session_id.as_deref() == Some(sid))
}

/// herdd's requests after `from` that write to, or read the screen or processes of, `pane`.
fn touches(r: &Rig, pane: &str, from: usize) -> Vec<String> {
    const LISTING: &[&str] = &[
        "ping",
        "session.snapshot",
        "workspace.list",
        "tab.list",
        "tab.get",
        "agent.list",
        "agent.get",
        "pane.list",
        "pane.get",
        "pane.layout",
        "layout.export",
    ];
    r.fake
        .requests()
        .iter()
        .skip(from)
        .filter(|q| q.id.starts_with("herdd"))
        .filter(|q| !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.params.to_string().contains(&format!("\"{pane}\"")))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_a_codex_start_waits_while_herdr_lists_its_agent_with_no_kind() {
    // Spike runs 1 and 2: `pane_lost` 5 ms after herd made the pane. Now the start waits for
    // the kind, binds herd's agent and types the first prompt once.
    let mut r = codex_rig(KindLag {
        at_start: Duration::from_millis(800),
        at_exit: Duration::ZERO,
    })
    .await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let res = c.result.clone().unwrap().to_value();
    assert_eq!(res["prompt_started"], true, "{res}");
    let steps: Vec<String> = res["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect();
    for step in ["cwd", "shell", "agent.start", "ready", "bound", "typed"] {
        assert!(steps.iter().any(|s| s == step), "{step}: {res}");
    }
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    assert_eq!(s.harness, "codex");
    assert_eq!(s.state.as_str(), "live", "{s:?}");
    let name = s.name.clone().unwrap();
    assert!(
        kindless_answers(&r, &name) >= 2,
        "herdr never listed it without a kind"
    );
    // The skeleton started it in `worker_cwd`, with the unattended argv.
    let start = r.requests("agent.start");
    assert_eq!(start.len(), 1);
    assert_eq!(start[0].params["kind"], "codex");
    let args: Vec<&str> = start[0].params["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        args.windows(2)
            .any(|w| w == ["--sandbox", "danger-full-access"]),
        "{args:?}"
    );
    // The first prompt once, and the observer leaves the row alone.
    assert_eq!(r.requests("agent.prompt").len(), 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.session(&sid).await.state.as_str(), "live");
    let n = notices(&r).await;
    assert!(
        n.iter()
            .all(|t| !t.contains("another agent") && !t.contains("did not start")),
        "{n:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_a_clean_codex_close_ends_exited_while_herdr_lists_it_with_no_kind() {
    // Spike runs 4 and 5: `/quit` went out once and Codex left cleanly, but the close ended
    // `stale_binding` and the row `lost` ("another agent holds the session's terminal").
    // Now: codex, then no kind for a while, then gone; the row ends `exited`.
    let mut r = codex_rig(KindLag {
        at_start: Duration::from_millis(300),
        at_exit: Duration::from_millis(1200),
    })
    .await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    let (name, pane) = (s.name.clone().unwrap(), s.pane_id.clone().unwrap());
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let before = kindless_answers(&r, &name);
    let out = r.herd(None, None, &["--json", "close", &sid]).await;
    assert_eq!(out.code, 8, "close: {out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    let c = ended(&r, &cid).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.result.clone().unwrap().to_value()["forced"], false);
    assert!(
        kindless_answers(&r, &name) > before,
        "herdr never listed the leaving agent without a kind"
    );
    let quits: Vec<_> = r
        .requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["text"] == "/quit")
        .collect();
    assert_eq!(quits.len(), 1);
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == pane.as_str()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.session(&sid).await.state.as_str(), "exited");
    let ends: Vec<String> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.ended" && e.session_id.as_deref() == Some(&sid))
        .map(|e| {
            e.payload.to_value()["state"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_eq!(ends, vec!["exited".to_string()]);
    assert!(!r
        .events()
        .await
        .iter()
        .any(|e| e.kind == "signal.session.gone" && e.session_id.as_deref() == Some(&sid)));
    let n = notices(&r).await;
    assert!(n.iter().all(|t| !t.contains("another agent")), "{n:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_codex_in_a_mode_its_manifest_does_not_offer_is_refused_with_the_reason() {
    // The built-in Codex manifest offers `unattended`
    // only. The profile allows Codex up to `unattended`, so `ask` and `reviewed` pass the
    // profile's cap; the manifest refuses them at submit, so nothing waits for an approve
    // and nothing reaches herdr.
    let mut r = codex_rig(KindLag::default()).await;
    r.fake.clear_requests();
    for perm in ["ask", "reviewed"] {
        let out = r
            .herd(
                None,
                None,
                &[
                    "--json",
                    "spawn",
                    "demo/3c",
                    "--harness",
                    "codex",
                    "--perm",
                    perm,
                ],
            )
            .await;
        assert_ne!(out.code, 0, "{perm}: {out:?}");
        assert_ne!(out.code, 8, "{perm}: nothing waits for a click: {out:?}");
        // The command is stored refused; the message (the modes the manifest offers) is
        // pinned in herd-exec's `acts.rs`.
        let c = &json_of(&out)["command"];
        assert_eq!(c["status"], "refused", "{perm}: {out:?}");
        assert_eq!(c["reason"], "not_allowed", "{perm}: {out:?}");
        assert_eq!(c["params"]["perm"], perm, "{perm}: {out:?}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.requests("agent.start").is_empty() && r.requests("tab.create").is_empty());
    // The offered mode still starts.
    let id = spawn_codex(&mut r).await;
    assert_eq!(ended(&r, &id).await.status.as_str(), "done");
}

/// Waits until herdd sent `agent.start` for the spawn `id`; returns herd's pane, the name herd
/// started its agent with, and the request count at that moment.
async fn at_agent_start(r: &Rig) -> (String, String, usize) {
    r.until("agent.start", Duration::from_secs(10), || async {
        r.fake
            .exchanges()
            .iter()
            .any(|x| x.request.id.starts_with("herdd") && x.request.method == "agent.start")
    })
    .await;
    let q = r.requests("agent.start").pop().unwrap();
    (
        q.params["pane_id"].as_str().unwrap().to_string(),
        q.params["name"].as_str().unwrap().to_string(),
        r.fake.requests().len(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_an_agent_with_no_kind_in_herds_pane_is_herds_only_with_its_name_and_terminal() {
    // While herd waits for its agent's kind, herd's pane comes to hold an agent with no kind
    // that is not herd's: another name in the same terminal; herd's name in another terminal
    // (the pane closed and its id given to a new pane); herd's name whose kind shows up as
    // another harness. None is herd's agent: the start ends `pane_lost`, binds nothing and
    // never types, reads or closes that pane.
    for variant in ["other name", "other terminal", "other kind"] {
        let mut r = codex_rig(KindLag {
            at_start: Duration::from_secs(5),
            at_exit: Duration::ZERO,
        })
        .await;
        let id = spawn_codex(&mut r).await;
        let (pane, herds, _) = at_agent_start(&r).await;
        let from = r.fake.requests().len();
        if variant == "other terminal" {
            // The test's own client (not herdd) closes herd's pane; herdr gives its id to a
            // new pane with another terminal.
            r.fake.client().pane_close(&pane).await.unwrap();
        }
        let (p, h, v) = (pane.clone(), herds.clone(), variant);
        r.fake.with_model(move |m| match v {
            "other name" => {
                assert!(m.exit_agent(&p));
                assert!(m.add_agent(&p, Some("mine"), "codex", AgentStatus::Idle));
                assert!(m.set_agent_kind_reported(&p, false));
            }
            "other terminal" => {
                assert!(m.add_tab_reusing_pane_id("w1", &p, None).is_some());
                assert!(m.add_agent(&p, Some(&h), "codex", AgentStatus::Idle));
                assert!(m.set_agent_kind_reported(&p, false));
            }
            _ => {
                assert!(m.exit_agent(&p));
                assert!(m.add_agent(&p, Some(&h), "claude", AgentStatus::Idle));
            }
        });
        let c = ended(&r, &id).await;
        assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{variant}: {c:?}");
        let sid = c.session_id.clone().unwrap();
        assert!(!bound(&r, &sid).await, "{variant}: herd's row was bound");
        assert_ne!(r.session(&sid).await.state.as_str(), "live", "{variant}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(touches(&r, &pane, from), Vec::<String>::new(), "{variant}");
        assert!(r.requests("agent.prompt").is_empty(), "{variant}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_an_agent_with_no_kind_before_herds_agent_start_is_not_herds() {
    // Before herd sent `agent.start`, an agent with herd's exact name and no kind appears in
    // herd's new pane: someone else started it. herd never starts into it, reads it or binds
    // it: `pane_lost`.
    let mut r = codex_rig(KindLag::default()).await;
    let main = r.first_pane();
    let pi = r.fake.client().pane_process_info(&main).await.unwrap();
    r.fake.script(
        "pane.process_info",
        Reply::Delay(
            Duration::from_millis(800),
            Box::new(Reply::Result(
                serde_json::json!({"type": "pane_process_info", "process_info": pi}),
            )),
        ),
    );
    let id = spawn_codex(&mut r).await;
    r.until("pane.process_info", Duration::from_secs(10), || async {
        r.fake
            .requests()
            .iter()
            .any(|q| q.id.starts_with("herdd") && q.method == "pane.process_info")
    })
    .await;
    let q = r
        .fake
        .requests()
        .into_iter()
        .find(|q| q.id.starts_with("herdd") && q.method == "pane.process_info")
        .unwrap();
    let pane = q.params["pane_id"].as_str().unwrap().to_string();
    let from = r.fake.requests().len();
    let p = pane.clone();
    r.fake.with_model(move |m| {
        assert!(m.add_agent(&p, Some("demo-3c"), "codex", AgentStatus::Idle));
        assert!(m.set_agent_kind_reported(&p, false));
    });
    let c = ended(&r, &id).await;
    assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{c:?}");
    let sid = c.session_id.clone().unwrap();
    assert_eq!(r.session(&sid).await.name.as_deref(), Some("demo-3c"));
    assert!(!bound(&r, &sid).await);
    assert!(r.requests("agent.start").is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(touches(&r, &pane, from), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_an_agent_with_herds_name_and_no_kind_in_a_foreign_pane_is_never_herds() {
    // The owner runs an agent named like herd's next worker, in a pane of their own, listed
    // with no kind. herd never takes it for its own: the worker gets another name and its own
    // pane, and herd never types into, reads or closes the owner's pane.
    let mut r = codex_rig(KindLag::default()).await;
    let owners = r.first_pane();
    let o = owners.clone();
    r.fake.with_model(move |m| {
        assert!(m.add_agent(&o, Some("demo-3c"), "codex", AgentStatus::Idle));
        assert!(m.set_agent_kind_reported(&o, false));
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let from = r.fake.requests().len();
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    let sid = c.session_id.clone().unwrap();
    let s = r.session(&sid).await;
    assert_ne!(s.name.as_deref(), Some("demo-3c"), "{s:?}");
    assert_ne!(s.pane_id.as_deref(), Some(owners.as_str()), "{s:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(touches(&r, &owners, from), Vec::<String>::new());
    // The owner's agent has a row of its own, unmanaged.
    let theirs: Vec<_> = r
        .sessions()
        .await
        .into_iter()
        .filter(|x| x.pane_id.as_deref() == Some(owners.as_str()))
        .collect();
    assert!(!theirs.is_empty());
    assert!(theirs.iter().all(|x| x.role.is_none()), "{theirs:?}");
    // And herdr refusing the name does not change that: `agent_name_taken` for herd's start.
    let mut r = codex_rig(KindLag::default()).await;
    r.fake.script(
        "agent.start",
        Reply::error("agent_name_taken", "agent name demo-3c is already in use"),
    );
    let owners = r.first_pane();
    let from = r.fake.requests().len();
    let id = spawn_codex(&mut r).await;
    r.until("agent.start", Duration::from_secs(10), || async {
        !r.requests("agent.start").is_empty()
    })
    .await;
    let o = owners.clone();
    r.fake.with_model(move |m| {
        assert!(m.add_agent(&o, Some("demo-3c"), "codex", AgentStatus::Idle));
        assert!(m.set_agent_kind_reported(&o, false));
    });
    let c = ended(&r, &id).await;
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    assert!(!bound(&r, &sid).await);
    assert_ne!(r.session(&sid).await.state.as_str(), "live");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(touches(&r, &owners, from), Vec::<String>::new());
    assert!(r.requests("agent.prompt").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_another_agent_with_no_kind_after_quit_is_not_closed() {
    // `/quit` went out; herd's agent drops its kind, and before it is gone another agent with
    // no kind takes herd's terminal (an agent of the owner's started in herd's shell). It is
    // not herd's agent leaving: the close closes nothing and the row ends `lost`, not
    // `exited`.
    let mut r = codex_rig(KindLag {
        at_start: Duration::ZERO,
        at_exit: Duration::from_secs(3),
    })
    .await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let out = r.herd(None, None, &["--json", "close", &sid]).await;
    assert_eq!(out.code, 8, "close: {out:?}");
    let cid = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&cid).await;
    r.until("/quit", Duration::from_secs(10), || async {
        r.requests("agent.prompt")
            .iter()
            .any(|q| q.params["text"] == "/quit")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let from = r.fake.requests().len();
    let p = pane.clone();
    r.fake.with_model(move |m| {
        assert!(m.exit_agent(&p));
        assert!(m.add_agent(&p, Some("mine"), "codex", AgentStatus::Idle));
        assert!(m.set_agent_kind_reported(&p, false));
    });
    let c = ended(&r, &cid).await;
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.session(&sid).await.state.as_str(), "lost");
    assert_eq!(touches(&r, &pane, from), Vec::<String>::new());
    assert!(r.fake.with_model(|m| m.pane_exists(&pane)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_an_agent_in_herds_pane_after_herdr_refused_herds_start_is_not_herds() {
    // herdr refuses herd's `agent.start` outright (`agent_name_taken`, `agent_pane_busy`): it
    // launched nothing for herd. Meanwhile herd's own pane holds an agent with herd's exact
    // name, listed with no kind (or already with Codex's): someone else started it. herd
    // never reads its screen, binds it, types into it or closes its pane.
    for (code, kind_shown) in [
        ("agent_name_taken", false),
        ("agent_pane_busy", false),
        ("agent_name_taken", true),
    ] {
        let mut r = codex_rig(KindLag::default()).await;
        r.fake.script(
            "agent.start",
            Reply::Delay(
                Duration::from_millis(400),
                Box::new(Reply::error(code, "refused")),
            ),
        );
        let id = spawn_codex(&mut r).await;
        let (pane, herds, _) = at_agent_start(&r).await;
        let from = r.fake.requests().len();
        let (p, h) = (pane.clone(), herds.clone());
        r.fake.with_model(move |m| {
            assert!(m.add_agent(&p, Some(&h), "codex", AgentStatus::Idle));
            assert!(m.set_agent_kind_reported(&p, kind_shown));
        });
        let c = ended(&r, &id).await;
        assert_eq!(
            (c.status.as_str(), c.reason.as_deref()),
            ("failed", Some("start_failed")),
            "{code}: {c:?}"
        );
        let sid = c.session_id.clone().unwrap();
        // The kind shows up later: still not herd's agent.
        let p = pane.clone();
        r.fake.with_model(move |m| {
            m.set_agent_kind_reported(&p, true);
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!bound(&r, &sid).await, "{code}: herd's row was bound");
        assert_ne!(r.session(&sid).await.state.as_str(), "live", "{code}");
        assert_eq!(touches(&r, &pane, from), Vec::<String>::new(), "{code}");
        assert!(r.requests("agent.prompt").is_empty(), "{code}");
        assert!(r.fake.with_model(|m| m.pane_exists(&pane)), "{code}");
    }
}

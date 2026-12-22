//! The board's actions end to end on the fake herdr: session
//! references, `message.post`, `pane.focus`, `pane.reply`, `session.wake` (herdd's rule and
//! the owner's click), the nudges herd runs and the forge nudges' need for a PR,
//! `session.restart` of a live, a lost and a restored session, and the owner's `pane.move`,
//! `pane.swap` and `pane.resize`.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::{Ctx, Request, Response};
use herdr_client::fake::{LaunchOutcome, LaunchPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

/// `cmd.submit` by the owner on the web.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

/// `cmd.submit` on herdd's socket with `ctx` (a pane's environment), or as `local`.
async fn socket_submit(r: &Rig, ctx: Option<Ctx>, id: &str, kind: &str, params: Value) -> Value {
    let socket = r.home.home.socket();
    let req = json!({"id": id, "kind": kind, "params": params});
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("a10", "cmd.submit", req.as_object().unwrap().clone());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

fn ctx(pane: &str, session: &str) -> Option<Ctx> {
    Some(Ctx {
        pane: Some(pane.to_string()),
        session: Some(session.to_string()),
        ..Ctx::default()
    })
}

async fn done(r: &Rig, id: &str) -> herd_store::model::Command {
    r.wait_status(
        id,
        &["done", "failed", "unknown", "refused", "expired"],
        Duration::from_secs(15),
    )
    .await
}

fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Every `session.wake` of a session, oldest first.
async fn wakes_of(r: &Rig, session: &str) -> Vec<herd_store::model::Command> {
    let (store, s) = (r.d().store().clone(), session.to_string());
    store
        .read(move |v| {
            v.commands(&herd_store::model::CommandFilter::of_session(
                s,
                herd_protocol::CommandKind::SessionWake,
            ))
        })
        .await
        .unwrap()
}

/// A request of `method` on herdd's socket from a pane's environment.
async fn socket_call(r: &Rig, ctx: Option<Ctx>, method: &str, params: Value) -> Value {
    let socket = r.home.home.socket();
    let method = method.to_string();
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("a10", &method, params.as_object().unwrap().clone());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

/// The pointer line of the example profile.
fn pointer(r: &Rig) -> String {
    std::fs::read_to_string(
        r.home
            .home
            .profile_dir()
            .join("templates/nudges/pointer.txt"),
    )
    .unwrap()
    .trim_end()
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_open_pane_by_id_name_and_pane_reaches_herds_pane_only() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    for (i, reference) in [worker.clone(), name.clone(), wpane.clone()]
        .iter()
        .enumerate()
    {
        let id = format!("c_a10focus{i:016}");
        let v = owner_submit(&mut r, &id, "pane.focus", json!({"session": reference})).await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
        let c = done(&r, &id).await;
        assert_eq!(c.status.as_str(), "done", "{reference}: {c:?}");
        assert_eq!(c.session_id.as_deref(), Some(worker.as_str()));
    }
    let focused: Vec<String> = r
        .requests("pane.focus")
        .iter()
        .map(|q| q.params["pane_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(focused, vec![wpane.clone(); 3]);
    // An agent of the owner's: neither its name nor its pane resolves.
    let owners = r.fake.with_model(|m| {
        let (_, pane) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&pane, Some("mine"), "claude", AgentStatus::Idle));
        pane
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    for reference in ["mine", owners.as_str()] {
        let v = owner_submit(
            &mut r,
            &format!("c_a10focusx{}", reference.len()),
            "pane.focus",
            json!({"session": reference}),
        )
        .await;
        assert_eq!(v["error"]["code"], "not_found", "{v}");
    }
    assert_eq!(r.requests("pane.focus").len(), 3);
    // A worker may not focus panes.
    let w = r.session(&worker).await;
    let v = socket_submit(
        &r,
        ctx(&wpane, &worker),
        "c_a10focusw0000000001",
        "pane.focus",
        json!({"session": w.id}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
}

/// Methods that only list or describe (as in the a8 audit).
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_the_owner_opens_a_pane_herd_did_not_start_and_nothing_else() {
    // The owner may focus a pane herd did not start, from the web and from a shell, by
    // its herdr pane id or by the unmanaged row herd keeps for it. No session may, and herd
    // does nothing else to that pane.
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let secret = "the owner's private screen";
    let owners = r.fake.with_model(|m| {
        let (_, pane) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&pane, Some("mine"), "claude", AgentStatus::Idle));
        assert!(m.set_screen(&pane, secret));
        pane
    });
    r.until(
        "the owner's agent has a row",
        Duration::from_secs(10),
        || async {
            r.live_sessions()
                .await
                .iter()
                .any(|s| s.pane_id.as_deref() == Some(owners.as_str()) && s.role.is_none())
        },
    )
    .await;
    let row = r
        .live_sessions()
        .await
        .into_iter()
        .find(|s| s.pane_id.as_deref() == Some(owners.as_str()))
        .unwrap()
        .id;
    let from = r.fake.requests().len();
    // The board offers Open pane for it, and still no preview.
    let v = r.rpc("sessions.list", json!({})).await;
    let listed = v["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == row.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(listed["focusable"], true, "{listed}");
    let v = r.rpc("pane.peek", json!({"panes": [owners]})).await;
    assert_eq!(v["result"]["panes"][0]["text"], Value::Null, "{v}");
    // The owner on the web, by pane id and by the row.
    for (i, params) in [json!({"pane": owners}), json!({"session": row})]
        .into_iter()
        .enumerate()
    {
        let id = format!("c_a10ffocus{i:015}");
        let v = owner_submit(&mut r, &id, "pane.focus", params).await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
        let c = done(&r, &id).await;
        assert_eq!(c.status.as_str(), "done", "{c:?}");
        assert_eq!(c.result.unwrap().to_value()["pane"], owners.as_str());
    }
    // A shell of the owner's (`local`, the CLI's caller).
    let v = socket_submit(
        &r,
        None,
        "c_a10ffocuslocal00001",
        "pane.focus",
        json!({"pane": owners}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    assert_eq!(v["result"]["command"]["actor"]["kind"], "local", "{v}");
    assert_eq!(
        done(&r, "c_a10ffocuslocal00001").await.status.as_str(),
        "done"
    );
    // herd's planner and worker may not, by pane or by row; nor by the agent's name or its
    // pane as a session reference.
    let mut n = 0;
    for (pane, session) in [(&ppane, &planner), (&wpane, &worker)] {
        for params in [json!({"pane": owners}), json!({"session": row})] {
            n += 1;
            let id = format!("c_a10ffocussess{n:07}");
            let v = socket_submit(&r, ctx(pane, session), &id, "pane.focus", params).await;
            assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
            assert_eq!(v["result"]["command"]["actor"]["kind"], "session", "{v}");
        }
        for reference in ["mine", owners.as_str()] {
            n += 1;
            let id = format!("c_a10ffocussess{n:07}");
            let v = socket_submit(
                &r,
                ctx(pane, session),
                &id,
                "pane.focus",
                json!({"session": reference}),
            )
            .await;
            assert_eq!(v["error"]["code"], "not_found", "{v}");
        }
    }
    // Every other act on the owner's agent stays refused, for the owner too.
    for (i, (kind, params)) in [
        ("pane.reply", json!({"session": row, "text": "yes"})),
        ("session.wake", json!({"session": row})),
        ("session.restart", json!({"session": row})),
        ("session.close", json!({"session": row, "force": true})),
        ("nudge.continue", json!({"session": row})),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("c_a10ffocusother{i:06}");
        let v = owner_submit(&mut r, &id, kind, params).await;
        let status = v["result"]["command"]["status"].as_str().unwrap_or("");
        assert!(
            status == "refused" || v["error"]["code"] == "precondition",
            "{kind}: {v}"
        );
    }
    // The owner closes the tab: its pane id is not herdr's any more, so it is not focused.
    r.fake.client().pane_close(&owners).await.unwrap();
    let v = owner_submit(
        &mut r,
        "c_a10ffocusgone000001",
        "pane.focus",
        json!({"pane": owners}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10ffocusgone000001").await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("no_pane"))
    );
    // What herdd sent about the owner's pane: listings, and the three focuses the owner
    // asked for. Never a screen or process read, a keystroke or a close.
    let about: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.params.to_string().contains(&format!("\"{owners}\"")))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect();
    let focus = format!("pane.focus {}", json!({"pane_id": owners}));
    assert_eq!(about, vec![focus; 3], "{about:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_the_owner_moves_swaps_and_resizes_panes_from_the_board() {
    // The owner on the web moves, swaps and resizes herdr panes, the owner's and herd's
    // own, end to end through herdd. No session and no `local` shell may, and herd does
    // nothing else to the owner's panes.
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let secret = "the owner's private screen";
    let (tab_b, a, b) = r.fake.with_model(|m| {
        let (_, a) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&a, Some("mine"), "claude", AgentStatus::Idle));
        assert!(m.set_screen(&a, secret));
        let (tab_b, b) = m.add_tab("w1", None).unwrap();
        assert!(m.set_screen(&b, secret));
        (tab_b, a, b)
    });
    let tab_of = |r: &Rig, pane: &str| {
        r.fake.with_model(|m| {
            m.snapshot()
                .panes
                .items
                .iter()
                .find(|p| p.pane_id == pane)
                .map(|p| p.tab_id.clone())
                .unwrap()
        })
    };
    let from = r.fake.requests().len();
    // A session (herd's worker, from its pane) and a shell of the owner's (`local`) are
    // refused before herdr hears of it.
    let asks = [
        (
            "pane.move",
            json!({"pane": a, "tab": tab_b, "target": b, "split": "right", "ratio": 0.5}),
        ),
        ("pane.swap", json!({"pane": a, "target": b})),
        (
            "pane.resize",
            json!({"pane": a, "direction": "left", "amount": 0.1}),
        ),
    ];
    for (i, (kind, params)) in asks.iter().enumerate() {
        for (who, c) in [("session", ctx(&wpane, &worker)), ("local", None)] {
            let id = format!("c_a10arrange{who:.5}{i:09}");
            let v = socket_submit(&r, c, &id, kind, params.clone()).await;
            assert_eq!(
                v["result"]["command"]["status"], "refused",
                "{who} {kind}: {v}"
            );
            assert_eq!(
                v["result"]["command"]["reason"], "not_allowed",
                "{who} {kind}: {v}"
            );
            assert_eq!(v["result"]["command"]["actor"]["kind"], who, "{v}");
        }
    }
    let sent: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect();
    assert!(sent.is_empty(), "{sent:#?}");
    assert_ne!(tab_of(&r, &a), tab_b);
    // The owner on the web: each kind runs at once (no level) and ends done.
    let mut ids = Vec::new();
    for (i, (kind, params)) in asks.iter().enumerate() {
        let id = format!("c_a10arrangeowner{i:09}");
        let v = owner_submit(&mut r, &id, kind, params.clone()).await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{kind}: {v}");
        let c = done(&r, &id).await;
        assert_eq!(c.status.as_str(), "done", "{kind}: {c:?}");
        assert_eq!(
            c.result.as_ref().unwrap().to_value()["changed"],
            true,
            "{c:?}"
        );
        assert_eq!(
            (c.actor_kind.as_str(), c.channel.as_str()),
            ("owner", "web")
        );
        ids.push(id);
        if i == 0 {
            assert_eq!(tab_of(&r, &a), tab_b);
        }
    }
    // herd's own worker pane too: it shares the plan's tab with the planner.
    let id = "c_a10arrangeownerherd1";
    let v = owner_submit(
        &mut r,
        id,
        "pane.resize",
        json!({"pane": wpane, "direction": "left", "amount": 0.2}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        c.result.unwrap().to_value(),
        json!({"pane": wpane, "direction": "left", "amount": 0.2, "changed": true})
    );
    ids.push(id.to_string());
    // The audit trail: each command decided as the owner's on the web, started and finished
    // done, in that order.
    let events = r.events().await;
    for id in &ids {
        let mine: Vec<_> = events
            .iter()
            .filter(|e| e.cause.as_deref() == Some(id.as_str()) && e.kind.starts_with("cmd."))
            .collect();
        let kinds: Vec<&str> = mine.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["cmd.decided", "cmd.started", "cmd.finished"],
            "{id}"
        );
        assert_eq!(
            (mine[0].actor_kind.as_str(), mine[0].channel.as_str()),
            ("owner", "web"),
            "{id}"
        );
        assert_eq!(mine[0].payload.to_value()["status"], "approved", "{id}");
        assert_eq!(mine[2].payload.to_value()["status"], "done", "{id}");
    }
    // What herdd sent beyond listings: the four calls the owner asked for, each once, and
    // nothing else about the owner's panes (no screen or process read, keys or close).
    let about: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .filter(|q| {
            let p = q.params.to_string();
            p.contains(&format!("\"{a}\"")) || p.contains(&format!("\"{b}\""))
        })
        .map(|q| q.method.clone())
        .collect();
    assert_eq!(
        about,
        vec!["pane.move", "pane.swap", "pane.resize"],
        "{about:#?}"
    );
    assert_eq!(r.requests("pane.resize").len(), 2);
    for p in [&a, &b] {
        assert_eq!(
            r.fake
                .with_model(|m| m.screen(p).map(str::to_string))
                .as_deref(),
            Some(secret)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_pane_names_show_for_every_pane_from_listings_only() {
    // The owner names panes in herdr (`herdr pane rename`): herd's own worker's, an agent's of
    // the owner's and a shell's. `layout.get` shows each name, taken from the snapshot herd
    // reads anyway; nothing of the owner's panes is read for it.
    let mut r = Rig::ready().await;
    let (_, ppane, _, wpane, _) = r.worker().await;
    let secret = "the owner's private screen";
    let (owners, shell) = r.fake.with_model(|m| {
        let (_, agent) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&agent, Some("mine"), "claude", AgentStatus::Idle));
        assert!(m.set_screen(&agent, secret));
        let (_, shell) = m.add_tab("w1", None).unwrap();
        assert!(m.set_screen(&shell, secret));
        (agent, shell)
    });
    let from = r.fake.requests().len();
    let herdr = r.fake.client();
    for (pane, name) in [
        (&wpane, "api review"),
        (&owners, "my notes"),
        (&shell, "logs"),
    ] {
        herdr.pane_rename(pane, Some(name)).await.unwrap();
    }
    let want = [
        (wpane.clone(), "api review"),
        (owners.clone(), "my notes"),
        (shell.clone(), "logs"),
    ];
    let mut labels = std::collections::BTreeMap::new();
    for _ in 0..60 {
        let v = r.rpc("layout.get", json!({})).await;
        labels.clear();
        for ws in v["result"]["workspaces"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            for t in ws["tabs"].as_array().cloned().unwrap_or_default() {
                for p in t["panes"].as_array().cloned().unwrap_or_default() {
                    labels.insert(p["pane"].as_str().unwrap().to_string(), p["label"].clone());
                }
            }
        }
        if want.iter().all(|(p, n)| labels.get(p) == Some(&json!(n))) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for (p, n) in &want {
        assert_eq!(labels.get(p), Some(&json!(n)), "{p}: {labels:?}");
    }
    // herd names the panes it starts (the planner's here; the worker's the owner renamed);
    // a pane of the owner's nobody named has no label.
    assert_eq!(labels.get(&ppane), Some(&json!("Demo plan · planner")));
    assert!(
        labels
            .iter()
            .filter(|(p, _)| **p != ppane && !want.iter().any(|(w, _)| w == *p))
            .all(|(_, l)| l.is_null()),
        "{labels:?}"
    );
    // herdd sent nothing about the owner's panes but listings.
    let about: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .filter(|q| {
            let s = q.params.to_string();
            s.contains(&format!("\"{owners}\"")) || s.contains(&format!("\"{shell}\""))
        })
        .map(|q| format!("{} {}", q.method, q.params))
        .collect();
    assert!(about.is_empty(), "{about:?}");
    let screens = r
        .fake
        .with_model(|m| [&owners, &shell].map(|p| m.screen(p).map(str::to_string)));
    assert_eq!(
        screens,
        [Some(secret.to_string()), Some(secret.to_string())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_messages_reach_a_session_an_items_worker_and_a_plans_planner_never_typed() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let prompts = r.requests("agent.prompt").len();
    for (i, to) in [worker.as_str(), "demo/3b", "demo"].iter().enumerate() {
        let id = format!("c_a10msg{i:018}");
        let v = owner_submit(
            &mut r,
            &id,
            "message.post",
            json!({"to": to, "text": format!("note {i}\nsecond line")}),
        )
        .await;
        assert_eq!(v["result"]["command"]["status"], "done", "{to}: {v}");
        let want = if *to == "demo" { &planner } else { &worker };
        assert_eq!(
            r.command(&id).await.session_id.as_deref(),
            Some(want.as_str()),
            "{to}"
        );
    }
    // The worker reads its two messages with `herd events`.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["events", "--jsonl"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let posted: Vec<Value> = out
        .stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["kind"] == "message.posted")
        .collect();
    assert_eq!(posted.len(), 2, "{}", out.stdout);
    assert_eq!(posted[0]["payload"]["text"], "note 0\nsecond line");
    assert_eq!(posted[0]["payload"]["from"], "owner");
    // The planner posts to its worker; a message is never typed into a pane.
    let v = socket_submit(
        &r,
        ctx(&ppane, &planner),
        "c_a10msgplanner00000001",
        "message.post",
        json!({"to": worker, "text": "rebase first"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(r.requests("agent.prompt").len(), prompts);
    // Text with a control character, or over 8 KiB, is refused.
    for (i, text) in ["bell \u{7}".to_string(), "x".repeat(8 * 1024 + 1)]
        .iter()
        .enumerate()
    {
        let v = owner_submit(
            &mut r,
            &format!("c_a10msgbad{i:015}"),
            "message.post",
            json!({"to": worker, "text": text}),
        )
        .await;
        assert_eq!(v["error"]["code"], "bad_request", "{v}");
    }
    // Never to an agent herd did not start: the owner's own agent, named by its row's id.
    let owners = r.fake.with_model(|m| {
        let (_, pane) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&pane, Some("mine"), "claude", AgentStatus::Idle));
        pane
    });
    let mine = {
        let mut found = None;
        for _ in 0..50 {
            found = r
                .live_sessions()
                .await
                .into_iter()
                .find(|s| s.pane_id.as_deref() == Some(owners.as_str()));
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        found.expect("the owner's agent has a row").id
    };
    let v = owner_submit(
        &mut r,
        "c_a10msgowners00000001",
        "message.post",
        json!({"to": mine, "text": "hi"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
    // `local` (a shell without a pane) may not post (`herd tell` stays refused).
    let v = socket_submit(
        &r,
        None,
        "c_a10msglocal000000001",
        "message.post",
        json!({"to": worker, "text": "hi"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
    // A second plan with its planner: the worker of `demo` may not post into it.
    let out = r.herd(None, None, &["register", "other", "--create"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r.herd(None, None, &["--json", "plan", "other"]).await;
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = done(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let other = c.session_id.unwrap();
    let opane = r.session(&other).await.pane_id.unwrap();
    let out = r
        .herd(Some(&opane), Some(&other), &["register", "other"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = socket_submit(
        &r,
        ctx(&wpane, &worker),
        "c_a10msgcross00000001",
        "message.post",
        json!({"to": "other", "text": "hi"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
    assert_eq!(v["result"]["command"]["reason"], "not_allowed", "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_reply_waits_for_the_pane_to_rest_and_is_typed_once() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("worker working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    let v = owner_submit(
        &mut r,
        "c_a10reply0000000001",
        "pane.reply",
        json!({"session": worker, "text": "Use the second option."}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        r.command("c_a10reply0000000001").await.status.as_str(),
        "approved",
        "held while the pane works"
    );
    assert!(prompts_to(&r, &name)
        .iter()
        .all(|t| t != "Use the second option."));
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    let c = done(&r, "c_a10reply0000000001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let typed = prompts_to(&r, &name)
        .iter()
        .filter(|t| *t == "Use the second option.")
        .count();
    assert_eq!(typed, 1);
    // Only the owner on the web replies.
    let v = socket_submit(
        &r,
        None,
        "c_a10replylocal000001",
        "pane.reply",
        json!({"session": worker, "text": "go"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_herd_ask_opens_an_ask_incident_that_a_reply_passes() {
    // The CLI sends `source: "ask"`, herdd opens the incident with
    // source `ask`, and the owner's reply is typed past it; the row clears at the
    // `working` the reply starts. A permission report keeps refusing a reply (herd-exec).
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let open_blocked = |r: &Rig| {
        let store = r.d().store().clone();
        let w = worker.clone();
        async move {
            store
                .read(move |v| v.incidents_of(None, Some(&w)))
                .await
                .unwrap()
                .into_iter()
                .filter(|i| i.kind == "session.blocked" && i.closed_at.is_none())
                .collect::<Vec<_>>()
        }
    };
    let open = open_blocked(&r).await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].source, "ask", "{open:?}");
    let v = owner_submit(
        &mut r,
        "c_a10askreply00000001",
        "pane.reply",
        json!({"session": worker, "text": "Use Postgres."}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10askreply00000001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let typed = prompts_to(&r, &name)
        .iter()
        .filter(|t| *t == "Use Postgres.")
        .count();
    assert_eq!(typed, 1);
    // The reply started a turn (herdr says `working`): the question is answered, the row is
    // `working` and no `blocked` stays open, so later nudges are not held by it.
    assert_eq!(r.session(&worker).await.status.as_str(), "working");
    assert!(
        open_blocked(&r).await.is_empty(),
        "{:?}",
        open_blocked(&r).await
    );
    let board = r.rpc("board.get", json!({})).await;
    let rows = board["result"]["sections"]["needs_you"].as_array().unwrap();
    assert!(
        !rows
            .iter()
            .any(|row| row["session"]["id"] == worker.as_str()),
        "{board}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_herdd_files_one_wake_per_unread_head_and_the_owner_may_wake() {
    let mut r = Rig::prepared().await;
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let wakes = |r: &Rig| {
        let r = r.d().store().clone();
        let w = worker.clone();
        async move {
            r.read(move |v| v.commands(&herd_store::model::CommandFilter::default()))
                .await
                .unwrap()
                .into_iter()
                .filter(|c| c.kind == "session.wake" && c.session_id.as_deref() == Some(&w))
                .collect::<Vec<_>>()
        }
    };
    assert!(wakes(&r).await.is_empty(), "no news, no wake");
    let v = owner_submit(
        &mut r,
        "c_a10wakemsg000000001",
        "message.post",
        json!({"to": worker, "text": "the spec changed"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a wake filed", Duration::from_secs(10), || async {
        !wakes(&r).await.is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let filed = wakes(&r).await;
    assert_eq!(filed.len(), 1, "one per unread head: {filed:?}");
    assert_eq!(
        filed[0].status.as_str(),
        "suggested",
        "session.wake is click"
    );
    assert_eq!(filed[0].actor_kind, "herdd");
    r.approve(&filed[0].id).await;
    let c = done(&r, &filed[0].id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let pointer = std::fs::read_to_string(
        r.home
            .home
            .profile_dir()
            .join("templates/nudges/pointer.txt"),
    )
    .unwrap();
    assert_eq!(prompts_to(&r, &name).last().unwrap(), pointer.trim_end());
    // The owner may submit a wake too (here the news is still unread).
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;
    let v = owner_submit(
        &mut r,
        "c_a10wakeowner0000001",
        "session.wake",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10wakeowner0000001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    // The worker reads its news: a wake now is refused at submit (nothing to point at).
    let wpane = r.session(&worker).await.pane_id.unwrap();
    assert_eq!(
        r.herd(Some(&wpane), Some(&worker), &["events"]).await.code,
        0
    );
    let v = owner_submit(
        &mut r,
        "c_a10wakeowner0000002",
        "session.wake",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "already_read", "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_at_auto_a_worker_that_never_reads_gets_one_pointer_per_unread_head_up_to_the_cap() {
    // Review finding 1: at `auto` (an away window can raise the wake there) a worker that
    // never runs `herd events` got a pointer every turn. Now one per unread head, and the
    // `[caps]` entry of the example (2 per session) stops the rest.
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"session.wake\"", "auto".into())
    })
    .await;
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let pointer = pointer(&r);
    let typed = |r: &Rig| {
        prompts_to(r, &name)
            .iter()
            .filter(|t| **t == pointer)
            .count()
    };
    for round in 1..=2usize {
        let v = owner_submit(
            &mut r,
            &format!("c_a10automsg{round:010}"),
            "message.post",
            json!({"to": worker, "text": format!("news {round}")}),
        )
        .await;
        assert_eq!(v["result"]["command"]["status"], "done", "{v}");
        r.until("the pointer typed", Duration::from_secs(10), || async {
            typed(&r) == round
        })
        .await;
        // Several turns end while the news stays unread: no second pointer for it.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(typed(&r), round, "one pointer per unread head");
        let w = wakes_of(&r, &worker).await;
        assert_eq!(w.len(), round, "{w:#?}");
        // The worker reads its news: the next message is a new head.
        assert_eq!(
            r.herd(Some(&wpane), Some(&worker), &["events"]).await.code,
            0
        );
    }
    // A third head: the cap (2 typed wakes per session) refuses the wake, nothing is typed.
    let v = owner_submit(
        &mut r,
        "c_a10automsg0000000003",
        "message.post",
        json!({"to": worker, "text": "news 3"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a capped wake", Duration::from_secs(10), || async {
        wakes_of(&r, &worker)
            .await
            .iter()
            .any(|c| c.status.as_str() == "refused" && c.reason.as_deref() == Some("cap"))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(typed(&r), 2, "stopped at the cap");
    let w = wakes_of(&r, &worker).await;
    assert_eq!(w.len(), 3, "the capped wake is not filed again: {w:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_dismissed_wake_stays_dismissed_and_reading_the_news_withdraws_a_waiting_one() {
    let mut r = Rig::prepared().await;
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let v = owner_submit(
        &mut r,
        "c_a10dismissmsg000001",
        "message.post",
        json!({"to": worker, "text": "the spec changed"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a wake card", Duration::from_secs(10), || async {
        !wakes_of(&r, &worker).await.is_empty()
    })
    .await;
    let first = wakes_of(&r, &worker).await.remove(0);
    assert_eq!(first.status.as_str(), "suggested");
    let v = r.rpc("cmd.dismiss", json!({"id": first.id})).await;
    assert!(v.get("result").is_some(), "{v}");
    // The card does not come back for the same news, and an idle to done flip (herdr shows a
    // finished turn as done) is no new resting period.
    tokio::time::sleep(Duration::from_millis(800)).await;
    r.fake.set_agent_status(&wpane, AgentStatus::Done);
    r.until("worker done", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "done"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let w = wakes_of(&r, &worker).await;
    assert_eq!(w.len(), 1, "nothing filed again: {w:#?}");
    assert_eq!(w[0].status.as_str(), "dismissed");
    // The worker reads; new news makes a new card, and reading that news withdraws it.
    assert_eq!(
        r.herd(Some(&wpane), Some(&worker), &["events"]).await.code,
        0
    );
    let v = owner_submit(
        &mut r,
        "c_a10dismissmsg000002",
        "message.post",
        json!({"to": worker, "text": "and again"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a second wake card", Duration::from_secs(10), || async {
        wakes_of(&r, &worker).await.len() == 2
    })
    .await;
    let second = wakes_of(&r, &worker).await.remove(1);
    assert_eq!(second.status.as_str(), "suggested");
    assert_eq!(
        r.herd(Some(&wpane), Some(&worker), &["events"]).await.code,
        0
    );
    r.until(
        "the waiting wake withdrawn",
        Duration::from_secs(10),
        || async { r.command(&second.id).await.status.as_str() == "dismissed" },
    )
    .await;
    let c = r.command(&second.id).await;
    assert_eq!(c.reason.as_deref(), Some("already_read"), "{c:?}");
    let v = r.rpc("cmd.approve", json!({"id": second.id})).await;
    assert!(
        v.get("error").is_some(),
        "a withdrawn wake cannot be approved: {v}"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(wakes_of(&r, &worker).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_no_wake_is_filed_for_a_restored_row() {
    // The rule files wakes only for a row whose binding herd made (`bound_by_herd`): a row
    // re-bound to an agent herd did not start gets none, not even a refused one.
    let mut r = Rig::prepared().await;
    r.timings.wake_grace_override = Some(Duration::from_millis(200));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane, _, _, _) = r.worker().await;
    // The planner reads what the story gave it (its spawn's `cmd.finished`): any wake for that
    // is withdrawn, and the count is taken here.
    assert_eq!(
        r.herd(Some(&ppane), Some(&planner), &["events"]).await.code,
        0
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let before = wakes_of(&r, &planner).await;
    assert!(before.iter().all(|c| c.status.is_terminal()), "{before:#?}");
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("herdr back", Duration::from_secs(10), || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    r.fake.with_model(|m| {
        assert!(m.add_agent(&ppane, None, "claude", AgentStatus::Idle));
    });
    r.until("planner restored", Duration::from_secs(15), || async {
        let p = r.session(&planner).await;
        p.state.as_str() == "live" && p.status.is_resting()
    })
    .await;
    let restored = r
        .rpc("sessions.list", json!({}))
        .await
        .to_string()
        .contains("\"restored\":true");
    assert!(restored, "the planner's row is restored");
    // News for the planner (a message posted to it), past the grace.
    let p2 = planner.clone();
    r.d()
        .store()
        .write(herd_store::model::Origin::owner(), move |tx| {
            tx.append_event(
                herd_store::model::EventDraft::new(herd_protocol::EventKind::MessagePosted)
                    .subject(herd_store::model::Subject::session(&p2))
                    .field("from", "owner")
                    .field("text", "news for a restored row"),
            )
            .map(drop)
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let w = wakes_of(&r, &planner).await;
    assert_eq!(w.len(), before.len(), "no wake for a restored row: {w:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_permission_report_sent_as_ask_stays_a_report() {
    // Only a question may come in as `herd ask`: a permission request a hook reports with
    // source `ask` opens a `report` incident, which no reply or wake passes.
    let r = Rig::ready().await;
    let mut r = r;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let v = socket_call(
        &r,
        ctx(&wpane, &worker),
        "session.report",
        json!({"harness": "claude", "event": "blocked", "source": "ask",
               "blocked_kind": "permission", "tool": "Bash"}),
    )
    .await;
    assert!(v.get("result").is_some(), "{v}");
    let store = r.d().store().clone();
    let w = worker.clone();
    let open: Vec<_> = store
        .read(move |v| v.incidents_of(None, Some(&w)))
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == "session.blocked" && i.closed_at.is_none())
        .collect();
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].source, "report", "{open:?}");
    // A reply is held, never typed past it.
    let v = owner_submit(
        &mut r,
        "c_a10permask00000001",
        "pane.reply",
        json!({"session": worker, "text": "yes"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(prompts_to(&r, &name).iter().all(|t| t != "yes"));
    assert_ne!(
        r.command("c_a10permask00000001").await.status.as_str(),
        "done"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_held_reply_is_dropped_when_the_question_is_answered_in_the_pane() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // The owner starts typing the answer in the pane: the composer is not empty, so the
    // board's reply is held.
    r.fake
        .with_model(|m| m.set_screen(&wpane, &sample("idle-unsent")));
    let v = owner_submit(
        &mut r,
        "c_a10dropreply0000001",
        "pane.reply",
        json!({"session": worker, "text": "Use Postgres."}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        r.command("c_a10dropreply0000001").await.status.as_str(),
        "approved",
        "held while the composer holds text"
    );
    // The owner sends it in the pane: herdr says working, the question is answered.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("the reply dropped", Duration::from_secs(10), || async {
        r.command("c_a10dropreply0000001").await.status.as_str() == "dismissed"
    })
    .await;
    let c = r.command("c_a10dropreply0000001").await;
    assert_eq!(c.reason.as_deref(), Some("answered"), "{c:?}");
    assert!(
        c.result
            .as_ref()
            .is_some_and(|v| v.to_value()["note"].as_str().is_some()),
        "{c:?}"
    );
    assert!(
        r.events()
            .await
            .iter()
            .any(|e| e.kind == "notice.raised"
                && e.payload.as_str().contains("c_a10dropreply0000001"))
    );
    // The turn ends with an empty composer: the reply is never typed.
    r.fake.with_model(|m| m.set_screen(&wpane, &idle_screen()));
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(prompts_to(&r, &name).iter().all(|t| t != "Use Postgres."));
    // A reply sent with no question open is not touched by a turn (as before).
    let v = owner_submit(
        &mut r,
        "c_a10dropreply0000002",
        "pane.reply",
        json!({"session": worker, "text": "Carry on."}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10dropreply0000002").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_stuck_workers_get_continue_nudges_up_to_the_cap() {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"nudge.continue\"", "auto".into())
    })
    .await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    let nudges = |r: &Rig| {
        let s = r.d().store().clone();
        let w = worker.clone();
        async move {
            s.read(move |v| v.commands(&herd_store::model::CommandFilter::default()))
                .await
                .unwrap()
                .into_iter()
                .filter(|c| c.kind == "nudge.continue" && c.session_id.as_deref() == Some(&w))
                .collect::<Vec<_>>()
        }
    };
    r.until("three nudges filed", Duration::from_secs(30), || async {
        nudges(&r).await.len() >= 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let all = nudges(&r).await;
    let done_n = all.iter().filter(|c| c.status.as_str() == "done").count();
    let capped = all
        .iter()
        .filter(|c| c.status.as_str() == "refused" && c.reason.as_deref() == Some("cap"))
        .count();
    assert_eq!(done_n, 2, "{all:#?}");
    assert!(capped >= 1, "{all:#?}");
    // Each answers its own incident.
    let mut incidents: Vec<Value> = all
        .iter()
        .map(|c| c.params.to_value()["incident"].clone())
        .collect();
    incidents.dedup();
    assert_eq!(incidents.len(), all.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_nudge_below_click_waits_and_forge_nudges_need_a_pr() {
    let mut r = Rig::prepared().await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    let store = r.d().store().clone();
    let w = worker.clone();
    r.until("a nudge filed", Duration::from_secs(10), || {
        let (store, w) = (store.clone(), w.clone());
        async move {
            store
                .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
                .await
                .unwrap()
                .iter()
                .any(|c| c.kind == "nudge.continue" && c.session_id.as_deref() == Some(&w))
        }
    })
    .await;
    let c = store
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.kind == "nudge.continue")
        .unwrap();
    // The example's level is suggest: the owner sees it and may only dismiss it.
    assert_eq!(c.status.as_str(), "suggested", "{c:?}");
    assert_eq!(c.level.as_deref(), Some("suggest"));
    let v = r.rpc("cmd.approve", json!({"id": c.id})).await;
    assert_eq!(v["error"]["detail"]["reason"], "level", "{v}");
    // The forge nudges need an item with a PR (a13_forge types them into a PR's worker).
    for kind in ["nudge.ci", "nudge.conflict", "nudge.comments"] {
        let v = owner_submit(
            &mut r,
            &format!("c_a10forge{:016}", kind.len()),
            kind,
            json!({"session": worker}),
        )
        .await;
        assert_eq!(v["error"]["code"], "precondition", "{v}");
        assert_eq!(v["error"]["detail"]["reason"], "no_pr", "{v}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_restart_of_a_live_session_closes_then_resumes_on_the_same_row() {
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let before = r.session(&worker).await;
    let hs = before
        .harness_session_id
        .clone()
        .expect("a harness session id");
    let v = owner_submit(
        &mut r,
        "c_a10restart00000001",
        "session.restart",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10restart00000001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let after = r.session(&worker).await;
    assert_eq!(after.state.as_str(), "live");
    assert_ne!(after.pane_id.as_deref(), Some(wpane.as_str()), "a new pane");
    assert_eq!(after.harness_session_id.as_deref(), Some(hs.as_str()));
    // The exit line went to herd's agent, the old pane closed, the new start resumed.
    assert!(r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == wpane));
    let start = r.requests("agent.start").last().unwrap().clone();
    let args: Vec<String> = start.params["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    assert!(
        args.windows(2).any(|w| w[0] == "--resume" && w[1] == hs),
        "{args:?}"
    );
    assert!(
        r.events().await.iter().any(|e| e.kind == "session.started"
            && e.session_id.as_deref() == Some(worker.as_str())
            && e.payload.to_value()["restarted"] == true),
        "the row started again in place"
    );
}

/// How many `session.turn_done` incidents the session ever had.
async fn turns_done(r: &Rig, sid: &str) -> usize {
    let s = sid.to_string();
    r.d()
        .store()
        .read(move |v| v.incidents_of(None, Some(&s)))
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == "session.turn_done")
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_restart_that_loads_its_conversation_finishes_no_turn() {
    // A harness that resumes a conversation shows `working` while it loads it, and herdr
    // marks the rest it is ready in as completed work. herd starts the agent again here
    // itself (`session.restart`), and nothing was done: no `session.turn_done`, so the board
    // lists nothing under Finished, and the stuck clock does not start again from a turn.
    // herd binds its agent with the number of the rest it found it ready in; once it bound
    // it with none, and the first reading counted the load as a turn.
    let mut r = Rig::ready().await;
    r.fake.with_model(|m| m.work_before_ready());
    let (_, _, worker, wpane, _) = r.worker().await;
    // A new start that shows `working` before it is ready is bound the same way: one turn,
    // the first prompt's.
    r.until(
        "the first prompt's turn",
        Duration::from_secs(5),
        || async { turns_done(&r, &worker).await >= 1 },
    )
    .await;
    assert_eq!(
        turns_done(&r, &worker).await,
        1,
        "starting finished no turn"
    );
    let before = r.session(&worker).await;
    let v = owner_submit(
        &mut r,
        "c_a10restartload0001",
        "session.restart",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10restartload0001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    // The restart left the status `unknown`: a resting one means the observer has read the
    // new agent at rest, and that reading is where a turn would have been counted.
    r.until("resting after the load", Duration::from_secs(5), || async {
        let s = r.session(&worker).await;
        s.state.as_str() == "live" && s.status.is_resting()
    })
    .await;
    let after = r.session(&worker).await;
    assert_ne!(after.pane_id.as_deref(), Some(wpane.as_str()), "a new pane");
    assert!(
        after.completion_seq.is_some_and(|n| n > 0),
        "herdr marked the rest after the load as completed work, and herd stored its number: \
         {:?}",
        after.completion_seq
    );
    assert_eq!(
        turns_done(&r, &worker).await,
        1,
        "loading a conversation finished no turn"
    );
    assert_eq!(after.last_turn_done_at, before.last_turn_done_at);

    // The next turn is a real one and counts.
    let pane = after.pane_id.clone().unwrap();
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&pane, AgentStatus::Idle);
    r.until("the next finished turn", Duration::from_secs(5), || async {
        turns_done(&r, &worker).await == 2
    })
    .await;
    assert!(r.session(&worker).await.last_turn_done_at > before.last_turn_done_at);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_restart_of_a_lost_session_starts_it_and_a_restored_one_is_refused() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    // herdr restarts. The owner's Claude takes the planner's old pane: order 2c binds the
    // planner's row to it (restored). The worker's agent is gone: its row ends lost.
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("herdr back", Duration::from_secs(10), || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    r.fake.with_model(|m| {
        assert!(m.add_agent(&ppane, None, "claude", AgentStatus::Idle));
    });
    r.until(
        "planner restored, worker lost",
        Duration::from_secs(15),
        || async {
            let p = r.session(&planner).await;
            let w = r.session(&worker).await;
            p.state.as_str() == "live" && w.state.as_str() == "lost"
        },
    )
    .await;
    let closes = r.requests("pane.close").len();
    let v = owner_submit(
        &mut r,
        "c_a10restartrest00001",
        "session.restart",
        json!({"session": planner}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "in_use", "{v}");
    assert_eq!(
        v["error"]["message"],
        "Close the restored pane yourself, then restart."
    );
    assert_eq!(r.requests("pane.close").len(), closes, "nothing closed");
    // The lost worker: started again, no close.
    tokio::time::sleep(r.timings.reconnect_grace + Duration::from_millis(300)).await;
    let v = owner_submit(
        &mut r,
        "c_a10restartlost00001",
        "session.restart",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10restartlost00001").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(
        r.requests("pane.close").len(),
        closes,
        "a lost row is not closed"
    );
    let w = r.session(&worker).await;
    assert_eq!(w.state.as_str(), "live");
    assert_ne!(w.pane_id.as_deref(), Some(wpane.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_a_restart_whose_resume_exits_at_once_leaves_the_row_lost_and_restartable() {
    let mut r = Rig::ready().await;
    let (_, _, worker, _, _) = r.worker().await;
    let hs = r
        .session(&worker)
        .await
        .harness_session_id
        .expect("a harness session id");
    r.fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(100),
        outcome: LaunchOutcome::ExitAtOnce,
    });
    let v = owner_submit(
        &mut r,
        "c_a10restartfail00001",
        "session.restart",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10restartfail00001").await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    let w = r.session(&worker).await;
    assert_eq!(w.state.as_str(), "lost", "restartable, not exited: {w:?}");
    let notice = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised" && e.session_id.as_deref() == Some(worker.as_str()))
        .map(|e| {
            e.payload.to_value()["text"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .find(|t| t.contains("restarted again"))
        .expect("a notice for the failed restart");
    assert!(notice.contains(&hs), "the resume line: {notice}");
    assert!(notice.contains("--resume"), "{notice}");
    // A second Restart is accepted and starts it.
    r.fake.on_agent_start(ready_plan());
    tokio::time::sleep(r.timings.reconnect_grace).await;
    let v = owner_submit(
        &mut r,
        "c_a10restartfail00002",
        "session.restart",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = done(&r, "c_a10restartfail00002").await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_open_pane_after_a_herdd_restart_reaches_herds_live_worker() {
    // herdd restarts with the same herdr: the worker's row was bound before the new
    // connection. Once herdr is outside the reconnect grace, the board offers Open pane and
    // the focus by id and by pane reaches herd's pane after the agent check.
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let bound = r.session(&worker).await.bound_at;
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    let row = r.session(&worker).await;
    assert_eq!(row.state.as_str(), "live");
    assert_eq!(row.bound_at, bound, "bound before this connection");
    let list = r.rpc("sessions.list", json!({})).await;
    let me = list["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == worker.as_str())
        .cloned()
        .unwrap();
    assert_eq!(me["focusable"], true, "{me}");
    for (i, reference) in [worker.clone(), wpane.clone()].iter().enumerate() {
        let id = format!("c_a10refocus{i:014}");
        let v = owner_submit(&mut r, &id, "pane.focus", json!({"session": reference})).await;
        assert_eq!(
            v["result"]["command"]["status"], "approved",
            "{reference}: {v}"
        );
        let c = done(&r, &id).await;
        assert_eq!(c.status.as_str(), "done", "{reference}: {c:?}");
    }
    let focused = r
        .requests("pane.focus")
        .iter()
        .filter(|q| q.params["pane_id"] == wpane.as_str())
        .count();
    assert_eq!(focused, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_sessions_list_says_why_wake_reply_and_restart_would_be_refused() {
    let mut r = Rig::ready().await;
    let (_, _, worker, _, _) = r.worker().await;
    let row_of = |list: &Value, id: &str| {
        list["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .cloned()
            .unwrap()
    };
    let list = r.rpc("sessions.list", json!({})).await;
    let me = row_of(&list, &worker);
    assert_eq!(me["focusable"], true, "{me}");
    assert!(me.get("unavailable").is_none(), "{me}");
    // The row's version has no tested composer, and its harness session id is gone.
    let w = worker.clone();
    r.d()
        .store()
        .write(herd_store::model::Origin::herdd(), move |tx| {
            tx.update_session(
                &w,
                herd_store::model::SessionPatch {
                    harness_version: Some(Some("9.9.9".into())),
                    ..Default::default()
                },
                "test",
            )
            .map(drop)
        })
        .await
        .unwrap();
    let list = r.rpc("sessions.list", json!({})).await;
    let me = row_of(&list, &worker);
    assert_eq!(me["unavailable"]["session.wake"], "no_composer", "{me}");
    assert_eq!(me["unavailable"]["pane.reply"], "no_composer", "{me}");
}

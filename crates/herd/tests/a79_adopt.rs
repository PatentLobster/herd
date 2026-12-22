//! Adopting an agent herd did not start (wire.md section 8, `session.adopt`). On the fake
//! herdr with herdd in process: the owner runs Claude Code, Codex and an unnamed Claude in
//! panes of their own, under a profile without `nudges/adopted.txt`. One of them runs `herd
//! register demo` from its pane: the registration is done, and its adoption as the plan's
//! planner waits for the owner (exit 8). Approved with confirm, the same row is herd's
//! planner of `demo` in place: `herd whoami` there says so, `herd contract` prints its
//! contract, and herd types its built-in adopted line once the composer is empty. The owner
//! adopts a worker on the web directly, which runs its item, and the unnamed Claude as the
//! desk: herdr renames it `desk-2`, since another agent holds `desk`, and the line reaches it
//! by that name. A rename herdr refuses fails the adoption, and nothing is stored. Refused: a
//! worker for an item in a dark lane (`sandbox`), a second planner while one is live
//! (`in_use`), Codex as a planner (its manifest lacks the role), a row that is herd's already,
//! and any adoption a session herd runs asks for.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::format_ms;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const HOUR: i64 = 3_600_000;
const LINE: &str = "Run `herd contract` and follow it.";

/// Items of kind `research` are in a lane of their own, which the owner may turn dark.
const LANES: &str = r#"
[[lane]]
name = "research"
match = { kind = "research" }
dark = { "nudge.continue" = "auto" }
max_hours = 2
"#;

async fn started() -> Rig {
    let mut r = Rig::prepared().await;
    let dir = r.home.home.profile_dir();
    let pfile = dir.join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANES}")).unwrap();
    // A profile from before adoption has no line of its own: herd types the built-in one.
    std::fs::remove_file(dir.join("templates/nudges/adopted.txt")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// A pane of the owner's in a workspace of its own, with an agent herd did not start.
fn owners_agent(r: &Rig, ws: &str, kind: &str, name: Option<&str>, screen: &str) -> String {
    r.fake.with_model(|m| {
        let (_, pane) = m.add_tab(ws, None).expect("tab");
        assert!(m.add_agent(&pane, name, kind, herdr_client::AgentStatus::Idle));
        m.set_screen(&pane, screen);
        pane
    })
}

/// The live row herd keeps for the agent in `pane`.
async fn row_in(r: &Rig, pane: &str) -> herd_store::model::Session {
    let deadline = std::time::Instant::now() + T;
    loop {
        let found = r
            .live_sessions()
            .await
            .into_iter()
            .find(|s| s.pane_id.as_deref() == Some(pane));
        if let Some(s) = found {
            return s;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "herd never saw the agent in {pane}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// How many times herd typed the adopted line into the agent named `name`.
fn lines_typed(r: &Rig, name: &str) -> usize {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name && q.params["text"] == LINE)
        .count()
}

async fn adopt(r: &mut Rig, id: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "session.adopt", "params": params}),
    )
    .await
}

fn refusal(v: &Value) -> (&str, &str) {
    (
        v["error"]["code"]
            .as_str()
            .unwrap_or_else(|| panic!("no error: {v}")),
        v["error"]["detail"]["reason"].as_str().unwrap_or_default(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a79_the_owner_adopts_agents_herd_did_not_start_in_place() {
    let mut r = started().await;
    for args in [
        vec!["register", "demo", "--create", "--title", "Demo plan"],
        vec![
            "item",
            "add",
            "demo",
            "w1",
            "--title",
            "Small fix",
            "--kind",
            "task",
        ],
        vec![
            "item",
            "add",
            "demo",
            "r1",
            "--title",
            "Look into it",
            "--kind",
            "research",
        ],
    ] {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    let ws = r.fake.with_model(|m| m.add_workspace("mine"));
    // The owner's Claude Code starts with a draft in its composer.
    let triage = owners_agent(&r, &ws, "claude", Some("triage"), &sample("idle-unsent"));
    let spike = owners_agent(&r, &ws, "claude", Some("spike"), &idle_screen());
    let other = owners_agent(&r, &ws, "claude", Some("other"), &idle_screen());
    let cx = owners_agent(&r, &ws, "codex", Some("cx"), "");
    let anon = owners_agent(&r, &ws, "claude", None, &idle_screen());
    let desk = owners_agent(&r, &ws, "codex", Some("desk"), "");
    let row = row_in(&r, &triage).await;
    for p in [&spike, &other, &cx, &anon, &desk] {
        assert_eq!(row_in(&r, p).await.role, None);
    }
    assert_eq!(row.role, None, "{row:?}");

    // The board's rows: what each may be adopted as. An unnamed one too: herd names it.
    let list = r.rpc("sessions.list", json!({})).await;
    let shown = |pane: &str| -> Value {
        list["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["pane"] == pane)
            .cloned()
            .unwrap_or_else(|| panic!("no row in {pane}: {list}"))
    };
    assert_eq!(
        shown(&triage)["adopt_roles"],
        json!(["planner", "worker", "desk"])
    );
    assert_eq!(shown(&cx)["adopt_roles"], json!(["worker"]));
    assert_eq!(
        shown(&anon)["adopt_roles"],
        json!(["planner", "worker", "desk"])
    );
    for p in [&triage, &anon] {
        assert!(shown(p)["unavailable"].get("session.adopt").is_none());
    }

    // The agent registers the plan from its own pane: the registration is done, and its
    // adoption as the plan's planner waits for the owner.
    let out = r
        .herd(Some(&triage), None, &["--json", "register", "demo"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    assert!(out.stderr.contains("waiting for the owner"), "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "done", "{v}");
    let adopt_id = v["command"]["result"]["adopt"]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("no adoption: {v}"))
        .to_string();
    assert_eq!(
        v["command"]["result"]["adopt"]["status"], "suggested",
        "{v}"
    );
    let c = r.command(&adopt_id).await;
    assert_eq!(
        (c.actor_kind.as_str(), c.session_id.as_deref()),
        ("local", Some(row.id.as_str()))
    );
    assert_eq!(c.params.to_value()["role"], "planner");
    assert_eq!(
        r.session(&row.id).await.role,
        None,
        "nothing changes before the approval"
    );

    // A loosening a local caller filed takes the owner's confirm.
    let v = r.rpc("cmd.approve", json!({"id": adopt_id})).await;
    assert_eq!(refusal(&v), ("precondition", "confirm"), "{v}");
    let v = r
        .rpc("cmd.approve", json!({"id": adopt_id, "confirm": true}))
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let s = r.session(&row.id).await;
    assert_eq!(
        (s.role.as_deref(), s.plan_id.as_deref(), s.name.as_deref()),
        (Some("planner"), Some("demo"), Some("triage"))
    );
    assert_eq!(
        (s.pane_id.as_deref(), s.terminal_id),
        (Some(triage.as_str()), row.terminal_id)
    );
    assert_eq!(s.contract_via.as_deref(), Some("first_prompt"));
    assert_eq!(s.perm, None, "its permission mode stays unknown");
    let events = r.events().await;
    let adopted = events
        .iter()
        .find(|e| e.kind == "session.adopted")
        .expect("session.adopted");
    assert_eq!(
        adopted.payload.to_value(),
        json!({"role": "planner", "name": "triage", "pane": triage, "plan": "demo"})
    );
    assert!(events.iter().any(|e| e.kind == "notice.raised"
        && e.payload.to_value()["kind"] == "loosened"
        && e.payload.as_str().contains(&row.id)));
    let plan = r
        .d()
        .store()
        .read(|v| v.plan("demo"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.planner_session_id.as_deref(), Some(row.id.as_str()));

    // In its pane it is herd's planner now.
    let out = r.herd(Some(&triage), None, &["--json", "whoami"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let w = json_of(&out);
    assert_eq!(
        (w["actor"]["kind"].as_str(), w["role"].as_str()),
        (Some("session"), Some("planner")),
        "{w}"
    );
    let out = r.herd(Some(&triage), None, &["contract"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout
            .contains("You are triage, the planner of plan demo"),
        "{out:?}"
    );

    // herd types the line once the composer is empty, never over the owner's draft.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(lines_typed(&r, "triage"), 0, "not over the draft");
    r.fake.with_model(|m| m.set_screen(&triage, &idle_screen()));
    r.until("the adopted line typed", T, || async {
        lines_typed(&r, "triage") == 1
    })
    .await;

    // Refused: a second planner while one is live, Codex as a planner.
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000001",
        json!({"pane": other, "role": "planner", "plan": "demo"}),
    )
    .await;
    assert_eq!(refusal(&v), ("precondition", "in_use"), "{v}");
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000002",
        json!({"pane": cx, "role": "planner", "plan": "demo"}),
    )
    .await;
    assert_eq!(refusal(&v), ("refused", "not_allowed"), "{v}");

    // An unnamed agent gets the desk's name first. When herdr refuses the rename, the
    // adoption fails and nothing is stored.
    r.fake.script(
        "agent.rename",
        herdr_client::fake::Reply::error("agent_name_taken", "agent name desk-2 is in use"),
    );
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000003",
        json!({"pane": anon, "role": "desk"}),
    )
    .await;
    assert_eq!(refusal(&v), ("precondition", "rename"), "{v}");
    let anon_row = row_in(&r, &anon).await;
    assert_eq!(anon_row.role, None);
    assert_eq!(count(&r, "session.adopted").await, 1);
    let herdr = r.fake.client();
    assert_eq!(herdr.agent_get(&anon).await.unwrap().name, None);

    // Adopted, it is renamed `desk-2`, since the owner's Codex holds `desk`, and the line
    // reaches it by that name.
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000008",
        json!({"pane": anon, "role": "desk"}),
    )
    .await;
    let c = &v["result"]["command"];
    assert_eq!(c["status"], "done", "{v}");
    assert_eq!(c["result"]["name"], "desk-2", "{v}");
    let renames: Vec<Value> = r
        .requests("agent.rename")
        .into_iter()
        .map(|q| q.params)
        .collect();
    assert_eq!(
        renames,
        vec![
            json!({"target": anon, "name": "desk-2"}),
            json!({"target": anon, "name": "desk-2"}),
        ]
    );
    assert_eq!(
        herdr.agent_get("desk-2").await.unwrap().pane_id,
        anon.as_str()
    );
    let s = r.session(&anon_row.id).await;
    assert_eq!(
        (s.role.as_deref(), s.name.as_deref(), s.state.as_str()),
        (Some("desk"), Some("desk-2"), "live")
    );
    r.until("the desk's line typed", T, || async {
        lines_typed(&r, "desk-2") == 1
    })
    .await;

    // A worker for an item in a dark lane would run outside the sandbox the lane gives.
    let until = format_ms(r.clock.advance(0) + HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a79dark0000000000001", "kind": "lane.switch",
                   "params": {"lights": {"research": "dark"}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000004",
        json!({"pane": spike, "role": "worker", "item": "demo/r1"}),
    )
    .await;
    assert_eq!(refusal(&v), ("precondition", "sandbox"), "{v}");
    assert_eq!(v["error"]["next"], "herd spawn demo/r1", "{v}");

    // The owner adopts a worker on the web: it runs at once, and the item runs.
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000005",
        json!({"pane": spike, "role": "worker", "item": "demo/w1"}),
    )
    .await;
    let c = &v["result"]["command"];
    assert_eq!(c["status"], "done", "{v}");
    let worker = c["result"]["session"].as_str().unwrap().to_string();
    assert_eq!(
        c["params"]["session"],
        worker.as_str(),
        "the pane became the row's id: {v}"
    );
    let s = r.session(&worker).await;
    assert_eq!(
        (s.role.as_deref(), s.item_id.as_deref()),
        (Some("worker"), Some("demo/w1"))
    );
    let item = r
        .d()
        .store()
        .read(|v| v.item("demo/w1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.state.as_str(), "running", "{item:?}");
    r.until("the worker's line typed", T, || async {
        lines_typed(&r, "spike") == 1
    })
    .await;
    let reply = c["result"]["reply"].as_str().unwrap().to_string();
    assert_eq!(r.command(&reply).await.actor_kind, "owner");

    // A row that is herd's already, by id and by pane.
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000006",
        json!({"session": worker, "role": "desk"}),
    )
    .await;
    assert_eq!(refusal(&v), ("precondition", "state"), "{v}");
    let v = adopt(
        &mut r,
        "c_a79adopt0000000000007",
        json!({"pane": triage, "role": "desk"}),
    )
    .await;
    assert_eq!(refusal(&v), ("precondition", "state"), "{v}");

    // A session herd runs adopts nothing; a shell without a pane names its target.
    let out = r
        .herd(Some(&triage), None, &["adopt", &other, "--desk"])
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    let out = r.herd(None, None, &["adopt", "--desk"]).await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(r.session(&row_in(&r, &other).await.id).await.role, None);
    assert_eq!(count(&r, "session.adopted").await, 3);
    r.shutdown().await;
}

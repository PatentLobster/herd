//! A lane's `sandbox` key and the sandbox across restarts (profile.md section 5, "Sandbox").
//! On the fake herdr with herdd in process; the token program is a stand-in that prints a
//! token that is not real.
//!
//! - A lane with `sandbox = false` starts its sessions without the sandbox while it is dark.
//!   Taking the line out applies at once; putting it back waits for the owner's approval.
//! - A session whose last start ran in its sandbox starts in it again on a restart: after its
//!   item was forced Lit, and after its lane's sandbox was turned off. Once the owner took it
//!   over and handed it back, the next start follows the lane.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use common::*;
use herd_protocol::format_ms;
use herdr_client::fake::FakeHerdr;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(20);

/// What the token program prints. Not a real token.
const TOKEN: &str = "ghs_a66NotARealTokenOnlyForThisTest0001";

/// One lane for task items; `demo/3b` is one.
const LANE: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// The line that turns the lane's sandbox off, after its `max_hours`.
const OFF: &str = "max_hours = 8\nsandbox = false\n";

/// A started rig with the example profile, `lane` appended to `policy.toml`, `session.start`
/// at `click`, and `[sandbox] gh_token` from a program that prints [`TOKEN`].
async fn rig(lane: &str) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .unset("profile.toml", "sandbox")
    })
    .await;
    let dir = r.home.home.profile_dir();
    let policy = dir.join("policy.toml");
    let text = std::fs::read_to_string(&policy).unwrap();
    std::fs::write(&policy, format!("{text}\n{lane}")).unwrap();
    let bin = r.scratch.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("token");
    std::fs::write(&program, format!("#!/bin/sh\nprintf '%s\\n' '{TOKEN}'\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let profile = dir.join("profile.toml");
    let text = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(
        &profile,
        format!(
            "{text}\n[sandbox]\ngh_token = {{ argv = [\"{}\"] }}\n",
            path_str(&program)
        ),
    )
    .unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

fn edit_policy(r: &Rig, from: &str, to: &str) {
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let after = text.replace(from, to);
    assert_ne!(after, text, "nothing to replace: {from}");
    std::fs::write(&pfile, after).unwrap();
}

/// The owner sets the light of the lane on the board, for two hours.
async fn set_light(r: &mut Rig, light: &str) {
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": format!("c_a66_light_{light}_0001"), "kind": "lane.switch",
                   "params": {"lights": {"tasks": light}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
}

/// The worker of `demo/3b`, spawned, approved and resting; returns its start.
async fn start_3b(r: &mut Rig) -> herd_store::model::Command {
    let (planner, pane) = r.planner().await;
    let id = r.spawn_3b(&planner, &pane).await;
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("the worker resting", T, || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    c
}

/// An act of the owner's on the board that ends at once.
async fn owner(r: &mut Rig, id: &str, kind: &str, params: Value) {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": kind, "params": params}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
}

/// The owner restarts the session from the board; returns the restart once it is done and the
/// session rests again.
async fn restart(r: &mut Rig, id: &str, sid: &str) -> herd_store::model::Command {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "session.restart", "params": {"session": sid}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = r
        .wait_status(id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    r.until("the session resting", T, || async {
        r.session(sid).await.status.is_resting()
    })
    .await;
    c
}

/// The `sandbox` step of a start, if it has one.
fn sandbox_step(c: &herd_store::model::Command) -> Option<Value> {
    c.result.clone().unwrap().to_value()["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|s| s.get("sandbox").cloned())
}

/// What herd started the session's agent with in its pane now: whether its argv has
/// `--settings`, and the `GH_TOKEN` of the pane's environment.
async fn confined(r: &Rig, sid: &str) -> (bool, Option<String>) {
    let pane = r.session(sid).await.pane_id.expect("a pane");
    let starts: Vec<_> = r
        .requests("agent.start")
        .into_iter()
        .filter(|q| q.params["pane_id"] == pane.as_str())
        .collect();
    assert_eq!(starts.len(), 1, "one agent.start in {pane}");
    let args: Vec<String> = serde_json::from_value(starts[0].params["args"].clone()).unwrap();
    // The newest pane request whose environment names the session.
    let env = r
        .fake
        .requests()
        .into_iter()
        .rev()
        .filter(|q| ["workspace.create", "tab.create", "pane.split"].contains(&q.method.as_str()))
        .map(|q| q.params["env"].clone())
        .find(|env| env["HERD_SESSION"] == sid)
        .expect("a pane for the session");
    (
        args.iter().any(|a| a == "--settings"),
        env["GH_TOKEN"].as_str().map(str::to_string),
    )
}

/// The lane as `policy.show` gives it.
async fn lane(r: &mut Rig) -> Value {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"][0].clone()
}

/// The profile changes that wait for the owner.
async fn pending(r: &mut Rig) -> Vec<Value> {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a66_a_lane_with_its_sandbox_off_starts_without_it_and_the_key_waits_only_one_way() {
    let mut r = rig(&LANE.replace("max_hours = 8\n", OFF)).await;
    assert_eq!(lane(&mut r).await["sandbox"], false);
    set_light(&mut r, "dark").await;

    // Dark, with the sandbox off: no settings, no token, no sandbox step.
    let c = start_3b(&mut r).await;
    let sid = c.session_id.clone().unwrap();
    assert_eq!(sandbox_step(&c), None);
    assert_eq!(confined(&r, &sid).await, (false, None));
    assert!(!r.home.home.sandbox_file(&sid).exists());

    // The owner takes the line out: that tightens, so it applies with no approval.
    edit_policy(&r, OFF, "max_hours = 8\n");
    r.until("the sandbox back on", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let shown = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            shown["result"]["lanes"][0].get("sandbox").is_none()
        }
    })
    .await;
    assert_eq!(pending(&mut r).await, Vec::<Value>::new());
    // The next start of the session runs in its sandbox.
    let c = restart(&mut r, "c_a66_restart_000001", &sid).await;
    assert_eq!(
        sandbox_step(&c),
        Some(json!({"lane": "tasks", "light": "dark"}))
    );
    assert_eq!(confined(&r, &sid).await, (true, Some(TOKEN.to_string())));

    // Putting it back loosens: it waits for the owner, and the board's card says what it
    // lets through. Until then the approved lane still confines.
    edit_policy(&r, "max_hours = 8\n", OFF);
    r.until("the loosening waits for the owner", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let shown = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            shown["result"]["pending"]
                .as_array()
                .is_some_and(|p| p.iter().any(|p| p["file"] == "policy.toml"))
        }
    })
    .await;
    assert!(lane(&mut r).await.get("sandbox").is_none());
    let ack = pending(&mut r).await[0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let diff = r.rpc("ack.diff", json!({"id": ack})).await;
    assert!(
        diff["result"]["files"][0]["summary"].to_string().contains(
            "starts the sessions of lane tasks without their sandbox while it is dim or dark: \
             no sandbox settings, no token of their own"
        ),
        "{diff}"
    );
    r.ack_all().await;
    assert_eq!(lane(&mut r).await["sandbox"], false);

    // The session started in its sandbox, so it keeps it on its next restart.
    let c = restart(&mut r, "c_a66_restart_000002", &sid).await;
    assert_eq!(
        sandbox_step(&c),
        Some(json!({"lane": "tasks", "light": "dark", "kept": true}))
    );
    assert_eq!(confined(&r, &sid).await, (true, Some(TOKEN.to_string())));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a66_a_session_started_in_its_sandbox_restarts_in_it_until_the_owner_takes_it_over() {
    let mut r = rig(LANE).await;
    set_light(&mut r, "dim").await;
    let c = start_3b(&mut r).await;
    let sid = c.session_id.clone().unwrap();
    assert_eq!(
        sandbox_step(&c),
        Some(json!({"lane": "tasks", "light": "dim"}))
    );
    assert_eq!(confined(&r, &sid).await, (true, Some(TOKEN.to_string())));

    // The owner forces the item Lit, and restarts its worker: it starts in its sandbox again.
    owner(
        &mut r,
        "c_a66_force_00000001",
        "lit.force",
        json!({"item": "demo/3b", "reason": "hands on"}),
    )
    .await;
    let c = restart(&mut r, "c_a66_restart_000011", &sid).await;
    assert_eq!(
        sandbox_step(&c),
        Some(json!({"lane": "tasks", "light": "dim", "kept": true}))
    );
    assert_eq!(confined(&r, &sid).await, (true, Some(TOKEN.to_string())));

    // The owner takes it over and hands it back: the next start follows the lane, which the
    // item is out of while it is forced Lit.
    owner(
        &mut r,
        "c_a66_takeover_00001",
        "session.take_over",
        json!({"session": sid, "reason": "a look by hand"}),
    )
    .await;
    owner(
        &mut r,
        "c_a66_handback_00001",
        "session.hand_back",
        json!({"session": sid}),
    )
    .await;
    let c = restart(&mut r, "c_a66_restart_000012", &sid).await;
    assert_eq!(sandbox_step(&c), None);
    assert_eq!(confined(&r, &sid).await, (false, None));
    r.shutdown().await;
}

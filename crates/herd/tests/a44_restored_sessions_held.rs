//! Restored sessions wait in dim lanes (profile.md section 5, "Sandbox"): after its restart
//! herdr brings an agent back with none of herd's flags, so no sandbox. herd holds a session
//! that started in a sandbox, or whose lane is dim or dark now: it types nothing into it, and
//! files `session.restart` at the level the lane allows. That restart closes the pane without
//! typing and starts the session again in its sandbox, and the hold ends there. A lit session
//! without a sandbox gets the notice only, as before. On the fake herdr with herdd in process;
//! `srt` and `codex` are scripts that record how they ran.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_profile::harness::{canonical, Manifests, Vars};
use herd_protocol::{format_ms, CommandKind, PermMode, Role, SessionState};
use herd_store::model::{Command, CommandFilter};
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;

/// What the token program prints. Not a real token.
const TOKEN: &str = "ghs_a44NotARealTokenOnlyForThisTest0001";

/// One lane for task items (`demo/3b`, `demo/3c`). Dim lets a restart run at once; dark gives
/// it nothing, so it stays at the file's `suggest`.
const LANES: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dim = { "nudge.continue" = "click", "session.restart" = "auto" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// The calls that type into a pane.
const TYPING: [&str; 4] = [
    "agent.prompt",
    "pane.send_text",
    "pane.send_keys",
    "pane.send_input",
];

/// The rebuilt 28 Nov Codex screens; the first is the idle one.
const BG: &str = include_str!("../../herd-composer/tests/fixtures/codex-0.154.0-bg.jsonl");

fn codex_idle() -> String {
    BG.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["state"] == "idle" && v["variant"] == "bg")
        .and_then(|v| v["visible_ansi"].as_str().map(str::to_string))
        .expect("the rebuilt idle screen")
}

/// A started rig for `harness` workers with `[sandbox] gh_token` from a program, the lane
/// above, and herdd's `PATH` led by a folder with the fake `codex` and `srt`. For Codex, a plan
/// `demo` with the task item `demo/3c`.
async fn rig(harness: &str) -> Rig {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    if harness == "codex" {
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
    } else {
        fake.on_agent_start(ready_plan());
        fake.on_agent_prompt(turn_plan());
    }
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
            .unset("profile.toml", "sandbox")
    })
    .await;
    let dir = r.home.home.profile_dir();
    let policy = dir.join("policy.toml");
    let text = std::fs::read_to_string(&policy).unwrap();
    std::fs::write(&policy, format!("{text}\n{LANES}")).unwrap();
    let program = programs(&r);
    let profile = dir.join("profile.toml");
    let text = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(
        &profile,
        format!("{text}\n[sandbox]\ngh_token = {{ argv = [\"{program}\"] }}\n"),
    )
    .unwrap();
    r.daemon_path = format!("{}:/usr/bin:/bin", path_str(&bin(&r)));
    pane_shell(&r);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    if harness == "codex" {
        for args in [
            &["register", "demo", "--create", "--title", "Demo"][..],
            &[
                "item", "add", "demo", "3c", "--title", "W", "--kind", "task",
            ],
        ] {
            let out = r.herd(None, None, args).await;
            assert_eq!(out.code, 0, "{args:?}: {out:?}");
        }
    }
    r
}

fn bin(r: &Rig) -> PathBuf {
    r.scratch.path().join("bin")
}

/// Where the fake programs record how they ran.
fn ran(r: &Rig) -> PathBuf {
    r.scratch.path().join("ran")
}

/// Writes the token program, the fake `codex` and the fake `srt`; returns the token
/// program's path.
fn programs(r: &Rig) -> String {
    let (bin, ran) = (bin(r), ran(r));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&ran).unwrap();
    let ran = path_str(&ran);
    let write = |name: &str, text: String| {
        let p = bin.join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        path_str(&p)
    };
    // The leader of the pane's foreground job writes its argv, one word a line.
    let leader = format!(
        "d='{ran}'\n: > \"$d/leader\"\nfor a in \"$0\" \"$@\"; do printf '%s\\n' \"$a\" >> \
         \"$d/leader\"; done\n"
    );
    write(
        "codex",
        format!("#!/bin/sh\n{leader}echo codex >> \"$d/which\"\n"),
    );
    write(
        "srt",
        format!("#!/bin/sh\n{leader}echo srt >> \"$d/which\"\n"),
    );
    write("token", format!("#!/bin/sh\nprintf '%s\\n' '{TOKEN}'\n"))
}

/// The fake's pane shell: runs the first program of the launch line's name on the pane's
/// `PATH`, with the pane's environment, and reports the argv the leader recorded. It runs
/// only the test's own scripts and herd's launcher, never a real harness.
fn pane_shell(r: &Rig) {
    let ran = ran(r);
    let roots = [
        canonical(r.scratch.path()).unwrap(),
        canonical(&r.home.home.root()).unwrap(),
    ];
    r.fake.with_model(move |m| {
        m.run_launches(move |kind, args, env| {
            let program = env
                .get("PATH")?
                .split(':')
                .map(|d| Path::new(d).join(kind))
                .find(|p| p.is_file())?;
            let real = canonical(&program).ok()?;
            if !roots.iter().any(|root| real.starts_with(root.as_str())) {
                return None;
            }
            let _ = std::fs::remove_file(ran.join("leader"));
            std::process::Command::new(&program)
                .args(args)
                .env_clear()
                .envs(env)
                .stdin(std::process::Stdio::null())
                .status()
                .ok()?;
            let text = std::fs::read_to_string(ran.join("leader")).ok()?;
            Some(text.lines().map(str::to_string).collect())
        })
    });
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// The owner sets the light of the lane on the board, for two hours.
async fn set_light(r: &mut Rig, light: &str) {
    let now = r.clock.advance(0);
    let until = format_ms(now + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": format!("c_a44_light_{light}_0001"), "kind": "lane.switch",
                   "params": {"lights": {"tasks": light}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
}

async fn ended(r: &Rig, id: &str) -> Command {
    r.wait_status(id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await
}

/// A Claude worker for `demo/3b`, started from the planner and approved; returns its session.
async fn claude_worker(r: &mut Rig) -> String {
    let (planner, pane) = r.planner().await;
    let id = r.spawn_3b(&planner, &pane).await;
    r.approve(&id).await;
    let c = ended(r, &id).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    c.session_id.unwrap()
}

/// A Codex worker for `demo/3c` from a local shell, approved; returns its session. herdr
/// gives the fake no thread id, so the test reports one as Codex's hook would.
async fn codex_worker(r: &mut Rig) -> String {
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
    let c = ended(r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.unwrap();
    let s = sid.clone();
    r.d()
        .store()
        .write(herd_store::model::Origin::herdd(), move |tx| {
            tx.report_harness_session(&s, "0199a44a-0000-7000-8000-00000000a044", Some("startup"))
                .map(drop)
        })
        .await
        .unwrap();
    sid
}

/// Waits until the session is live and resting.
async fn resting(r: &Rig, sid: &str) {
    r.until("the worker rests", Duration::from_secs(10), || async {
        let s = r.session(sid).await;
        s.state == SessionState::Live && s.status.is_resting()
    })
    .await;
}

/// How many times herd typed into any pane so far.
fn typed(r: &Rig) -> usize {
    TYPING.iter().map(|m| r.requests(m).len()).sum()
}

/// herdr restarts and brings the session's agent back in its pane, as its resume does: the
/// same name and kind, a new terminal. Returns the pane.
async fn restore(r: &mut Rig, sid: &str, kind: &str) -> String {
    let s = r.session(sid).await;
    let (pane, name) = (s.pane_id.unwrap(), s.name.unwrap());
    let connected = count(r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("herdr back", Duration::from_secs(10), || async {
        count(r, "herdr.connected").await > connected
    })
    .await;
    assert!(r
        .fake
        .with_model(|m| m.add_agent(&pane, Some(&name), kind, AgentStatus::Idle)));
    r.until("bound again, restored", Duration::from_secs(10), || async {
        r.events().await.iter().any(|e| {
            e.kind == "session.bound"
                && e.session_id.as_deref() == Some(sid)
                && e.payload.to_value()["restored"] == true
        })
    })
    .await;
    pane
}

/// The payloads of the session's events of `kind`.
async fn payloads(r: &Rig, sid: &str, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == kind && e.session_id.as_deref() == Some(sid))
        .map(|e| e.payload.to_value())
        .collect()
}

/// Waits for herd's own hold of the session and returns its `session.taken_over`.
async fn herds_hold(r: &Rig, sid: &str) -> Value {
    r.until("herd holds it", Duration::from_secs(10), || async {
        payloads(r, sid, "session.taken_over")
            .await
            .iter()
            .any(|p| p["by"]["kind"] == "herdd")
    })
    .await;
    let held = payloads(r, sid, "session.taken_over").await;
    assert_eq!(held.len(), 1, "{held:?}");
    held[0].clone()
}

async fn restarts(r: &Rig, sid: &str) -> Vec<Command> {
    let s = sid.to_string();
    r.d()
        .store()
        .read(move |v| v.commands(&CommandFilter::of_session(s, CommandKind::SessionRestart)))
        .await
        .unwrap()
}

/// Waits for the one `session.restart` herd files for the session.
async fn herds_restart(r: &Rig, sid: &str) -> Command {
    r.until(
        "herd files the restart",
        Duration::from_secs(10),
        || async { !restarts(r, sid).await.is_empty() },
    )
    .await;
    let all = restarts(r, sid).await;
    assert_eq!(all.len(), 1, "{all:#?}");
    assert_eq!(all[0].actor_kind, "herdd");
    all[0].clone()
}

/// The session's guard as the board reads it.
async fn guard_of(r: &mut Rig, sid: &str) -> Value {
    let v = r.rpc("sessions.list", json!({})).await;
    v["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == sid)
        .map(|s| s["guard"].clone())
        .unwrap_or(Value::Null)
}

/// The `agent.start` arguments herd sent for the pane of `sid`.
async fn start_args_of(r: &Rig, sid: &str) -> Vec<String> {
    let pane = r.session(sid).await.pane_id.expect("a pane");
    let starts: Vec<_> = r
        .requests("agent.start")
        .into_iter()
        .filter(|q| q.params["pane_id"] == pane.as_str())
        .collect();
    assert_eq!(starts.len(), 1, "one agent.start in {pane}");
    serde_json::from_value(starts[0].params["args"].clone()).unwrap()
}

/// The environment of the newest pane herd asked herdr for, for the session.
fn newest_pane_env(r: &Rig, sid: &str) -> Value {
    r.fake
        .requests()
        .into_iter()
        .rev()
        .filter(|q| ["workspace.create", "tab.create", "pane.split"].contains(&q.method.as_str()))
        .map(|q| q.params["env"].clone())
        .find(|env| env["HERD_SESSION"] == sid)
        .expect("a pane for the session")
}

fn steps(c: &Command) -> Vec<Value> {
    c.result.clone().unwrap().to_value()["steps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The restart ran at once: the lane's dim light raised it to `auto`, and herd's hold let it
/// through.
fn ran_at_auto_through_the_hold(c: &Command) {
    assert_eq!(c.level.as_deref(), Some("auto"), "{c:?}");
    let trace = c.trace.clone().unwrap().to_value();
    let layers = trace.as_array().cloned().unwrap_or_default();
    assert!(
        layers.iter().any(|l| l["layer"] == "lane"
            && l["lane"] == "tasks"
            && l["light"] == "dim"
            && l["level"] == "auto"),
        "{trace}"
    );
    assert!(
        layers
            .iter()
            .any(|l| l["layer"] == "guard" && l["by"] == "herdd" && l["passes"] == true),
        "{trace}"
    );
}

/// The hold ended with the restart, and the session is herd's own again.
async fn hold_ended(r: &mut Rig, sid: &str, pane: &str) {
    let back = payloads(r, sid, "session.handed_back").await;
    assert_eq!(back.len(), 1, "{back:?}");
    assert_eq!(back[0]["held_by"]["kind"], "herdd");
    assert_ne!(guard_of(r, sid).await["mode"], "held");
    let s = r.session(sid).await;
    assert_eq!(s.state, SessionState::Live);
    assert_ne!(s.pane_id.as_deref(), Some(pane), "a new pane");
    let bound = payloads(r, sid, "session.bound").await;
    assert!(bound.last().unwrap().get("restored").is_none(), "{bound:?}");
    // Nothing more: herd holds the new agent never, and files no second restart.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(payloads(r, sid, "session.taken_over").await.len(), 1);
    assert_eq!(restarts(r, sid).await.len(), 1);
}

const HELD_WHY: &str = "herdr restored it without herd's flags, outside the sandbox it started \
                        in; herd types nothing into it until session.restart starts it again";

/// A dim-lane Claude session herdr restores: herd holds it, types nothing into it, and its
/// restart (at `auto`, as the dim light allows) closes the pane without the exit line and
/// starts Claude again with `--settings` and its conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a44_a_dim_lane_claude_session_herdr_restores_waits_for_its_restart() {
    let mut r = rig("claude").await;
    set_light(&mut r, "dim").await;
    let sid = claude_worker(&mut r).await;
    resting(&r, &sid).await;
    let before = typed(&r);
    let pane = restore(&mut r, &sid, "claude").await;
    let terminal = r.session(&sid).await.terminal_id.unwrap();

    // herd holds it: the notice of a restore as before, and a hold by herd for this agent.
    let hold = herds_hold(&r, &sid).await;
    assert_eq!(hold["terminal"], terminal.as_str(), "{hold}");
    assert_eq!(hold["reason"], HELD_WHY);
    assert!(payloads(&r, &sid, "notice.raised")
        .await
        .iter()
        .any(|p| p["kind"] == "restored"));

    // herd files the restart, and it runs at once.
    let c = herds_restart(&r, &sid).await;
    ran_at_auto_through_the_hold(&c);
    let c = ended(&r, &c.id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");

    // The restored pane was closed, and nothing was ever typed into it: no exit line.
    assert!(
        r.requests("pane.close")
            .iter()
            .any(|q| q.params["pane_id"] == pane.as_str()),
        "the restored pane is closed"
    );
    assert_eq!(typed(&r), before, "nothing typed since the restore");

    // Claude again, in its sandbox, in the mode it started in, resuming its conversation.
    let home = r.home.home.clone();
    let file = canonical(&home.sandbox_file(&sid)).unwrap();
    let s = r.session(&sid).await;
    let vars = Vars {
        name: s.name.clone(),
        herd_session: Some(sid.clone()),
        harness_session: s.harness_session_id.clone(),
        contract_file: Some(canonical(&home.contract_file(&sid)).unwrap()),
        integration_dir: Some(canonical(&home.integration_dir("claude")).unwrap()),
        herd_home: Some(canonical(&home.root()).unwrap()),
        cwd: Some(canonical(&r.scratch.path().join("repos")).unwrap()),
        sandbox_file: Some(file.clone()),
        ..Vars::default()
    };
    let m = Manifests::builtin().get("claude").unwrap().clone();
    let want = m
        .resume_args(Role::Worker, PermMode::Reviewed, &vars)
        .unwrap();
    let got = start_args_of(&r, &sid).await;
    assert_eq!(got, want);
    assert!(got.contains(&"--settings".to_string()), "{got:?}");
    assert_eq!(s.perm.as_deref(), Some("reviewed"));
    assert_eq!(newest_pane_env(&r, &sid)["GH_TOKEN"], TOKEN);
    assert!(
        steps(&c).contains(&json!({"sandbox": {"lane": "tasks", "light": "dim"}})),
        "{:?}",
        steps(&c)
    );
    hold_ended(&mut r, &sid, &pane).await;
    assert_eq!(typed(&r), before, "nothing typed after the restart either");
}

/// A dim-lane Codex session herdr restores: the same, and its restart runs Codex again
/// through herd's launcher inside srt, resuming its thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a44_a_dim_lane_codex_session_herdr_restores_waits_for_its_restart() {
    let mut r = rig("codex").await;
    set_light(&mut r, "dim").await;
    let sid = codex_worker(&mut r).await;
    resting(&r, &sid).await;
    let before = typed(&r);
    let pane = restore(&mut r, &sid, "codex").await;
    let terminal = r.session(&sid).await.terminal_id.unwrap();

    let hold = herds_hold(&r, &sid).await;
    assert_eq!(hold["terminal"], terminal.as_str(), "{hold}");
    assert_eq!(hold["reason"], HELD_WHY);
    assert_eq!(guard_of(&mut r, &sid).await["mode"], "held");

    let c = herds_restart(&r, &sid).await;
    ran_at_auto_through_the_hold(&c);
    let c = ended(&r, &c.id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert!(
        r.requests("pane.close")
            .iter()
            .any(|q| q.params["pane_id"] == pane.as_str()),
        "the restored pane is closed"
    );
    assert_eq!(
        typed(&r),
        before,
        "nothing typed since the restore: no /quit"
    );

    // herdr got a lit start's arguments with `resume`; the pane's shell found herd's
    // launcher, which ran srt with the session's settings, and srt runs that Codex.
    let m = Manifests::builtin().get("codex").unwrap().clone();
    let vars = Vars {
        model: Some("gpt-5.6-luna".into()),
        cwd: Some(canonical(&r.scratch.path().join("repos")).unwrap()),
        harness_session: Some("0199a44a-0000-7000-8000-00000000a044".into()),
        ..Vars::default()
    };
    let args = m
        .resume_args(Role::Worker, PermMode::Unattended, &vars)
        .unwrap();
    assert_eq!(start_args_of(&r, &sid).await, args);
    let home = r.home.home.clone();
    let file = canonical(&home.sandbox_file(&sid)).unwrap();
    let mut want = vec![
        path_str(&bin(&r).join("srt")),
        "--settings".into(),
        file,
        "--control-fd".into(),
        "3".into(),
        "--".into(),
        path_str(&bin(&r).join("codex")),
    ];
    want.extend(args);
    let recorded: Vec<String> = read(&ran(&r).join("leader"))
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(recorded, want);
    assert_eq!(
        read(&ran(&r).join("which")),
        "srt\nsrt\n",
        "both starts ran in srt"
    );
    let env = newest_pane_env(&r, &sid);
    assert_eq!(
        env["HERD_SANDBOX_BIN"],
        canonical(&home.sandbox_bin(&sid)).unwrap().as_str()
    );
    assert_eq!(r.session(&sid).await.perm.as_deref(), Some("unattended"));
    assert!(
        steps(&c).contains(&json!({"sandbox": {"lane": "tasks", "light": "dim"}})),
        "{:?}",
        steps(&c)
    );
    hold_ended(&mut r, &sid, &pane).await;
}

/// A lit session that started without a sandbox: the notice only, as before. herd holds
/// nothing and files no restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a44_a_lit_session_herdr_restores_gets_the_notice_only() {
    let mut r = rig("claude").await;
    let sid = claude_worker(&mut r).await;
    resting(&r, &sid).await;
    let pane = restore(&mut r, &sid, "claude").await;
    r.until("the notice", Duration::from_secs(5), || async {
        payloads(&r, &sid, "notice.raised")
            .await
            .iter()
            .any(|p| p["kind"] == "restored")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(payloads(&r, &sid, "session.taken_over").await.is_empty());
    assert!(restarts(&r, &sid).await.is_empty());
    assert_eq!(guard_of(&mut r, &sid).await, Value::Null);
    assert!(!r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == pane.as_str()));
    assert_eq!(
        r.session(&sid).await.pane_id.as_deref(),
        Some(pane.as_str())
    );
}

/// A dark lane that gives `session.restart` nothing: herd's restart waits as a card at the
/// file's `suggest`. The owner hands the session back instead: herd leaves that agent running
/// as it is, and does not hold it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a44_without_a_grant_the_restart_is_a_card_and_a_hand_back_sticks() {
    let mut r = rig("claude").await;
    set_light(&mut r, "dark").await;
    let sid = claude_worker(&mut r).await;
    resting(&r, &sid).await;
    let pane = restore(&mut r, &sid, "claude").await;
    herds_hold(&r, &sid).await;
    let c = herds_restart(&r, &sid).await;
    assert_eq!(c.status.as_str(), "suggested", "{c:?}");
    assert_eq!(c.level.as_deref(), Some("suggest"));
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a44_hand_back_0001", "kind": "session.hand_back",
                   "params": {"session": sid}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_ne!(guard_of(&mut r, &sid).await["mode"], "held");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(payloads(&r, &sid, "session.taken_over").await.len(), 1);
    assert_eq!(restarts(&r, &sid).await.len(), 1, "no second restart");
    assert!(!r
        .requests("pane.close")
        .iter()
        .any(|q| q.params["pane_id"] == pane.as_str()));
    assert_eq!(r.session(&sid).await.state, SessionState::Live);
}

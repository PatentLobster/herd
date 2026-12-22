//! A Claude start in a dim or dark lane (profile.md section 5, "Sandbox"): herd starts Claude
//! Code inside its own sandbox, with settings rendered for that one start and a GitHub token of
//! its own in the pane's environment. A lit start is as it always was, and a start herd can't
//! confine fails before any pane. On the fake herdr with herdd in process.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_profile::harness::{canonical, Manifests, Vars};
use herd_protocol::{format_ms, PermMode, Role, SessionState};
use herdr_client::fake::FakeHerdr;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;

/// What the token program prints. Not a real token.
const TOKEN: &str = "ghs_a28NotARealTokenOnlyForThisTest0001";

/// One lane for task items; `demo/3b` is one.
const LANES: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// Where the session's token comes from in a test profile.
enum Source {
    /// A program outside the roots and `HERD_HOME` that prints [`TOKEN`] and leaves a mark.
    Program,
    /// A variable herdd's environment doesn't have.
    MissingEnv,
    /// No `[sandbox]` table.
    Nothing,
}

/// A started rig with the example profile, the lane above, `session.start` at `click`, and
/// `[sandbox] gh_token` from `source`.
async fn rig(source: Source) -> Rig {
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
    std::fs::write(&policy, format!("{text}\n{LANES}")).unwrap();
    let table = match source {
        Source::Program => {
            let program = token_program(&r);
            Some(format!("{{ argv = [\"{program}\"] }}"))
        }
        Source::MissingEnv => Some("{ env = \"HERD_A28_NO_SUCH_TOKEN\" }".to_string()),
        Source::Nothing => None,
    };
    if let Some(table) = table {
        let profile = dir.join("profile.toml");
        let text = std::fs::read_to_string(&profile).unwrap();
        std::fs::write(&profile, format!("{text}\n[sandbox]\ngh_token = {table}\n")).unwrap();
    }
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// The owner's keychain stand-in: prints the token and leaves a mark that it ran.
fn token_program(r: &Rig) -> String {
    let bin = r.scratch.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("token");
    let mark = path_str(&marker(r));
    std::fs::write(
        &p,
        format!("#!/bin/sh\necho ran >> '{mark}'\nprintf '%s\\n' '{TOKEN}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
    path_str(&p)
}

fn marker(r: &Rig) -> PathBuf {
    r.scratch.path().join("token-program-ran")
}

/// The owner sets the light of the lane on the board, for two hours.
async fn set_light(r: &mut Rig, light: &str) {
    let now = r.clock.advance(0);
    let until = format_ms(now + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": format!("c_a28_light_{light}_0001"), "kind": "lane.switch",
                   "params": {"lights": {"tasks": light}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
}

/// The planner, then `demo/3b` spawned and approved; returns the ended start command.
async fn start_3b(r: &mut Rig) -> herd_store::model::Command {
    let (planner, pane) = r.planner().await;
    let id = r.spawn_3b(&planner, &pane).await;
    r.approve(&id).await;
    r.wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await
}

/// The pane request (`workspace.create`, `tab.create` or `pane.split`) whose environment names
/// the session.
fn pane_env(r: &Rig, sid: &str) -> Value {
    let found: Vec<Value> = ["workspace.create", "tab.create", "pane.split"]
        .iter()
        .flat_map(|m| r.requests(m))
        .map(|q| q.params["env"].clone())
        .filter(|env| env["HERD_SESSION"] == sid)
        .collect();
    assert_eq!(found.len(), 1, "one pane for {sid}: {found:?}");
    found[0].clone()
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

/// The vars a worker start in `worker_cwd` renders its argv from (as a4 builds them).
async fn worker_vars(r: &Rig, sid: &str, sandbox_file: Option<String>) -> Vars {
    let home = r.home.home.clone();
    let s = r.session(sid).await;
    Vars {
        name: s.name.clone(),
        herd_session: Some(sid.to_string()),
        harness_session: s.harness_session_id.clone(),
        contract_file: Some(canonical(&home.contract_file(sid)).unwrap()),
        integration_dir: Some(canonical(&home.integration_dir("claude")).unwrap()),
        herd_home: Some(canonical(&home.root()).unwrap()),
        cwd: Some(canonical(&r.scratch.path().join("repos")).unwrap()),
        sandbox_file,
        ..Vars::default()
    }
}

fn steps(c: &herd_store::model::Command) -> Vec<Value> {
    c.result.clone().unwrap().to_value()["steps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Every file under `dir`, but `skip`.
fn files_under(dir: &Path, skip: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p == skip {
            continue;
        }
        let ft = entry.file_type().unwrap();
        if ft.is_dir() {
            files_under(&p, skip, out);
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

/// The token is in no file under `HERD_HOME` (the database, its journal, the logs, the
/// rendered files) or the scratch folder, but the program that prints it.
fn assert_token_in_no_file(r: &Rig) {
    let program = r.scratch.path().join("bin").join("token");
    let mut files = Vec::new();
    files_under(&r.home.home.root(), &program, &mut files);
    files_under(r.scratch.path(), &program, &mut files);
    assert!(files.len() > 5, "{files:?}");
    for f in files {
        let bytes = std::fs::read(&f).unwrap_or_default();
        assert!(
            !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
            "the token is in {}",
            f.display()
        );
    }
}

/// A start in a dim or dark lane: `--settings` with a file that switches the sandbox on,
/// allows herd's socket, denies the credential folders and lists the allowed hosts; the token
/// in the pane's environment and nowhere else.
async fn sandboxed(light: &str) {
    let mut r = rig(Source::Program).await;
    set_light(&mut r, light).await;
    let c = start_3b(&mut r).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let home = r.home.home.clone();

    // The planner has no item, so it starts as always, also while the lane is down.
    let starts = r.requests("agent.start");
    assert_eq!(starts.len(), 2, "planner and worker");
    let planner: Vec<String> = serde_json::from_value(starts[0].params["args"].clone()).unwrap();
    assert!(!planner.contains(&"--settings".to_string()), "{planner:?}");

    // The worker's argv is the manifest's with `sandbox_args` after the model arguments.
    let file = canonical(&home.sandbox_file(&sid)).unwrap();
    assert!(
        file.ends_with(&format!("state/sandbox/{sid}.json")),
        "{file}"
    );
    let m = Manifests::builtin().get("claude").unwrap().clone();
    let want = m
        .start_args(
            Role::Worker,
            PermMode::Reviewed,
            &worker_vars(&r, &sid, Some(file.clone())).await,
        )
        .unwrap();
    let got = start_args_of(&r, &sid).await;
    assert_eq!(got, want);
    let at = got
        .iter()
        .position(|a| a == "--settings")
        .expect("--settings");
    assert_eq!(got[at + 1], file);

    // The settings, mode 0600.
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    let v: Value = serde_json::from_str(&text).expect("JSON");
    let sb = &v["sandbox"];
    assert_eq!(sb["enabled"], true, "{v}");
    assert_eq!(sb["failIfUnavailable"], true);
    assert_eq!(sb["allowUnsandboxedCommands"], false);
    let socket = canonical(&home.socket()).unwrap();
    assert_eq!(sb["network"]["allowUnixSockets"], json!([socket]));
    assert_eq!(sb["network"]["strictAllowlist"], true);
    let hosts = sb["network"]["allowedDomains"].as_array().unwrap();
    for host in [
        "github.com",
        "api.github.com",
        "registry.npmjs.org",
        "api.anthropic.com",
    ] {
        assert!(hosts.contains(&json!(host)), "{host}: {hosts:?}");
    }
    let denied: Vec<&str> = sb["credentials"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["mode"] == "deny")
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    for dir in ["~/.aws", "~/.kube", "~/.ssh", "~/.config/gh"] {
        assert!(denied.contains(&dir), "{dir}: {denied:?}");
    }
    let reads = v["permissions"]["deny"].as_array().unwrap();
    assert!(reads.contains(&json!("Read(~/.aws/**)")), "{reads:?}");
    let writes = sb["filesystem"]["allowWrite"].as_array().unwrap();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(writes[1], json!(canonical(&home.spool_dir()).unwrap()));
    assert!(writes[0].as_str().unwrap().starts_with('/'), "{writes:?}");
    for var in [
        "{cwd}",
        "{herd_home}",
        "{socket}",
        "{spool_dir}",
        "{git_common_dir}",
    ] {
        assert!(!text.contains(var), "{var} left in {text}");
    }
    assert!(!text.contains(TOKEN));

    // The token reaches the pane's environment, as GH_TOKEN, and nothing else.
    assert!(marker(&r).exists(), "the token program ran");
    let env = pane_env(&r, &sid);
    assert_eq!(env["GH_TOKEN"], TOKEN);
    assert_eq!(env["HERD_SESSION"], sid.as_str());
    let steps = steps(&c);
    assert!(
        steps.contains(&json!({"sandbox": {"lane": "tasks", "light": light}})),
        "{steps:?}"
    );
    let cmd = format!("{:?} {:?}", c.result, c.rendered);
    assert!(!cmd.contains(TOKEN));
    for e in r.events().await {
        assert!(
            !e.payload.as_str().contains(TOKEN),
            "{}: {:?}",
            e.kind,
            e.payload
        );
    }
    let out = r.herd(None, None, &["--json", "status"]).await;
    assert!(!out.stdout.contains(TOKEN) && !out.stderr.contains(TOKEN));
    assert_token_in_no_file(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a28_a_dim_lane_starts_claude_in_its_sandbox_with_its_own_token() {
    sandboxed("dim").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a28_a_dark_lane_starts_claude_in_its_sandbox_with_its_own_token() {
    sandboxed("dark").await;
}

/// A lit lane changes nothing: the argv is the manifest's without `sandbox_args`, the pane
/// gets no token, herd writes no settings and never runs the token program.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a28_a_lit_start_passes_no_settings_and_its_command_is_unchanged() {
    let mut r = rig(Source::Program).await;
    let c = start_3b(&mut r).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let m = Manifests::builtin().get("claude").unwrap().clone();
    let want = m
        .start_args(
            Role::Worker,
            PermMode::Reviewed,
            &worker_vars(&r, &sid, None).await,
        )
        .unwrap();
    let got = start_args_of(&r, &sid).await;
    assert_eq!(got, want);
    assert!(!got.iter().any(|a| a == "--settings"), "{got:?}");
    let env = pane_env(&r, &sid);
    assert!(env.get("GH_TOKEN").is_none(), "{env}");
    assert!(!marker(&r).exists(), "a lit start never reads the token");
    assert!(!r.home.home.sandbox_dir().exists());
    assert!(
        !steps(&c).iter().any(|s| s.get("sandbox").is_some()),
        "{:?}",
        steps(&c)
    );
}

/// A start herd can't confine fails before any pane, with reason `sandbox` and a notice that
/// says what is missing.
async fn fails_closed(source: Source, why: &str) {
    let mut r = rig(source).await;
    set_light(&mut r, "dark").await;
    let (planner, pane) = r.planner().await;
    let id = r.spawn_3b(&planner, &pane).await;
    let panes = |r: &Rig| {
        ["workspace.create", "tab.create", "pane.split"]
            .iter()
            .map(|m| r.requests(m).len())
            .sum::<usize>()
    };
    let before = (panes(&r), r.requests("agent.start").len());
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("sandbox"));
    assert_eq!(
        (panes(&r), r.requests("agent.start").len()),
        before,
        "no pane and no agent"
    );
    let sid = c.session_id.clone().unwrap();
    assert!(!r.home.home.sandbox_file(&sid).exists());
    let notices: Vec<String> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| {
            e.payload.to_value()["text"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let want = format!(
        "session {sid}: not started: lane tasks is dark, and herd starts claude there only in \
         its sandbox: {why}"
    );
    assert!(notices.contains(&want), "{want}\n{notices:#?}");
    assert_eq!(r.session(&sid).await.state, SessionState::Exited);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a28_no_token_source_fails_the_start_before_any_pane() {
    fails_closed(Source::Nothing, "profile.toml names no [sandbox] gh_token").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a28_a_token_source_that_gives_nothing_fails_the_start_before_any_pane() {
    fails_closed(
        Source::MissingEnv,
        "herdd's environment has no HERD_A28_NO_SUCH_TOKEN, the gh_token source",
    )
    .await;
}

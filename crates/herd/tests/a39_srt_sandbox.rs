//! A Codex start in a dim or dark lane (profile.md section 5, "Sandbox"): herd starts Codex
//! inside srt, through a launcher it puts first on the pane's `PATH`, with settings rendered
//! for that one start, a control pipe on fd 3 that narrower network lists reach while the
//! session runs, and a GitHub token only in the pane's environment. A lit start is as it
//! always was, Claude keeps its own sandbox, and a start herd can't confine fails closed. On
//! the fake herdr with herdd in process; `srt` and `codex` are scripts that record how they
//! ran, and the fake's pane "shell" runs whatever the pane's `PATH` finds.

mod common;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_profile::harness::{canonical, Manifests, Vars};
use herd_protocol::{format_ms, PermMode, Role, SessionState};
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;

/// What the token program prints. Not a real token.
const TOKEN: &str = "ghs_a39NotARealTokenOnlyForThisTest0001";

/// One lane for task items; `demo/3b` and `demo/3c` are.
const LANES: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// The rebuilt 28 Nov Codex screens; the first is the idle one.
const BG: &str = include_str!("../../herd-composer/tests/fixtures/codex-0.154.0-bg.jsonl");

fn codex_idle() -> String {
    BG.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["state"] == "idle" && v["variant"] == "bg")
        .and_then(|v| v["visible_ansi"].as_str().map(str::to_string))
        .expect("the rebuilt idle screen")
}

/// What the pane's shell runs for herdr's launch line.
#[derive(Clone, Copy, PartialEq)]
enum Shell {
    /// The first program of that name on the pane's `PATH`, as a shell does.
    FollowsPath,
    /// The same, skipping `$HERD_SANDBOX_BIN`: a start-up file that put its own folders in
    /// front again.
    SkipsLauncher,
}

/// A started rig for `harness` workers with `[sandbox] gh_token` from a program, the lane
/// above, and herdd's `PATH` led by a folder with the fake `codex` and, with `srt`, the fake
/// `srt`. For Codex, a plan `demo` with the task item `demo/3c`.
async fn rig(harness: &str, srt: bool, shell: Shell) -> Rig {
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
    let program = programs(&r, srt);
    let profile = dir.join("profile.toml");
    let text = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(
        &profile,
        format!("{text}\n[sandbox]\ngh_token = {{ argv = [\"{program}\"] }}\n"),
    )
    .unwrap();
    r.daemon_path = format!("{}:/usr/bin:/bin", path_str(&bin(&r)));
    pane_shell(&r, shell);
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

/// Writes the token program, the fake `codex` and (with `srt`) the fake `srt`; returns the
/// token program's path.
fn programs(r: &Rig, srt: bool) -> String {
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
    if srt {
        // srt as this test sees it: what it was given, then it ends without running Codex.
        write(
            "srt",
            format!(
                "#!/bin/sh\n{leader}echo srt >> \"$d/which\"\n\
                 if [ \"$1\" = --settings ]; then cp \"$2\" \"$d/settings.json\"; fi\n\
                 if [ -n \"$GH_TOKEN\" ]; then echo set > \"$d/gh_token\"; fi\n\
                 if {{ true >&3; }} 2>/dev/null; then echo open > \"$d/fd3\"; fi\n"
            ),
        );
    }
    let mark = path_str(&r.scratch.path().join("token-program-ran"));
    write(
        "token",
        format!("#!/bin/sh\necho ran >> '{mark}'\nprintf '%s\\n' '{TOKEN}'\n"),
    )
}

/// The fake's pane shell: runs what `shell` finds for the launch line with the pane's
/// environment, and reports the argv the leader recorded. It runs only the test's own
/// scripts and herd's launcher, never a real harness.
fn pane_shell(r: &Rig, shell: Shell) {
    let ran = ran(r);
    let roots = [
        canonical(r.scratch.path()).unwrap(),
        canonical(&r.home.home.root()).unwrap(),
    ];
    r.fake.with_model(move |m| {
        m.run_launches(move |kind, args, env| {
            let skip = match shell {
                Shell::FollowsPath => None,
                Shell::SkipsLauncher => env.get("HERD_SANDBOX_BIN").cloned(),
            };
            let program = env
                .get("PATH")?
                .split(':')
                .filter(|d| skip.as_deref() != Some(*d))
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

/// The owner sets the light of the lane on the board, for two hours.
async fn set_light(r: &mut Rig, light: &str) {
    let now = r.clock.advance(0);
    let until = format_ms(now + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": format!("c_a39_light_{light}_0001"), "kind": "lane.switch",
                   "params": {"lights": {"tasks": light}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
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

/// The arguments a Codex worker start passes, lit or not.
fn codex_args(r: &Rig) -> Vec<String> {
    let m = Manifests::builtin().get("codex").unwrap().clone();
    let vars = Vars {
        model: Some("gpt-5.6-luna".into()),
        cwd: Some(canonical(&r.scratch.path().join("repos")).unwrap()),
        ..Vars::default()
    };
    m.start_args(Role::Worker, PermMode::Unattended, &vars)
        .unwrap()
}

/// The pane request whose environment names the session.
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

/// herdd's own `PATH` on a pane: the herd binary's folder, then the rig's.
fn herd_path(r: &Rig) -> String {
    format!(
        "{}:{}",
        path_str(herd_bin().parent().unwrap()),
        r.daemon_path
    )
}

fn steps(c: &herd_store::model::Command) -> Vec<Value> {
    c.result.clone().unwrap().to_value()["steps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn notices(r: &Rig) -> Vec<(String, String)> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| {
            let v = e.payload.to_value();
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            (s("kind"), s("text"))
        })
        .collect()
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

/// The token is in no file under `HERD_HOME` or the scratch folder, but the program that
/// prints it, nor in any event or `herd status`.
async fn assert_token_nowhere_but_the_pane(r: &Rig) {
    let program = bin(r).join("token");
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
    for e in r.events().await {
        assert!(!e.payload.as_str().contains(TOKEN), "{}", e.kind);
    }
    let out = r.herd(None, None, &["--json", "status"]).await;
    assert!(!out.stdout.contains(TOKEN) && !out.stderr.contains(TOKEN));
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// A dim lane: the pane's shell finds herd's launcher, which runs srt with the session's
/// settings and the control pipe on fd 3, and srt runs Codex with the arguments of a lit
/// start. The token is in the pane's environment and nowhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_a_dim_lane_starts_codex_inside_srt_with_its_own_token() {
    let mut r = rig("codex", true, Shell::FollowsPath).await;
    set_light(&mut r, "dim").await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let home = r.home.home.clone();

    // The launcher, named as herdr types it, in a folder of its own first on the pane's PATH.
    let launcher_dir = canonical(&home.sandbox_bin(&sid)).unwrap();
    let launcher = Path::new(&launcher_dir).join("codex");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(Path::new(&launcher_dir)), 0o700);
    assert_eq!(mode(&launcher), 0o700);
    let env = pane_env(&r, &sid);
    assert_eq!(
        env["PATH"],
        format!("{launcher_dir}:{}", herd_path(&r)).as_str()
    );
    assert_eq!(env["HERD_SANDBOX_BIN"], launcher_dir.as_str());
    assert_eq!(env["GH_TOKEN"], TOKEN);
    assert_eq!(env["NODE_USE_ENV_PROXY"], "1");
    let gh = env["GH_CONFIG_DIR"].as_str().unwrap();
    assert!(gh.ends_with("state/sandbox/gh"), "{gh}");
    assert!(!Path::new(gh).exists(), "a gh folder that isn't there");

    // herd asked herdr for Codex with a lit start's arguments; srt ran with the settings and
    // the pipe, and runs Codex with those arguments.
    let args = start_args_of(&r, &sid).await;
    assert_eq!(args, codex_args(&r));
    assert!(!args.iter().any(|a| a.contains("sandbox/")), "{args:?}");
    let file = canonical(&home.sandbox_file(&sid)).unwrap();
    let ctl = canonical(&home.sandbox_ctl(&sid)).unwrap();
    let mut want = vec![
        path_str(&bin(&r).join("srt")),
        "--settings".into(),
        file.clone(),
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
        "srt\n",
        "srt ran, Codex not on its own"
    );
    assert_eq!(
        read(&ran(&r).join("fd3")),
        "open\n",
        "the control pipe on fd 3"
    );
    assert_eq!(read(&ran(&r).join("gh_token")), "set\n");
    {
        use std::os::unix::fs::FileTypeExt;
        let ft = std::fs::metadata(&ctl).unwrap().file_type();
        assert!(ft.is_fifo(), "{ctl}");
        assert_eq!(mode(Path::new(&ctl)), 0o600);
    }

    // The settings srt read: the session's own, mode 0600.
    assert_eq!(mode(Path::new(&file)), 0o600);
    let text = read(Path::new(&file));
    assert_eq!(read(&ran(&r).join("settings.json")), text);
    let v: Value = serde_json::from_str(&text).expect("JSON");
    let hosts = v["network"]["allowedDomains"].as_array().unwrap();
    for host in ["github.com", "api.github.com", "api.openai.com"] {
        assert!(hosts.contains(&json!(host)), "{host}: {hosts:?}");
    }
    assert_eq!(v["network"]["deniedDomains"], json!([]));
    let socket = canonical(&home.socket()).unwrap();
    assert_eq!(v["network"]["allowUnixSockets"], json!([socket]));
    let cwd = canonical(&r.scratch.path().join("repos")).unwrap();
    let spool = canonical(&home.spool_dir()).unwrap();
    let writes = v["filesystem"]["allowWrite"].as_array().unwrap();
    assert_eq!(writes[0], json!(cwd), "{writes:?}");
    assert_eq!(writes[2], json!(spool), "{writes:?}");
    assert!(writes.contains(&json!("~/.codex")), "{writes:?}");
    let denied: Vec<&str> = v["credentials"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["mode"] == "deny")
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    for dir in ["~/.aws", "~/.kube", "~/.ssh", "~/.config/gh"] {
        assert!(denied.contains(&dir), "{dir}: {denied:?}");
    }
    // The control pipes are hidden from the harness, whatever the template says.
    let pipes = canonical(&home.sandbox_ctl_dir()).unwrap();
    assert_eq!(v["filesystem"]["denyRead"], json!([pipes]));
    assert_eq!(v["filesystem"]["denyWrite"], json!([pipes]));
    assert_eq!(mode(Path::new(&pipes)), 0o700);
    for var in ["{cwd}", "{socket}", "{spool_dir}", "{git_common_dir}"] {
        assert!(!text.contains(var), "{var} left in {text}");
    }
    let steps = steps(&c);
    assert!(
        steps.contains(&json!({"sandbox": {"lane": "tasks", "light": "dim"}})),
        "{steps:?}"
    );
    assert_eq!(r.session(&sid).await.state, SessionState::Live);
    assert_token_nowhere_but_the_pane(&r).await;
}

/// A lit lane changes nothing: Codex is the first `codex` on the pane's PATH, with the same
/// arguments, no token, no launcher, and srt never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_a_lit_start_runs_codex_as_before() {
    let mut r = rig("codex", true, Shell::FollowsPath).await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    assert_eq!(start_args_of(&r, &sid).await, codex_args(&r));
    let env = pane_env(&r, &sid);
    assert_eq!(env["PATH"], herd_path(&r).as_str());
    for var in [
        "GH_TOKEN",
        "HERD_SANDBOX_BIN",
        "GH_CONFIG_DIR",
        "NODE_USE_ENV_PROXY",
    ] {
        assert!(env.get(var).is_none(), "{var}: {env}");
    }
    assert_eq!(read(&ran(&r).join("which")), "codex\n");
    assert!(!r.scratch.path().join("token-program-ran").exists());
    assert!(!r.home.home.sandbox_dir().exists());
    assert!(
        !steps(&c).iter().any(|s| s.get("sandbox").is_some()),
        "{:?}",
        steps(&c)
    );
}

/// Claude has a sandbox of its own (N6): with srt installed it still starts with
/// `--settings`, and herd writes no launcher for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_claude_keeps_its_own_sandbox() {
    let mut r = rig("claude", true, Shell::FollowsPath).await;
    set_light(&mut r, "dim").await;
    let (planner, pane) = r.planner().await;
    let id = r.spawn_3b(&planner, &pane).await;
    r.approve(&id).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let home = r.home.home.clone();
    let file = canonical(&home.sandbox_file(&sid)).unwrap();
    let args = start_args_of(&r, &sid).await;
    let at = args
        .iter()
        .position(|a| a == "--settings")
        .expect("--settings");
    assert_eq!(args[at + 1], file);
    let v: Value = serde_json::from_str(&read(Path::new(&file))).unwrap();
    assert_eq!(v["sandbox"]["enabled"], true, "{v}");
    let env = pane_env(&r, &sid);
    assert_eq!(env["GH_TOKEN"], TOKEN);
    assert_eq!(env["PATH"], herd_path(&r).as_str());
    assert!(env.get("HERD_SANDBOX_BIN").is_none(), "{env}");
    assert!(!home.sandbox_bin(&sid).exists());
    assert!(!home.sandbox_ctl(&sid).exists());
    assert!(!ran(&r).join("which").exists(), "srt never ran");
}

/// Without srt on herdd's PATH a dim or dark Codex start fails before any pane, before the
/// token is read, with reason `sandbox` and a notice that says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_without_srt_a_dark_codex_start_fails_before_any_pane() {
    let mut r = rig("codex", false, Shell::FollowsPath).await;
    set_light(&mut r, "dark").await;
    let panes = |r: &Rig| {
        ["workspace.create", "tab.create", "pane.split"]
            .iter()
            .map(|m| r.requests(m).len())
            .sum::<usize>()
    };
    let before = (panes(&r), r.requests("agent.start").len());
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("sandbox"));
    assert_eq!(
        (panes(&r), r.requests("agent.start").len()),
        before,
        "no pane and no agent"
    );
    assert!(!r.scratch.path().join("token-program-ran").exists());
    let sid = c.session_id.clone().unwrap();
    assert!(!r.home.home.sandbox_file(&sid).exists());
    assert!(!r.home.home.sandbox_bin(&sid).exists());
    let want = format!(
        "session {sid}: not started: lane tasks is dark, and herd starts codex there only in \
         its sandbox: srt is not on herdd's PATH (install sandbox-runtime)"
    );
    let texts: Vec<String> = notices(&r).await.into_iter().map(|(_, t)| t).collect();
    assert!(texts.contains(&want), "{want}\n{texts:#?}");
    assert_eq!(r.session(&sid).await.state, SessionState::Exited);
}

/// A shell whose start-up file puts its own folders before herd's launcher runs Codex outside
/// srt: herd sees it in the pane, closes the pane and fails the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_a_shell_that_skips_the_launcher_fails_the_start_and_closes_the_pane() {
    let mut r = rig("codex", true, Shell::SkipsLauncher).await;
    set_light(&mut r, "dim").await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("sandbox"));
    assert_eq!(
        read(&ran(&r).join("which")),
        "codex\n",
        "Codex ran on its own"
    );
    let sid = c.session_id.clone().unwrap();
    let pane = r.requests("agent.start")[0].params["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        r.requests("pane.close")
            .iter()
            .any(|q| q.params["pane_id"] == pane.as_str()),
        "pane closed"
    );
    assert!(r.requests("agent.prompt").is_empty(), "nothing typed");
    let want = format!(
        "session {sid}: not started: the pane's shell ran a codex other than herd's launcher, \
         so it ran outside srt. Put $HERD_SANDBOX_BIN first on PATH in your shell's start-up \
         file (profile.md section 5, \"Sandbox\"). herd closed the pane"
    );
    let texts: Vec<String> = notices(&r).await.into_iter().map(|(_, t)| t).collect();
    assert!(texts.contains(&want), "{want}\n{texts:#?}");
    assert_eq!(r.session(&sid).await.state, SessionState::Exited);
}

/// Reads the control pipe as srt does, into the returned text.
fn read_pipe(ctl: &Path) -> Arc<Mutex<String>> {
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(ctl)
        .unwrap();
    let got = Arc::new(Mutex::new(String::new()));
    let g = got.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = f.read(&mut buf) {
            if n == 0 {
                break;
            }
            g.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    got
}

/// Rewrites the live `templates/sandbox/codex.json` with other allowed domains and waits for
/// the owner's approve.
async fn approve_hosts(r: &mut Rig, hosts: &[&str]) {
    let path = r
        .home
        .home
        .profile_dir()
        .join("templates/sandbox/codex.json");
    let mut v: Value = serde_json::from_str(&read(&path)).unwrap();
    v["network"]["allowedDomains"] = json!(hosts);
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let waiting = || async {
        r.d()
            .store()
            .read(|v| v.commands(&Default::default()))
            .await
            .unwrap()
            .iter()
            .any(|c| c.kind == "ack" && c.status.as_str() == "suggested")
    };
    r.until(
        "the change waits for the owner",
        Duration::from_secs(5),
        waiting,
    )
    .await;
    r.ack_all().await;
}

/// The owner narrows Codex's network list: srt in the running session gets the new lists on
/// its control pipe at once, and its settings file says so. A wider list waits for the next
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a39_narrower_hosts_reach_a_running_session_and_wider_ones_wait() {
    let mut r = rig("codex", true, Shell::FollowsPath).await;
    set_light(&mut r, "dim").await;
    let id = spawn_codex(&mut r).await;
    let c = ended(&r, &id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let home = r.home.home.clone();
    let file = home.sandbox_file(&sid);
    let before: Value = serde_json::from_str(&read(&file)).unwrap();
    let got = read_pipe(&home.sandbox_ctl(&sid));

    // Narrower: one line, the settings in force with the new lists.
    let fewer = ["github.com", "api.github.com", "api.openai.com"];
    approve_hosts(&mut r, &fewer).await;
    r.until(
        "srt gets the narrower list",
        Duration::from_secs(10),
        || {
            let done = got.lock().unwrap().ends_with('\n');
            async move { done }
        },
    )
    .await;
    let text = got.lock().unwrap().clone();
    assert_eq!(text.lines().count(), 1, "{text}");
    let line: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(line["network"]["allowedDomains"], json!(fewer));
    assert_eq!(line["network"]["deniedDomains"], json!([]));
    assert_eq!(line["filesystem"], before["filesystem"]);
    assert_eq!(
        line["network"]["allowUnixSockets"],
        before["network"]["allowUnixSockets"]
    );
    let now: Value = serde_json::from_str(&read(&file)).unwrap();
    assert_eq!(now, line, "the settings file is what srt has");
    let want = format!(
        "the narrower network lists of templates/sandbox/codex.json reached the running \
         sessions {sid}"
    );
    assert!(
        notices(&r)
            .await
            .contains(&("sandbox".to_string(), want.clone())),
        "{want}"
    );

    // Wider: nothing reaches the session; a notice says it keeps its lists.
    approve_hosts(
        &mut r,
        &[
            "github.com",
            "api.github.com",
            "api.openai.com",
            "example.org",
        ],
    )
    .await;
    let want = format!(
        "templates/sandbox/codex.json widens the network lists, which herd narrows only while \
         a session runs: the sessions {sid} keep theirs, new starts get the new ones"
    );
    let said = || async {
        notices(&r)
            .await
            .contains(&("sandbox".to_string(), want.clone()))
    };
    r.until("a notice says it waits", Duration::from_secs(10), said)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(got.lock().unwrap().lines().count(), 1, "no second line");
    let after: Value = serde_json::from_str(&read(&file)).unwrap();
    assert_eq!(after, line);
}

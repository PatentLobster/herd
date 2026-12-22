//! `rule.exec`: a command rule of the acknowledged `rules.toml` runs its program (profile.md
//! section 6, C1 to C4; wire.md section 8). It has no level: the rule's acknowledgement is the
//! consent. It is stored first like every act, waits while herd is paused, and runs exactly
//! the rule's `argv`, never through a shell:
//!
//! - C1 at every run: `argv[0]` is an absolute path to a regular file that does not lie under
//!   `repos_root`, `worktrees_root` or `HERD_HOME` (resolved), owned by the owner of the herd
//!   home or by root, not writable by group or others.
//! - C2: the event that fired the rule is JSON on standard input (untrusted text), written
//!   from a thread of its own so the timeout covers it; the environment is only `PATH`,
//!   `HOME`, `HERD_HOME`, `HERD_RULE_ID`, `HERD_EVENT_KIND` and `HERD_RULE_RUN`, a token for
//!   this run only. The program's own `herd` calls are a `local` caller; herdd records the run
//!   as their cause when they send the token, so no rule fires on them (C5).
//!   Standard output and error go to `log/rules/<id>.log`, capped (one older copy is kept).
//! - C4: the program starts in a process group of its own; `timeout_s` (default 30 s) kills
//!   the group, and so does herdd stopping. A run in flight when herdd stops ends `unknown`
//!   and is never repeated.

use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use herd_profile::files::RuleCfg;
use herd_profile::ActiveProfile;
use herd_protocol::act::{ActFacts, CheckCaller, Refusal};
use herd_protocol::kinds::RuleExec;
use herd_protocol::{ActorKind, CommandKind, ErrorCode};
use herd_store::model::Command;
use serde_json::{json, Map, Value};

use crate::check::{not_allowed, refuse};
use crate::{lock, End, ExecHandle, Ran};

/// The timeout of an `argv` rule without `timeout_s`.
pub const DEFAULT_TIMEOUT_S: u64 = 30;

/// A rule's log is moved to `<id>.log.1` once it is larger than this before a run.
pub const LOG_CAP: u64 = 256 * 1024;

/// The act check of `rule.exec`: a rule runs only itself, only from an acknowledged
/// `rules.toml` whose acknowledgement is the owner's (profile.md section 9), only an `argv`
/// rule.
pub(crate) fn check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    profile: &ActiveProfile,
) -> Result<ActFacts, Refusal> {
    let p = RuleExec::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    if caller.actor != ActorKind::Rule || caller.rule.as_deref() != Some(p.rule.as_str()) {
        return Err(not_allowed("rule.exec runs only from its own rule"));
    }
    rule_of(profile, &p.rule)?;
    Ok(ActFacts::default())
}

/// The acknowledged `argv` rule `id`.
fn rule_of<'a>(profile: &'a ActiveProfile, id: &str) -> Result<&'a RuleCfg, Refusal> {
    if !profile.acked {
        return Err(refuse(
            ErrorCode::Precondition,
            "not_acknowledged",
            "no profile is acknowledged: no rule runs (I13)",
            true,
        ));
    }
    if !profile.rules_trusted {
        return Err(refuse(
            ErrorCode::Precondition,
            "untrusted_ack",
            "the acknowledged rules.toml is not one the owner acknowledged on the web",
            true,
        ));
    }
    profile
        .rules
        .as_ref()
        .and_then(|r| r.rule.iter().find(|x| x.id == id))
        .filter(|r| r.argv.as_ref().is_some_and(|a| !a.is_empty()))
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "not_found",
                format!("the acknowledged rules.toml has no command rule {id}"),
                true,
            )
        })
}

/// C1, checked at every run. Err says why the program may not run.
pub fn program_problem(argv0: &str, home: &Path, roots: &[PathBuf]) -> Option<String> {
    let p = Path::new(argv0);
    if !p.is_absolute() {
        return Some(format!("argv[0] {argv0} is not an absolute path"));
    }
    let resolved = match std::fs::canonicalize(p) {
        Ok(r) => r,
        Err(e) => return Some(format!("argv[0] {argv0} cannot be resolved: {e}")),
    };
    let mut all = roots.to_vec();
    all.push(home.to_path_buf());
    for r in all.iter().filter(|r| !r.as_os_str().is_empty()) {
        let rr = std::fs::canonicalize(r).unwrap_or_else(|_| r.clone());
        if resolved.starts_with(&rr) || p.starts_with(r) {
            return Some(format!(
                "argv[0] {argv0} lies under {} (repos_root, worktrees_root or HERD_HOME)",
                r.display()
            ));
        }
    }
    let md = match std::fs::metadata(&resolved) {
        Ok(m) => m,
        Err(e) => return Some(format!("argv[0] {argv0} cannot be read: {e}")),
    };
    if !md.is_file() {
        return Some(format!("argv[0] {argv0} is not a file"));
    }
    let owner = std::fs::metadata(home).map(|m| m.uid()).ok();
    if md.uid() != 0 && Some(md.uid()) != owner {
        return Some(format!(
            "argv[0] {argv0} is owned by uid {}, not by the owner or root",
            md.uid()
        ));
    }
    if md.mode() & 0o022 != 0 {
        return Some(format!(
            "argv[0] {argv0} is writable by group or others (mode {:o})",
            md.mode() & 0o777
        ));
    }
    None
}

/// The event that fired the rule, as JSON for the program's standard input (C2); `null` for a
/// schedule. The event is read by its seq, the last part of its id.
async fn event_json(h: &ExecHandle, event: Option<&str>) -> (Value, String) {
    let Some(id) = event else {
        return (Value::Null, "schedule".into());
    };
    let Some(seq) = id.rsplit('.').next().and_then(|s| s.parse::<i64>().ok()) else {
        return (Value::Null, "schedule".into());
    };
    let found = h
        .inner
        .deps
        .store
        .read(move |v| v.event_at(seq))
        .await
        .ok()
        .flatten();
    match found {
        Some(e) => {
            let kind = e.kind.clone();
            (
                json!({
                    "id": e.id(),
                    "ts": herd_protocol::format_ms(e.ts),
                    "kind": e.kind,
                    "actor": {"kind": e.actor_kind, "id": e.actor_id},
                    "channel": e.channel,
                    "cause": e.cause,
                    "subject": {"plan": e.plan_id, "item": e.item_id, "session": e.session_id},
                    "payload": e.payload.to_value(),
                }),
                kind,
            )
        }
        None => (Value::Null, "schedule".into()),
    }
}

/// Runs an approved `rule.exec`: intent (pause, the act check again), C1, then the program.
pub(crate) async fn run(h: &ExecHandle, cmd: Command) -> Ran {
    let kind = CommandKind::RuleExec;
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let Ok(p) = RuleExec::from_map(params.clone()) else {
        return Ran::Ended;
    };
    let prepared = h.prepare(kind, &params, None).await;
    let Some(run) = crate::acts::intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let deps = &h.inner.deps;
    let profile = deps.profile.borrow().clone();
    let end = match rule_of(&profile, &p.rule) {
        Err(r) => End::Failed(r.reason.clone(), json!({ "why": r.message })),
        Ok(rule) => {
            let argv = rule.argv.clone().unwrap_or_default();
            let timeout = Duration::from_secs(rule.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S));
            let roots: Vec<PathBuf> = profile
                .profile
                .as_ref()
                .map(|pt| {
                    vec![
                        PathBuf::from(&pt.paths.repos_root),
                        PathBuf::from(&pt.paths.worktrees_root),
                    ]
                })
                .unwrap_or_default();
            let home = deps.home.root();
            match program_problem(&argv[0], &home, &roots) {
                Some(why) => End::Failed("argv0".into(), json!({ "why": why })),
                None => {
                    let (stdin, event_kind) = event_json(h, p.event.as_deref()).await;
                    let token = RunToken::new(h, &cmd.id);
                    let spec = Spec {
                        argv,
                        timeout,
                        rule: p.rule.clone(),
                        event_kind,
                        stdin: serde_json::to_vec(&stdin).unwrap_or_default(),
                        home,
                        log_dir: deps.home.log_dir().join("rules"),
                        path: crate::start::pane_path(&deps.herd_exe, deps.daemon_path.as_ref()),
                        run_token: token.token.clone(),
                        stop: Arc::new(AtomicBool::new(false)),
                        pgid: Arc::new(AtomicI32::new(0)),
                    };
                    let (stop, pgid) = (spec.stop.clone(), spec.pgid.clone());
                    let work = tokio::task::spawn_blocking(move || spawn_and_wait(spec));
                    let end = tokio::select! {
                        r = work => r.unwrap_or_else(|e| End::Unknown(format!("the run was lost: {e}"))),
                        _ = h.cancelled() => {
                            // herdd stops: the program and what it started go with it.
                            stop.store(true, Ordering::SeqCst);
                            kill_group(pgid.load(Ordering::SeqCst));
                            h.note_cancelled(&cmd.id);
                            End::Unknown("shutdown".into())
                        }
                    };
                    drop(token);
                    end
                }
            }
        }
    };
    crate::acts::finish(h, run, kind, None, end).await;
    Ran::Ended
}

/// A run's `HERD_RULE_RUN` token, known to the executor while the run is in flight.
struct RunToken<'a> {
    h: &'a ExecHandle,
    token: String,
}

impl<'a> RunToken<'a> {
    fn new(h: &'a ExecHandle, command_id: &str) -> RunToken<'a> {
        let mut b = [0u8; 16];
        h.inner.deps.entropy.fill(&mut b);
        let token: String = b.iter().map(|x| format!("{x:02x}")).collect();
        lock(&h.inner.rule_runs).insert(token.clone(), command_id.to_string());
        RunToken { h, token }
    }
}

impl Drop for RunToken<'_> {
    fn drop(&mut self) {
        lock(&self.h.inner.rule_runs).remove(&self.token);
    }
}

struct Spec {
    argv: Vec<String>,
    timeout: Duration,
    rule: String,
    event_kind: String,
    stdin: Vec<u8>,
    home: PathBuf,
    log_dir: PathBuf,
    path: std::ffi::OsString,
    run_token: String,
    /// Set when herdd stops: the run kills its process group and ends.
    stop: Arc<AtomicBool>,
    /// The program's process group (its pid) once it runs; 0 before.
    pgid: Arc<AtomicI32>,
}

/// Kills the process group `pgid` (the program and whatever it started); nothing for 0.
/// Through `kill(1)`, so this crate stays free of `unsafe`.
pub(crate) fn kill_group(pgid: i32) {
    if pgid > 0 {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Kills a program herd runs, and whatever it started: the program itself first, then its
/// process group `pgid`. A group's kill reaches its members one at a time (macOS), so with the
/// group first a program could see its child killed and run its next line before its own
/// signal came: a notice program whose `sleep` was killed at its timeout still wrote the
/// notice. Call it before the program is reaped, so the group is still the program's.
pub(crate) fn kill_program(child: &mut std::process::Child, pgid: i32) {
    let _ = child.kill();
    kill_group(pgid);
}

/// Opens the rule's log for appending, after moving a log over [`LOG_CAP`] aside.
pub(crate) fn open_log(dir: &Path, rule: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{rule}.log"));
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_CAP) {
        let _ = std::fs::rename(&path, dir.join(format!("{rule}.log.1")));
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    Ok((f, path))
}

fn spawn_and_wait(s: Spec) -> End {
    let (mut log, log_path) = match open_log(&s.log_dir, &s.rule) {
        Ok(x) => x,
        Err(e) => return End::Failed("log".into(), json!({ "why": e.to_string() })),
    };
    let _ = writeln!(
        log,
        "--- {} rule {} ({})",
        herd_protocol::format_ms(now_ms()),
        s.rule,
        s.event_kind
    );
    let err = match log.try_clone() {
        Ok(f) => f,
        Err(e) => return End::Failed("log".into(), json!({ "why": e.to_string() })),
    };
    let mut c = std::process::Command::new(&s.argv[0]);
    c.args(&s.argv[1..])
        .env_clear()
        .env("PATH", &s.path)
        .env("HERD_HOME", &s.home)
        .env("HERD_RULE_ID", &s.rule)
        .env("HERD_EVENT_KIND", &s.event_kind)
        .env("HERD_RULE_RUN", &s.run_token)
        .current_dir(&s.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(err))
        // C4: a group of its own, so the timeout kills what the program started too.
        .process_group(0);
    if let Some(home) = std::env::var_os("HOME") {
        c.env("HOME", home);
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return End::Failed("spawn".into(), json!({ "why": e.to_string() })),
    };
    let pgid = i32::try_from(child.id()).unwrap_or(0);
    s.pgid.store(pgid, Ordering::SeqCst);
    if let Some(mut stdin) = child.stdin.take() {
        // From a thread of its own: a program that does not read a large input must not hold
        // the run past its timeout. A program that closes the pipe is not an error.
        let input = s.stdin;
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let started = Instant::now();
    let log_rel = format!("log/rules/{}", file_name(&log_path));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code();
                return if status.success() {
                    End::Done(json!({ "exit": 0, "log": log_rel }))
                } else {
                    End::Failed(
                        "exit".into(),
                        json!({ "exit": code, "log": log_rel, "why": format!("the program exited {}", code.map(|c| c.to_string()).unwrap_or_else(|| "on a signal".into())) }),
                    )
                };
            }
            Ok(None) if s.stop.load(Ordering::SeqCst) => {
                kill_program(&mut child, pgid);
                let _ = child.wait();
                return End::Unknown("shutdown".into());
            }
            Ok(None) if started.elapsed() >= s.timeout => {
                kill_program(&mut child, pgid);
                let _ = child.wait();
                return End::Failed(
                    "timeout".into(),
                    json!({ "log": log_rel, "why": format!("killed after {} s (timeout_s)", s.timeout.as_secs()) }),
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_program(&mut child, pgid);
                return End::Unknown(format!("waiting for the program failed: {e}"));
            }
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use herd_protocol::Role;
    use std::os::unix::fs::PermissionsExt;

    fn profile(trusted: bool) -> ActiveProfile {
        let mut p = ActiveProfile::defaults("example");
        p.acked = true;
        p.rules_trusted = trusted;
        p.rules = Some(
            herd_profile::files::parse_rules(
                "schema = 0\n[[rule]]\nid = \"notify\"\non = \"notice.raised\"\nargv = [\"/bin/true\"]\n",
            )
            .unwrap(),
        );
        p
    }

    fn rule_caller(id: &str) -> CheckCaller {
        CheckCaller {
            actor: ActorKind::Rule,
            session: None,
            role: None::<Role>,
            owner_web: false,
            rule: Some(id.to_string()),
        }
    }

    fn params(rule: &str) -> Map<String, Value> {
        let Value::Object(m) = json!({ "rule": rule }) else {
            unreachable!()
        };
        m
    }

    #[test]
    fn a_rule_runs_only_its_own_command_and_only_from_a_trusted_rules_file() {
        assert!(check(&params("notify"), &rule_caller("notify"), &profile(true)).is_ok());
        // Another rule may not file this rule's run.
        let r = check(&params("notify"), &rule_caller("other"), &profile(true)).unwrap_err();
        assert_eq!(r.reason, "not_allowed");
        // A rules.toml whose acknowledgement is not the owner's runs nothing, at submit and
        // at run (both go through rule_of).
        let r = check(&params("notify"), &rule_caller("notify"), &profile(false)).unwrap_err();
        assert_eq!(r.reason, "untrusted_ack");
        assert_eq!(
            rule_of(&profile(false), "notify").unwrap_err().reason,
            "untrusted_ack"
        );
        let mut p = profile(true);
        p.acked = false;
        assert_eq!(
            rule_of(&p, "notify").unwrap_err().reason,
            "not_acknowledged"
        );
        assert_eq!(
            rule_of(&profile(true), "nope").unwrap_err().reason,
            "not_found"
        );
    }

    fn script(dir: &Path, name: &str, body: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.display().to_string()
    }

    fn spec(dir: &Path, argv: Vec<String>, timeout: Duration, stdin: Vec<u8>) -> Spec {
        Spec {
            argv,
            timeout,
            rule: "notify".into(),
            event_kind: "schedule".into(),
            stdin,
            home: dir.to_path_buf(),
            log_dir: dir.join("log"),
            path: "/bin:/usr/bin".into(),
            run_token: "0123abcd".into(),
            stop: Arc::new(AtomicBool::new(false)),
            pgid: Arc::new(AtomicI32::new(0)),
        }
    }

    fn alive(pid: &str) -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn the_program_sees_only_its_own_environment() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(
            d.path(),
            vec!["/usr/bin/env".into()],
            Duration::from_secs(10),
            vec![],
        );
        assert!(matches!(spawn_and_wait(s), End::Done(_)));
        let log = std::fs::read_to_string(d.path().join("log/notify.log")).unwrap();
        let mut names: Vec<&str> = log
            .lines()
            .filter(|l| !l.starts_with("--- "))
            .filter_map(|l| l.split_once('=').map(|(k, _)| k))
            .collect();
        names.sort();
        let mut want = vec![
            "HERD_EVENT_KIND",
            "HERD_HOME",
            "HERD_RULE_ID",
            "HERD_RULE_RUN",
            "PATH",
        ];
        if std::env::var_os("HOME").is_some() {
            want.push("HOME");
            want.sort();
        }
        assert_eq!(names, want, "{log}");
        assert!(log.contains("HERD_RULE_RUN=0123abcd"), "{log}");
    }

    #[test]
    fn the_timeout_covers_a_large_input_the_program_never_reads() {
        let d = tempfile::tempdir().unwrap();
        let prog = script(d.path(), "sleepy.sh", "sleep 30");
        let s = spec(
            d.path(),
            vec![prog],
            Duration::from_secs(1),
            vec![b'x'; 1 << 20],
        );
        let t = Instant::now();
        let end = spawn_and_wait(s);
        let took = t.elapsed();
        assert!(matches!(&end, End::Failed(r, _) if r == "timeout"));
        assert!(took >= Duration::from_secs(1), "{took:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn the_timeout_kills_what_the_program_started() {
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("child.pid");
        let prog = script(
            d.path(),
            "spawner.sh",
            &format!("sleep 30 &\necho $! > '{}'\nsleep 30", pidfile.display()),
        );
        let s = spec(d.path(), vec![prog], Duration::from_secs(1), vec![]);
        assert!(matches!(spawn_and_wait(s), End::Failed(r, _) if r == "timeout"));
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        // A killed orphan is reaped by init shortly after.
        let deadline = Instant::now() + Duration::from_secs(3);
        while alive(&pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !alive(&pid),
            "the background child {pid} outlived the timeout"
        );
    }

    #[test]
    fn stopping_herdd_kills_the_run() {
        let d = tempfile::tempdir().unwrap();
        let prog = script(d.path(), "sleepy.sh", "sleep 30");
        let s = spec(d.path(), vec![prog], Duration::from_secs(30), vec![]);
        let stop = s.stop.clone();
        let t = Instant::now();
        let h = std::thread::spawn(move || spawn_and_wait(s));
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
        let end = h.join().unwrap();
        assert!(matches!(&end, End::Unknown(w) if w == "shutdown"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn c1_refuses_a_program_owned_by_someone_else() {
        // The herd home's owner is root here (/usr), the program is the test user's: neither
        // root nor the owner, so it may not run. (As root the check passes; skip then.)
        let d = tempfile::tempdir().unwrap();
        let prog = script(d.path(), "mine.sh", "true");
        let me = std::fs::metadata(&prog).unwrap().uid();
        if me == 0 {
            return;
        }
        let why = program_problem(&prog, Path::new("/usr"), &[]).unwrap();
        assert!(why.contains("owned by uid"), "{why}");
        let home = tempfile::tempdir().unwrap();
        assert_eq!(program_problem(&prog, home.path(), &[]), None);
    }

    #[test]
    fn c1_refuses_relative_writable_and_home_programs() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        assert!(program_problem("notify", &home, &[]).is_some());
        let inside = home.join("tool");
        std::fs::write(&inside, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&inside, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(program_problem(inside.to_str().unwrap(), &home, &[])
            .unwrap()
            .contains("lies under"));
        let out = d.path().join("tool");
        std::fs::write(&out, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(program_problem(out.to_str().unwrap(), &home, &[])
            .unwrap()
            .contains("writable"));
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(program_problem(out.to_str().unwrap(), &home, &[]), None);
        let repos = d.path().to_path_buf();
        assert!(program_problem(out.to_str().unwrap(), &home, &[repos])
            .unwrap()
            .contains("lies under"));
        assert!(program_problem("/bin", &home, &[])
            .unwrap()
            .contains("not a file"));
    }
}

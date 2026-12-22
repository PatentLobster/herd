//! The judge (profile.md section 6, "The judge"). Before herdd files `nudge.continue` for a
//! worker that rests without progress, it asks the program that `[judge]` of the approved
//! `rules.toml` names what the worker's last turn says ([`ExecHandle::judge`]).
//!
//! herd reads the end of the worker's pane with the checks of every read
//! ([`gate::read_own_pane`]) and keeps its last [`LAST_TURN_MAX`] bytes. It runs the program
//! as it runs a command rule's (profile.md section 6, C1, C2, C4): `argv[0]` checked before
//! every run, no shell, in `HERD_HOME`, the input as JSON on standard input, in a process group
//! of its own that the timeout kills, and so does herdd stopping. The environment is only
//! `PATH`, `HOME`, `USER`, `LOGNAME` and `HERD_HOME`: a harness's CLI finds its sign-in by the
//! user's name. The answer is one JSON object on standard output, bare or in a CLI's result
//! envelope, with the cost when the program reports it ([`herd_protocol::act::judge_answer`]).
//! Standard error and each answer go to `log/judge.log`.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::TryRecvError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use herd_profile::files::{JudgeCfg, JUDGE_TIMEOUT_S};
use herd_profile::ActiveProfile;
use herd_protocol::act::{judge_answer, Judged};
use herd_protocol::{Ms, SessionState};
use serde_json::json;

use crate::rule_exec::{kill_group, kill_program, now_ms, open_log, program_problem};
use crate::{gate, ExecHandle};

/// The most of the pane's text the judge gets, in bytes: the end of the last turn.
pub const LAST_TURN_MAX: usize = 4096;

/// How many of the pane's last lines herd reads before it keeps [`LAST_TURN_MAX`] bytes.
const PANE_LINES: u32 = 200;

/// The most of the judge's standard output herd reads.
const OUT_MAX: u64 = 64 * 1024;

/// The judge of the approved `rules.toml`, when one may run: as for a command rule, only from
/// a `rules.toml` the owner approved on the board (profile.md section 9).
fn judge_of(profile: &ActiveProfile) -> Option<&JudgeCfg> {
    if !profile.acked || !profile.rules_trusted {
        return None;
    }
    profile
        .rules
        .as_ref()?
        .judge
        .as_ref()
        .filter(|j| !j.argv.is_empty())
}

fn failed(error: &str, why: impl Into<String>) -> Judged {
    Judged::Failed {
        error: error.into(),
        why: why.into(),
        cost_usd: None,
    }
}

impl ExecHandle {
    /// Asks the judge about `session`, a worker that rests without progress: one run of the
    /// program, no retry. [`Judged::Off`] when no judge may run. herdd records the rest and
    /// acts on it.
    pub async fn judge(&self, session: &str) -> Judged {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let Some(cfg) = judge_of(&profile).cloned() else {
            return Judged::Off;
        };
        let sid = session.to_string();
        let found = deps
            .store
            .read(move |v| {
                let row = v.session(&sid)?;
                let own = v.bound_by_herd(&sid)?;
                let item = match row.as_ref().and_then(|r| r.item_id.clone()) {
                    Some(id) => v.item(&id)?,
                    None => None,
                };
                Ok::<_, herd_store::Error>((row, own, item))
            })
            .await;
        let (row, item) = match found {
            Ok((Some(row), true, item)) if row.state == SessionState::Live => (row, item),
            _ => return failed("no_pane", "the session is not a live session herd started"),
        };
        let text = match gate::read_own_pane(deps, &row, PANE_LINES).await {
            Ok(t) => last_turn(&t),
            Err(why) => return failed("no_pane", why),
        };
        let input = json!({
            "session": row.id,
            "name": row.name,
            "role": row.role,
            "harness": row.harness,
            "item": item.as_ref().map(|i| i.id.clone()),
            "title": item.as_ref().and_then(crate::check::title_for_agents),
            "state": item.as_ref().map(|i| i.state.as_str()),
            "since_milestone": since_milestone(
                row.last_milestone_at,
                row.bound_at.unwrap_or(row.created_at).max(row.created_at),
                self.now(),
            ),
            "last_turn": text,
        });
        let roots: Vec<PathBuf> = profile
            .profile
            .as_ref()
            .map(|p| {
                vec![
                    PathBuf::from(&p.paths.repos_root),
                    PathBuf::from(&p.paths.worktrees_root),
                ]
            })
            .unwrap_or_default();
        let home = deps.home.root();
        if let Some(why) = program_problem(&cfg.argv[0], &home, &roots) {
            return failed("argv0", why);
        }
        let spec = Spec {
            timeout: Duration::from_secs(cfg.timeout_s.unwrap_or(JUDGE_TIMEOUT_S)),
            argv: cfg.argv,
            log: "judge",
            who: "the judge",
            header: format!("session {}", row.id),
            stdin: serde_json::to_vec(&input).unwrap_or_default(),
            home,
            log_dir: deps.home.log_dir(),
            path: crate::start::pane_path(&deps.herd_exe, deps.daemon_path.as_ref()),
            stop: Arc::new(AtomicBool::new(false)),
            pgid: Arc::new(AtomicI32::new(0)),
        };
        let (stop, pgid) = (spec.stop.clone(), spec.pgid.clone());
        let work = tokio::task::spawn_blocking(move || run(spec));
        tokio::select! {
            r = work => match r {
                Ok(Ok(out)) => match judge_answer(&out) {
                    (Ok((verdict, reason)), cost_usd) => Judged::Answer {
                        verdict,
                        reason,
                        cost_usd,
                    },
                    (Err(why), cost_usd) => Judged::Failed {
                        error: "malformed".into(),
                        why,
                        cost_usd,
                    },
                },
                Ok(Err(Ended::Stopped)) => Judged::Stopped,
                Ok(Err(Ended::Failed(error, why))) => failed(&error, why),
                Err(e) => failed("exit", format!("the run was lost: {e}")),
            },
            _ = self.cancelled() => {
                // herdd stops: the program and what it started go with it.
                stop.store(true, Ordering::SeqCst);
                kill_group(pgid.load(Ordering::SeqCst));
                Judged::Stopped
            }
        }
    }
}

/// How long the worker has gone without a milestone, for the judge: the time since the last
/// milestone it reported (`herd milestone`), or since herd started it (`started`: herd's last
/// binding of it, else the row's creation) when it reported none. A commit, a push or a
/// finished turn is no milestone.
fn since_milestone(milestone: Option<Ms>, started: Ms, now: Ms) -> String {
    match milestone {
        Some(at) => format!("{} since its last milestone", elapsed(now - at)),
        None => format!(
            "{} since it started, with no milestone yet",
            elapsed(now - started)
        ),
    }
}

/// A stretch of time in words: "under a minute", "1 minute", "47 minutes", "2 hours 5
/// minutes", "3 days 2 hours".
fn elapsed(ms: i64) -> String {
    let n = |k: i64, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    let min = ms.max(0) / 60_000;
    let (days, hours, mins) = (min / 1440, min / 60 % 24, min % 60);
    match (days, hours, mins) {
        (0, 0, 0) => "under a minute".into(),
        (0, 0, m) => n(m, "minute"),
        (0, h, 0) => n(h, "hour"),
        (0, h, m) => format!("{} {}", n(h, "hour"), n(m, "minute")),
        (d, 0, _) => n(d, "day"),
        (d, h, _) => format!("{} {}", n(d, "day"), n(h, "hour")),
    }
}

/// The end of the pane's text: control characters out (tabs and line ends kept), trailing
/// blanks dropped, then the last [`LAST_TURN_MAX`] bytes, from the start of a line when the
/// cut fell inside one.
fn last_turn(text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let clean = clean
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    let clean = clean.trim_end();
    if clean.len() <= LAST_TURN_MAX {
        return clean.to_string();
    }
    let mut start = clean.len() - LAST_TURN_MAX;
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    let tail = &clean[start..];
    match tail.find('\n') {
        Some(i) if clean.as_bytes()[start - 1] != b'\n' => tail[i + 1..].to_string(),
        _ => tail.to_string(),
    }
}

/// How a run ended without an answer to read.
#[derive(Debug, PartialEq)]
pub(crate) enum Ended {
    /// herdd stops.
    Stopped,
    /// One word and one line for a person ([`Judged::Failed`]).
    Failed(String, String),
}

/// One run of a program herd asks something (the judge, the supervisor).
pub(crate) struct Spec {
    pub(crate) argv: Vec<String>,
    pub(crate) timeout: Duration,
    /// The log's name: `log/<log>.log`.
    pub(crate) log: &'static str,
    /// The program in words, for a failure: "the judge".
    pub(crate) who: &'static str,
    /// What the run is about, on the log's line for it: "session s_1".
    pub(crate) header: String,
    pub(crate) stdin: Vec<u8>,
    pub(crate) home: PathBuf,
    pub(crate) log_dir: PathBuf,
    pub(crate) path: std::ffi::OsString,
    /// Set when herdd stops: the run kills its process group and ends.
    pub(crate) stop: Arc<AtomicBool>,
    /// The program's process group (its pid) once it runs; 0 before.
    pub(crate) pgid: Arc<AtomicI32>,
}

/// Runs the program once and returns its standard output, after it has closed that output and
/// exited 0, all within the timeout.
pub(crate) fn run(s: Spec) -> Result<String, Ended> {
    let fail = |error: &str, why: String| Ended::Failed(error.into(), why);
    let (mut log, _) = open_log(&s.log_dir, s.log).map_err(|e| fail("log", e.to_string()))?;
    let _ = writeln!(
        log,
        "--- {} {}",
        herd_protocol::format_ms(now_ms()),
        s.header
    );
    let err = log.try_clone().map_err(|e| fail("log", e.to_string()))?;
    let mut c = std::process::Command::new(&s.argv[0]);
    c.args(&s.argv[1..])
        .env_clear()
        .env("PATH", &s.path)
        .env("HERD_HOME", &s.home)
        .current_dir(&s.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(err))
        // C4: a group of its own, so the timeout kills what the program started too.
        .process_group(0);
    for key in ["HOME", "USER", "LOGNAME"] {
        if let Some(v) = std::env::var_os(key) {
            c.env(key, v);
        }
    }
    let mut child = c.spawn().map_err(|e| fail("spawn", e.to_string()))?;
    let pgid = i32::try_from(child.id()).unwrap_or(0);
    s.pgid.store(pgid, Ordering::SeqCst);
    if let Some(mut stdin) = child.stdin.take() {
        // From a thread of its own, so the timeout covers a program that reads nothing.
        let input = s.stdin;
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut out).take(OUT_MAX).read_to_end(&mut buf);
            let _ = std::io::copy(&mut out, &mut std::io::sink());
            let _ = tx.send(buf);
        });
    }
    let started = Instant::now();
    let mut out: Option<Vec<u8>> = None;
    let status = loop {
        // Every kill below comes before the program is reaped, so its process group can't be
        // another one's yet.
        if s.stop.load(Ordering::SeqCst) {
            kill_program(&mut child, pgid);
            let _ = child.wait();
            return Err(Ended::Stopped);
        }
        if started.elapsed() >= s.timeout {
            kill_program(&mut child, pgid);
            let _ = child.wait();
            let why = format!("killed after {} s (timeout_s)", s.timeout.as_secs());
            let _ = writeln!(log, "no answer: {why}");
            return Err(fail("timeout", why));
        }
        if out.is_none() {
            match rx.try_recv() {
                Ok(b) => out = Some(b),
                Err(TryRecvError::Disconnected) => out = Some(Vec::new()),
                Err(TryRecvError::Empty) => {}
            }
        }
        if out.is_some() {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    kill_program(&mut child, pgid);
                    return Err(fail("exit", format!("waiting for {} failed: {e}", s.who)));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = String::from_utf8_lossy(&out.unwrap_or_default()).into_owned();
    let shown: String = text.chars().take(2000).collect();
    let _ = writeln!(log, "answer: {}", shown.trim_end());
    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "on a signal".to_string(), |c| c.to_string());
        return Err(fail("exit", format!("{} exited {code}", s.who)));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(dir: &std::path::Path, script: &str, timeout_ms: u64) -> Spec {
        Spec {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            timeout: Duration::from_millis(timeout_ms),
            log: "judge",
            who: "the judge",
            header: "session s_1".into(),
            stdin: br#"{"last_turn":"hello"}"#.to_vec(),
            home: dir.to_path_buf(),
            log_dir: dir.join("log"),
            path: "/usr/bin:/bin".into(),
            stop: Arc::new(AtomicBool::new(false)),
            pgid: Arc::new(AtomicI32::new(0)),
        }
    }

    #[test]
    fn the_judge_reads_its_input_and_its_answer_is_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(spec(dir.path(), "cat", 5_000)).unwrap();
        assert_eq!(out, r#"{"last_turn":"hello"}"#);
        let log = std::fs::read_to_string(dir.path().join("log/judge.log")).unwrap();
        assert!(
            log.contains("session s_1") && log.contains("answer: "),
            "{log}"
        );
    }

    #[test]
    fn a_judge_past_its_timeout_is_killed_with_what_it_started() {
        // A program that never answers, and a child of it that holds its output open: the
        // timeout ends both, so herd falls back to the nudge instead of waiting forever.
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let r = run(spec(dir.path(), "sleep 30 & sleep 30", 300));
        assert!(
            matches!(&r, Err(Ended::Failed(e, _)) if e == "timeout"),
            "{r:?}"
        );
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        // A program that exits at once and leaves a child holding its output.
        let t = Instant::now();
        let r = run(spec(dir.path(), "(sleep 30 &) ; exit 0", 300));
        assert!(
            matches!(&r, Err(Ended::Failed(e, _)) if e == "timeout"),
            "{r:?}"
        );
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn a_judge_that_fails_or_stops_gives_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let r = run(spec(
            dir.path(),
            "echo '{\"verdict\":\"done\"}'; exit 3",
            5_000,
        ));
        assert_eq!(
            r,
            Err(Ended::Failed("exit".into(), "the judge exited 3".into()))
        );
        let s = spec(dir.path(), "sleep 30", 30_000);
        s.stop.store(true, Ordering::SeqCst);
        assert_eq!(run(s), Err(Ended::Stopped));
    }

    #[test]
    fn the_packet_says_how_long_since_the_last_milestone_in_words() {
        const MIN: Ms = 60_000;
        let now = 1_000 * 24 * 60 * MIN;
        // Since the milestone it reported, however long ago it started.
        assert_eq!(
            since_milestone(Some(now - 47 * MIN), now - 600 * MIN, now),
            "47 minutes since its last milestone"
        );
        // None yet: since herd started it.
        assert_eq!(
            since_milestone(None, now - 125 * MIN, now),
            "2 hours 5 minutes since it started, with no milestone yet"
        );
        let words = |m: Ms| elapsed(m * MIN);
        assert_eq!(elapsed(30_000), "under a minute");
        assert_eq!(elapsed(-5_000), "under a minute");
        assert_eq!(words(1), "1 minute");
        assert_eq!(words(60), "1 hour");
        assert_eq!(words(61), "1 hour 1 minute");
        assert_eq!(words(24 * 60 + 59), "1 day");
        assert_eq!(words(3 * 24 * 60 + 2 * 60 + 5), "3 days 2 hours");
    }

    #[test]
    fn the_last_turn_is_the_end_of_the_pane_cut_at_a_line() {
        assert_eq!(last_turn("a\x1b[1m\r\n b  \n\n\n"), "a[1m\n b");
        let lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let t = last_turn(&lines);
        assert!(t.len() <= LAST_TURN_MAX);
        assert!(t.starts_with("line ") && t.ends_with("line 999"), "{t}");
        // Cut inside a character: the text still starts at a whole line.
        let wide = "é".repeat(3000);
        let t = last_turn(&format!("{wide}\nend"));
        assert_eq!(t, "end");
        let t = last_turn(&wide);
        assert!(t.len() <= LAST_TURN_MAX && t.chars().all(|c| c == 'é'));
    }
}

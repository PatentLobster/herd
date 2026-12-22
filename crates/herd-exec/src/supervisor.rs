//! The supervisor (profile.md section 6, "The supervisor"). herdd decides when a signal is
//! worth a wake and what the supervisor sees; this runs the program that `[supervisor]` of the
//! approved `rules.toml` names, once per wake ([`ExecHandle::supervise`]), and reads its answer
//! ([`herd_protocol::act::supervisor_answer`]).
//!
//! The program runs as the judge's does ([`crate::judge`]): `argv[0]` checked before every
//! run, no shell, in `HERD_HOME`, the input as JSON on standard input, in a process group of
//! its own that the timeout kills, and so does herdd stopping. The environment is only
//! `PATH`, `HOME`, `USER`, `LOGNAME` and `HERD_HOME`. Standard error and each answer go to
//! `log/supervisor.log`. Before the run it adds the end of the wake's session's screen to
//! the input ([`screen`]); everything else it sees, herdd put there.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use herd_profile::files::SupervisorCfg;
use herd_profile::ActiveProfile;
use herd_protocol::act::{supervisor_answer, Supervised};
use herd_protocol::SessionState;
use serde_json::{json, Value};

use crate::judge::{run, Ended, Spec};
use crate::rule_exec::{kill_group, program_problem};
use crate::{gate, ExecDeps, ExecHandle};

/// The most of a session's screen the supervisor gets, in bytes.
pub const SCREEN_MAX: usize = 2048;

/// How many of the pane's last lines herd reads before it keeps [`SCREEN_MAX`] bytes.
const SCREEN_LINES: u32 = 80;

/// The supervisor of the approved `rules.toml`, when one may run: as for a command rule and
/// the judge, only from a `rules.toml` the owner approved on the board (profile.md section 9).
fn supervisor_of(profile: &ActiveProfile) -> Option<&SupervisorCfg> {
    if !profile.acked || !profile.rules_trusted {
        return None;
    }
    profile
        .rules
        .as_ref()?
        .supervisor
        .as_ref()
        .filter(|s| !s.argv.is_empty())
}

/// The end of the screen of the wake's session (`input.session.id`): a live session herd
/// started, read as the judge reads one. `None` when there is no such session or herd can't
/// read its pane.
async fn screen(deps: &ExecDeps, input: &Value) -> Option<String> {
    let sid = input["session"]["id"].as_str()?.to_string();
    let (row, own) = deps
        .store
        .read(move |v| Ok::<_, herd_store::Error>((v.session(&sid)?, v.bound_by_herd(&sid)?)))
        .await
        .ok()?;
    let row = row.filter(|r| own && r.state == SessionState::Live)?;
    let text = gate::read_own_pane(deps, &row, SCREEN_LINES).await.ok()?;
    Some(tail(&text))
}

/// The end of a pane's text: control characters out (tabs and line ends kept), trailing
/// blanks dropped, then the last [`SCREEN_MAX`] bytes, from the start of a line when the cut
/// fell inside one.
fn tail(text: &str) -> String {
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
    if clean.len() <= SCREEN_MAX {
        return clean.to_string();
    }
    let mut start = clean.len() - SCREEN_MAX;
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    let end = &clean[start..];
    match end.find('\n') {
        Some(i) if clean.as_bytes()[start - 1] != b'\n' => end[i + 1..].to_string(),
        _ => end.to_string(),
    }
}

fn failed(error: &str, why: impl Into<String>, cost_usd: Option<f64>) -> Supervised {
    Supervised::Failed {
        error: error.into(),
        why: why.into(),
        cost_usd,
    }
}

impl ExecHandle {
    /// Wakes the supervisor once with `input`, the JSON herdd built for the wake named
    /// `wake`, and the session's screen (`session.screen`, null when herd can't read it): one
    /// run of the program, no retry. [`Supervised::Off`] when no supervisor may run. herdd
    /// records the rest and posts what it decided.
    pub async fn supervise(&self, wake: &str, mut input: Value) -> Supervised {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let Some(cfg) = supervisor_of(&profile).cloned() else {
            return Supervised::Off;
        };
        if input["session"].is_object() {
            input["session"]["screen"] = json!(screen(deps, &input).await);
        }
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
            return failed("argv0", why, None);
        }
        let spec = Spec {
            timeout: Duration::from_secs(cfg.timeout()),
            argv: cfg.argv,
            log: "supervisor",
            who: "the supervisor",
            header: format!("wake {wake}"),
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
                Ok(Ok(out)) => match supervisor_answer(&out) {
                    (Ok(answer), cost_usd) => Supervised::Answer { answer, cost_usd },
                    (Err(why), cost_usd) => failed("malformed", why, cost_usd),
                },
                Ok(Err(Ended::Stopped)) => Supervised::Stopped,
                Ok(Err(Ended::Failed(error, why))) => failed(&error, why, None),
                Err(e) => failed("exit", format!("the run was lost: {e}"), None),
            },
            _ = self.cancelled() => {
                // herdd stops: the program and what it started go with it.
                stop.store(true, Ordering::SeqCst);
                kill_group(pgid.load(Ordering::SeqCst));
                Supervised::Stopped
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_is_the_end_of_the_pane_cut_at_a_line() {
        assert_eq!(tail("a\x1b[1m\r\n b  \n\n\n"), "a[1m\n b");
        let lines: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let t = tail(&lines);
        assert!(t.len() <= SCREEN_MAX, "{}", t.len());
        assert!(t.starts_with("line "), "{t:?}");
        assert!(t.ends_with("line 399"));
        let wide = "é".repeat(SCREEN_MAX);
        assert!(tail(&wide).len() <= SCREEN_MAX);
    }
}

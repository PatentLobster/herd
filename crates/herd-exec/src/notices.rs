//! The notice program (profile.md section 2, `[notices]`): herdd gives each notice, in the
//! bridge's shape (cli.md section 6), to the program the approved `profile.toml` names, such as
//! one that puts it in the owner's assistant's inbox or posts it to a webhook
//! ([`ExecHandle::give_notice`]).
//!
//! It is checked and run as the other programs of the profile are: `argv[0]` by C1 before every
//! run ([`program_problem`]: an absolute path to a file outside `repos_root`, `worktrees_root`
//! and herd's home, owned by the owner or root, not writable by group or others), no shell, in
//! `HERD_HOME`, in a process group of its own that the timeout kills, and so does herdd
//! stopping. Its input is the notice as JSON on standard input; its environment is only `PATH`,
//! `HOME`, `USER`, `LOGNAME` and `HERD_HOME`, as the judge's. Its standard error goes to
//! `log/notices.log`, with a line per run; its output is dropped unread, so the program can't
//! answer herd.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use herd_profile::files::NoticesCfg;
use herd_profile::ActiveProfile;
use herd_protocol::act::NoticeSent;
use serde_json::Value;

use crate::judge::{run, Ended, Spec};
use crate::rule_exec::{kill_group, program_problem};
use crate::ExecHandle;

/// The `[notices]` of the approved `profile.toml`, when it names a program.
fn notices_of(profile: &ActiveProfile) -> Option<&NoticesCfg> {
    if !profile.acked {
        return None;
    }
    profile
        .profile
        .as_ref()
        .map(|p| &p.notices)
        .filter(|n| !n.argv.is_empty())
}

fn failed(error: &str, why: impl Into<String>) -> NoticeSent {
    NoticeSent::Failed {
        error: error.into(),
        why: why.into(),
    }
}

impl ExecHandle {
    /// Gives `notice` to the program `[notices]` names: one run, no retry. [`NoticeSent::Off`]
    /// when the approved profile names none, so turning it off stops the next notice.
    pub async fn give_notice(&self, notice: Value) -> NoticeSent {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let Some(cfg) = notices_of(&profile).cloned() else {
            return NoticeSent::Off;
        };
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
            timeout: Duration::from_secs(cfg.timeout_s),
            argv: cfg.argv,
            log: "notices",
            who: "the notice program",
            header: format!("notice {}", notice["id"].as_str().unwrap_or_default()),
            stdin: serde_json::to_vec(&notice).unwrap_or_default(),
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
                Ok(Ok(_)) => NoticeSent::Sent,
                Ok(Err(Ended::Stopped)) => NoticeSent::Stopped,
                Ok(Err(Ended::Failed(error, why))) => failed(&error, why),
                Err(e) => failed("exit", format!("the run was lost: {e}")),
            },
            _ = self.cancelled() => {
                // herdd stops: the program and what it started go with it.
                stop.store(true, Ordering::SeqCst);
                kill_group(pgid.load(Ordering::SeqCst));
                NoticeSent::Stopped
            }
        }
    }
}

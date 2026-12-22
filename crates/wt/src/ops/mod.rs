//! The subcommands. `removal` holds the one checked removal path that `rm`, `clean --apply` and
//! `hook remove` share.

pub mod clean;
pub mod config_cmd;
pub mod demote;
pub mod doctor;
pub mod hook;
pub mod integration;
pub mod ls;
pub mod main_cmd;
pub mod new;
pub mod path;
pub mod port;
pub mod promote;
pub mod removal;
pub mod rm;
pub mod target;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::config::Config;
use crate::error::Result;
use crate::git::Git;
use crate::inuse::panes::{CommandPanes, PaneSource};
use crate::inuse::{self, Snapshot};
use crate::state::State;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

/// What every command needs: the config, git, the folder the command was started in, the clock
/// and the warnings collected so far.
pub struct App {
    pub cfg: Config,
    pub git: Git,
    pub cwd: PathBuf,
    pub now: SystemTime,
    pub warnings: Vec<Warning>,
    /// How long a mutating command waits for the per-repo lock.
    pub lock_wait: Duration,
    /// The optional pane source. From `in_use.pane_snapshot`, or set by a caller
    /// that has its own view; None means the in-use scan runs without one.
    pub panes: Option<Box<dyn PaneSource>>,
}

impl App {
    pub fn new(cfg: Config, cwd: PathBuf) -> App {
        let panes = CommandPanes::from_argv(&cfg.in_use.pane_snapshot)
            .map(|c| Box::new(c) as Box<dyn PaneSource>);
        App {
            panes,
            cfg,
            git: Git::new(),
            cwd,
            now: SystemTime::now(),
            warnings: Vec::new(),
            lock_wait: Duration::from_secs(5),
        }
    }

    /// Record a warning and show it on stderr at once.
    pub fn warn(&mut self, code: &str, message: impl Into<String>) {
        let message = message.into();
        eprintln!("wt: {message}");
        self.warnings.push(Warning {
            code: code.to_string(),
            message,
        });
    }

    /// A plain message for the person, on stderr (v1 `say`).
    pub fn say(&self, message: impl AsRef<str>) {
        eprintln!("{}", message.as_ref());
    }

    fn surface_notes(&mut self, snap: &mut Snapshot) {
        for note in std::mem::take(&mut snap.notes) {
            if !self.warnings.iter().any(|w| w.message == note) {
                self.warn("pane_snapshot", note);
            }
        }
    }

    /// Read every in-use signal now. A pane source that failed becomes a warning.
    pub fn gather(&mut self) -> Snapshot {
        let mut snap = inuse::gather(&self.cfg, self.now, self.panes.as_deref());
        self.surface_notes(&mut snap);
        snap
    }

    /// Read the process probes again, right before a removal.
    pub fn refresh(&mut self, snap: &mut Snapshot) {
        inuse::refresh_live(&self.cfg, snap, self.panes.as_deref());
        self.surface_notes(snap);
    }

    pub fn state(&self) -> Result<State> {
        Ok(State::new(self.cfg.state_dir()?, &self.cfg.actor))
    }

    /// Append to `log.jsonl`. The work is already done when this runs, so a log that cannot be
    /// written is a warning, not a failure.
    pub fn log(&mut self, event: &str, fields: &[(&str, Value)]) {
        let res = self.state().and_then(|s| s.log(event, fields));
        if let Err(e) = res {
            self.warn("log", format!("could not write the log: {e}"));
        }
    }
}

/// The result of a command: text for stdout in the human form, the `result` object for
/// `--json`, and the exit code (0 unless the command reports partial failure).
#[derive(Debug, Clone)]
pub struct Outcome {
    pub text: String,
    pub result: Value,
    pub exit: i32,
}

impl Outcome {
    pub fn ok(text: impl Into<String>, result: Value) -> Outcome {
        Outcome {
            text: text.into(),
            result,
            exit: 0,
        }
    }
}

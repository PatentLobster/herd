//! The git layer: every call is `git --no-optional-locks -C <dir> ...` with a time limit and a
//! typed result. A failed call is never read as "nothing found".

pub mod fsprobe;
pub mod refs;
pub mod stash;
pub mod status;
pub mod worktree;

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::error::{Code, Error, Result};
use crate::exec::{self, Output};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// Variables that would point git at another repository than the one named with `-C`.
const SCRUB: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

#[derive(Debug, Clone)]
pub struct Git {
    program: String,
}

impl Default for Git {
    fn default() -> Self {
        Git::new()
    }
}

impl Git {
    pub fn new() -> Git {
        Git {
            program: "git".to_string(),
        }
    }

    /// Run git in `dir` with the default time limit.
    pub fn run<I, S>(&self, dir: &Path, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_timeout(dir, args, DEFAULT_TIMEOUT)
    }

    pub fn run_timeout<I, S>(&self, dir: &Path, args: I, timeout: Duration) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_env(dir, args, &[], timeout)
    }

    /// Run git with extra environment variables, set after the scrub. Used for a scratch index
    /// (`GIT_INDEX_FILE`), which must never be inherited from the caller.
    pub fn run_env<I, S>(
        &self,
        dir: &Path,
        args: I,
        env: &[(&str, &OsStr)],
        timeout: Duration,
    ) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = Command::new(&self.program);
        cmd.arg("--no-optional-locks").arg("-C").arg(dir).args(args);
        for v in SCRUB {
            cmd.env_remove(v);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        for (k, v) in env {
            cmd.env(k, v);
        }
        exec::run(&mut cmd, timeout)
    }

    /// Run git and fail with `git_failed` when it does not exit 0. Returns trimmed stdout.
    pub fn must<I, S>(&self, dir: &Path, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<std::ffi::OsString> = args
            .into_iter()
            .map(|a| a.as_ref().to_os_string())
            .collect();
        let out = self.run(dir, &args);
        if out.ok() {
            Ok(out.text())
        } else {
            let shown: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            Err(Error::new(
                Code::GitFailed,
                format!(
                    "git {} ({}): {}",
                    shown.join(" "),
                    dir.display(),
                    out.err_text()
                ),
            ))
        }
    }
}

/// A yes/no fact that may be unreadable. Unknown never reads as "no".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Yes,
    No,
    Unknown,
}

impl Tri {
    pub fn from_bool(b: bool) -> Tri {
        if b {
            Tri::Yes
        } else {
            Tri::No
        }
    }

    pub fn as_option(self) -> Option<bool> {
        match self {
            Tri::Yes => Some(true),
            Tri::No => Some(false),
            Tri::Unknown => None,
        }
    }
}

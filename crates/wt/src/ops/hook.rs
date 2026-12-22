//! `wt hook create` and `wt hook remove`: the Claude Code `WorktreeCreate` and `WorktreeRemove`
//! hooks. Each reads one JSON object on stdin.
//!
//! `create` prints the worktree path as the last stdout line; everything else goes to stderr.
//! Any failure exits non-zero, and the harness then fails the worktree creation.
//! `remove` goes through the same checked removal as `wt rm`: v1 ran a plain
//! `git worktree remove`, which deleted ignored files worth keeping and could drop commits that
//! were on no branch. When the worktree is kept, it says so on stderr and exits 1.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::SoftSignals;
use crate::error::{Code, Error, Result};
use crate::git::refs;
use crate::git::Tri;
use crate::ops::{new, removal, App, Outcome};
use crate::repo::{self, Repo};
use crate::safety::{self, RemoveOpts};
use crate::state::epoch;

/// Largest hook payload that is read.
pub const MAX_PAYLOAD: usize = 1024 * 1024;

fn payload(stdin: &[u8]) -> Result<Value> {
    let v: Value = serde_json::from_slice(stdin).map_err(|e| {
        Error::new(
            Code::Failed,
            format!("the hook payload on stdin is not JSON: {e}"),
        )
    })?;
    if !v.is_object() {
        return Err(Error::new(
            Code::Failed,
            "the hook payload on stdin is not a JSON object",
        ));
    }
    Ok(v)
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The name is used as the branch name when it contains `/`, is an existing local branch
/// or matches one of `branch.hook_passthrough`; otherwise `branch.hook_prefix` goes in front.
pub fn branch_for(app: &App, repo: &Repo, name: &str) -> String {
    let existing = !name.starts_with('-')
        && refs::ref_exists(&app.git, &repo.path, &format!("refs/heads/{name}")) == Tri::Yes;
    if name.contains('/') || existing || app.cfg.hook_passthrough.iter().any(|re| re.is_match(name))
    {
        name.to_string()
    } else {
        format!("{}{name}", app.cfg.hook_prefix)
    }
}

pub fn create(app: &mut App, stdin: &[u8]) -> Result<Outcome> {
    let data = payload(stdin)?;
    let name = text(&data, "name")
        .map(String::from)
        .unwrap_or_else(|| format!("wt-{}", epoch(app.now)));
    let cwd = text(&data, "cwd")
        .map(PathBuf::from)
        .unwrap_or_else(|| app.cwd.clone());
    let repo = Repo::at(repo::main_of(&app.git, &cwd)?);
    safety::gate_parent(&app.cfg, &repo)?;
    let _lock = app.state()?.lock_repo(&repo, app.lock_wait)?;
    let branch = branch_for(app, &repo, &name);
    // Through `new`, with a fetch.
    let made = new::create(app, &repo, &branch, None, true, false)?;
    Ok(Outcome::ok(
        format!("{}\n", made.path.display()),
        made.to_json(),
    ))
}

pub fn remove(app: &mut App, stdin: &[u8]) -> Result<Outcome> {
    let data = payload(stdin)?;
    // Nothing named, or already gone.
    let Some(given) = text(&data, "worktree_path").map(Path::new) else {
        return Ok(Outcome::ok(String::new(), Value::Null));
    };
    if !given.is_absolute() || !given.exists() {
        return Ok(Outcome::ok(String::new(), Value::Null));
    }
    let kept = |e: Error| {
        // The harness keeps the worktree when the hook fails. Exit 1, whatever the reason.
        let mut out = Error::new(
            Code::Failed,
            format!("kept {}: {}", given.display(), e.message),
        );
        out.hint = e.hint;
        out
    };
    let repo = Repo::at(repo::main_of(&app.git, given).map_err(kept)?);
    safety::gate_parent(&app.cfg, &repo).map_err(kept)?;
    let _lock = app
        .state()
        .and_then(|s| s.lock_repo(&repo, app.lock_wait))
        .map_err(kept)?;
    let (all, w, row) = removal::inspect_now(app, &repo, given).map_err(kept)?;
    let opts = RemoveOpts {
        force: false,
        reason: None,
        soft_block: app.cfg.rm_soft_signals == SoftSignals::Block,
    };
    // The log says where the removal came from.
    removal::execute(
        app,
        &removal::Request {
            repo: &repo,
            worktree: &w,
            all: &all,
            facts: &row.facts,
            opts: &opts,
            dry_run: false,
            via: Some("claude"),
        },
    )
    .map_err(kept)?;
    Ok(Outcome::ok(String::new(), Value::Null))
}

//! Carrying uncommitted work between a worktree and the parent (`--carry`), and the rescue
//! snapshot a forced removal takes first.
//!
//! The stash list is shared by every worktree of a repository. v1 used `git stash pop`, which
//! takes whatever is on top. Here the stash commit is recorded when it is made, and exactly that
//! commit is applied and dropped.

use std::ffi::OsStr;
use std::path::Path;

use crate::error::{Code, Error, Result};
use crate::git::{Git, DEFAULT_TIMEOUT};

fn top(git: &Git, dir: &Path) -> Option<String> {
    let out = git.run(dir, ["rev-parse", "-q", "--verify", "refs/stash"]);
    out.ok().then(|| out.text()).filter(|s| !s.is_empty())
}

/// `git stash push --include-untracked` in `dir`. Returns the stash commit, or None when there
/// was nothing to stash.
pub fn push(git: &Git, dir: &Path, message: &str) -> Result<Option<String>> {
    let before = top(git, dir);
    git.must(dir, ["stash", "push", "--include-untracked", "-m", message])?;
    let after = top(git, dir);
    Ok(if after == before { None } else { after })
}

/// The position of a stash commit in the shared list.
fn index_of(git: &Git, dir: &Path, commit: &str) -> Option<usize> {
    let out = git.run(dir, ["stash", "list", "--format=%H"]);
    if !out.ok() {
        return None;
    }
    out.text().lines().position(|l| l.trim() == commit)
}

/// Apply exactly `commit` in `dir` and drop it from the list. When it does not apply cleanly the
/// entry stays in the list and the error names it.
pub fn apply_and_drop(git: &Git, dir: &Path, commit: &str) -> std::result::Result<(), String> {
    let out = git.run(dir, ["stash", "apply", commit]);
    if !out.ok() {
        let why: String = out.err_text().chars().take(200).collect();
        return Err(format!(
            "the carried changes did not apply cleanly; they are still in the stash as {} ({why})",
            &commit[..commit.len().min(10)]
        ));
    }
    if let Some(i) = index_of(git, dir, commit) {
        let name = format!("stash@{{{i}}}");
        let drop = git.run(dir, ["stash", "drop", "-q", name.as_str()]);
        if !drop.ok() {
            return Err(format!(
                "the carried changes were applied, but the stash entry {name} could not be dropped ({})",
                drop.err_text()
            ));
        }
    }
    Ok(())
}

/// A commit that holds the worktree as it is now: every tracked change and every untracked file
/// that is not ignored, with HEAD as its parent. Built through a scratch index, so neither the
/// worktree, its real index nor the shared stash list is touched. Ignored files are not in it.
pub fn snapshot_commit(
    git: &Git,
    worktree: &Path,
    scratch_index: &Path,
    message: &str,
) -> Result<String> {
    let env: [(&str, &OsStr); 1] = [("GIT_INDEX_FILE", scratch_index.as_os_str())];
    let step = |args: &[&str]| -> Result<String> {
        let out = git.run_env(worktree, args, &env, DEFAULT_TIMEOUT);
        if out.ok() {
            Ok(out.text())
        } else {
            Err(Error::new(
                Code::GitFailed,
                format!(
                    "snapshot: git {} failed: {}",
                    args.join(" "),
                    out.err_text()
                ),
            ))
        }
    };
    step(&["read-tree", "HEAD"])?;
    step(&["add", "-A", "--", "."])?;
    let tree = step(&["write-tree"])?;
    let out = git.run(
        worktree,
        [
            "-c",
            "user.name=wt rescue",
            "-c",
            "user.email=wt@localhost",
            "commit-tree",
            tree.as_str(),
            "-p",
            "HEAD",
            "-m",
            message,
        ],
    );
    let commit = out.text();
    if !out.ok() || commit.is_empty() {
        return Err(Error::new(
            Code::GitFailed,
            format!("snapshot: git commit-tree failed: {}", out.err_text()),
        ));
    }
    Ok(commit)
}

/// Create `refs/wt/rescue/<name>` at `commit`; `-2`, `-3` and so on when the name is taken.
pub fn rescue_ref(git: &Git, repo: &Path, name: &str, commit: &str) -> Result<String> {
    for n in 1..50 {
        let full = if n == 1 {
            format!("refs/wt/rescue/{name}")
        } else {
            format!("refs/wt/rescue/{name}-{n}")
        };
        // An empty old value means "the ref must not exist yet".
        let out = git.run(repo, ["update-ref", full.as_str(), commit, ""]);
        if out.ok() {
            return Ok(full);
        }
    }
    Err(Error::new(
        Code::GitFailed,
        format!(
            "could not create a rescue ref for {commit} in {}",
            repo.display()
        ),
    ))
}

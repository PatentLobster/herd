//! `wt promote WORKTREE [--carry]` and `wt promote REPO BRANCH [--carry]`.
//!
//! Checks a worktree's branch out in the parent folder, for a tool that is bound to that
//! folder. The worktree is left on a detached HEAD until `wt demote`. One promoted branch per
//! repo, recorded in a marker file in the state folder.

use serde_json::json;

use crate::error::{Code, Error, Result};
use crate::git::refs::{self, GitRefs};
use crate::git::{stash, status, Tri};
use crate::ops::{removal, target, App, Outcome};
use crate::paths;
use crate::safety;
use crate::state::{Marker, Promoted};

pub const USAGE: &str = "usage: wt promote WORKTREE|REPO BRANCH [--carry] [--dry-run]";

#[derive(Debug, Clone, Default)]
pub struct PromoteArgs {
    pub target: Vec<String>,
    pub carry: bool,
    pub dry_run: bool,
}

pub fn run(app: &mut App, args: &PromoteArgs) -> Result<Outcome> {
    let t = target::resolve(app, &args.target, USAGE)?;
    let repo = t.repo.clone();
    safety::gate_parent(&app.cfg, &repo)?;
    let _lock = app.state()?.lock_repo(&repo, app.lock_wait)?;
    let state = app.state()?;
    let main = refs::default_branch(
        &app.cfg,
        &repo.name,
        &GitRefs {
            git: &app.git,
            repo: &repo.path,
        },
    );
    // One promoted branch per repo; a marker of another repo with the same folder name
    // is not overwritten.
    match state.marker(&repo) {
        Marker::None => {}
        Marker::Mine(p) => {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "{} already has {} promoted. Run `wt demote {}` first.",
                    repo.name, p.branch, repo.name
                ),
            ))
        }
        Marker::Other(path) => {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "the marker {} belongs to another repo with the same folder name ({path})",
                    state.marker_path(&repo).display()
                ),
            )
            .hint("demote that repo first"))
        }
        Marker::Corrupt => {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "the marker {} cannot be read; look at it before promoting again",
                    state.marker_path(&repo).display()
                ),
            ))
        }
    }
    let Some(cur) = refs::current_branch(&app.git, &repo.path) else {
        return Err(Error::new(
            Code::GitFailed,
            format!(
                "could not read the current branch of {}",
                repo.path.display()
            ),
        ));
    };
    if cur != main {
        let on = if cur.is_empty() {
            "a detached HEAD"
        } else {
            cur.as_str()
        };
        return Err(Error::new(
            Code::Conflict,
            format!(
                "{} is on {on}, not {main}. Run `wt main {} --apply` first.",
                repo.path.display(),
                repo.name
            ),
        ));
    }
    // Tracked changes in the parent. Untracked files are allowed.
    let Some(parent_dirty) = status::dirty(
        &app.git,
        &repo.path,
        &app.cfg.regenerable_names,
        &app.cfg.regenerable_suffixes,
    ) else {
        return Err(Error::new(
            Code::Unverified,
            format!("could not read the status of {}", repo.path.display()),
        ));
    };
    if !parent_dirty.tracked.is_empty() {
        return Err(Error::new(
            Code::Unsaved,
            format!(
                "{} has {} uncommitted changes; commit or stash them first.",
                repo.path.display(),
                parent_dirty.tracked.len()
            ),
        ));
    }
    let Some(branch) = t.branch.clone().filter(|b| !b.is_empty()) else {
        return Err(Error::new(
            Code::Conflict,
            "that worktree has no branch (detached HEAD); create one in it first",
        ));
    };
    if branch == main {
        return Err(Error::new(
            Code::Conflict,
            format!("{branch} is the default branch; the parent is already on it"),
        ));
    }
    if branch.starts_with('-') {
        return Err(Error::new(
            Code::NameNotAllowed,
            format!("{branch:?} is not a usable branch name"),
        ));
    }
    let mut carried: Option<String> = None;
    let mut wt_path = None;
    if let Some(w) = &t.worktree {
        if w.prunable.is_some() || !w.path.exists() {
            return Err(Error::new(
                Code::NotFound,
                format!(
                    "the folder of {} is gone; run `wt clean` first",
                    w.path.display()
                ),
            ));
        }
        let path = safety::gate_linked_worktree(&app.cfg, &repo, &w.path)?;
        // Another session working in that worktree would commit onto a detached HEAD.
        let row = removal::vet_detach(app, &repo, &path, "promoting")?;
        let unsaved = row.facts.tracked.unwrap_or(0) + row.facts.untracked.unwrap_or(0);
        if unsaved > 0 && !args.carry {
            return Err(Error::new(
                Code::Unsaved,
                format!(
                    "{} has uncommitted work. Commit it, or pass --carry to bring it along.",
                    path.display()
                ),
            ));
        }
        if args.dry_run {
            app.say(format!(
                "would check out {branch} in {} and detach {}",
                repo.path.display(),
                path.display()
            ));
            return Ok(Outcome::ok(
                String::new(),
                json!({"repo": repo.name, "branch": branch, "worktree": path, "parent_branch": main,
                       "carried": unsaved > 0, "dry_run": true}),
            ));
        }
        if unsaved > 0 {
            carried = stash::push(&app.git, &path, &format!("wt promote {branch}"))?;
            if let Some(c) = &carried {
                app.log(
                    "stash",
                    &[
                        ("repo", json!(repo.name)),
                        ("branch", json!(branch)),
                        ("commit", json!(c)),
                        ("from", json!(path)),
                        ("for", json!("promote")),
                    ],
                );
            }
        }
        let restore = |app: &mut App, carried: &Option<String>| {
            if let Some(c) = carried {
                if let Err(e) = stash::apply_and_drop(&app.git, &path, c) {
                    app.warn("carry", e);
                }
            }
        };
        let det = app.git.run(&path, ["switch", "--detach"]);
        if !det.ok() {
            restore(app, &carried);
            return Err(Error::new(
                Code::GitFailed,
                format!("could not detach {}: {}", path.display(), det.err_text()),
            ));
        }
        let sw = app.git.run(&repo.path, ["switch", branch.as_str()]);
        if !sw.ok() {
            let back = app.git.run(&path, ["switch", branch.as_str()]);
            if !back.ok() {
                app.warn(
                    "reattach",
                    format!(
                        "could not put {} back on {branch}: {}",
                        path.display(),
                        back.err_text()
                    ),
                );
            }
            restore(app, &carried);
            return Err(Error::new(
                Code::GitFailed,
                format!(
                    "could not check out {branch} in {}: {}",
                    repo.path.display(),
                    sw.err_text()
                ),
            ));
        }
        wt_path = Some(path);
    } else {
        // A branch with no worktree. It must exist, locally or on the remote.
        let local = refs::ref_exists(&app.git, &repo.path, &format!("refs/heads/{branch}"));
        let remote = refs::ref_exists(
            &app.git,
            &repo.path,
            &format!("refs/remotes/{}/{branch}", app.cfg.remote),
        );
        if local != Tri::Yes && remote != Tri::Yes {
            return Err(Error::new(
                Code::NotFound,
                format!("no worktree and no branch called {branch} in {}", repo.name),
            ));
        }
        if args.dry_run {
            app.say(format!(
                "would check out {branch} in {}",
                repo.path.display()
            ));
            return Ok(Outcome::ok(
                String::new(),
                json!({"repo": repo.name, "branch": branch, "worktree": null, "parent_branch": main,
                       "carried": false, "dry_run": true}),
            ));
        }
        let sw = app.git.run(&repo.path, ["switch", branch.as_str()]);
        if !sw.ok() {
            return Err(Error::new(
                Code::GitFailed,
                format!(
                    "could not check out {branch} in {}: {}",
                    repo.path.display(),
                    sw.err_text()
                ),
            ));
        }
    }
    // Apply exactly the commit that was stashed, not whatever is on top of the shared list.
    let mut carry_left = None;
    if let Some(c) = &carried {
        if let Err(e) = stash::apply_and_drop(&app.git, &repo.path, c) {
            app.warn("carry", e);
            carry_left = Some(c.clone());
        }
    }
    let wt_text = wt_path.as_ref().map(|p| p.to_string_lossy().into_owned());
    state.write_marker(
        &repo,
        &Promoted {
            branch: branch.clone(),
            worktree: wt_text.clone(),
            main: Some(main.clone()),
            stash: carry_left,
        },
    )?;
    app.log(
        "promote",
        &[
            ("repo", json!(repo.name)),
            ("branch", json!(branch)),
            ("worktree", json!(wt_text)),
            ("carried", json!(carried.is_some())),
        ],
    );
    let mut line = format!("{} is now on {branch}.", repo.path.display());
    if let Some(p) = &wt_path {
        line.push_str(&format!(
            " {} is detached until `wt demote {}`.",
            paths::tilde(p, app.cfg.home.as_deref()),
            repo.name
        ));
    }
    app.say(line);
    Ok(Outcome::ok(
        String::new(),
        json!({"repo": repo.name, "branch": branch, "worktree": wt_text, "parent_branch": branch,
               "carried": carried.is_some()}),
    ))
}

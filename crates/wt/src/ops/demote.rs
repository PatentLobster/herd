//! `wt demote [REPO] [--carry]`: undo `wt promote`. The parent goes back to its
//! default branch and the branch goes back into its worktree (a new one when the old one is
//! gone).

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::error::{Code, Error, Result};
use crate::git::refs::{self, GitRefs};
use crate::git::{stash, status, worktree, Tri};
use crate::ops::{new, target, App, Outcome};
use crate::repo;
use crate::safety;
use crate::state::Marker;

#[derive(Debug, Clone, Default)]
pub struct DemoteArgs {
    /// Defaults to `.`.
    pub repo: Option<String>,
    pub carry: bool,
    pub dry_run: bool,
}

pub fn run(app: &mut App, args: &DemoteArgs) -> Result<Outcome> {
    let repo = repo::resolve(
        &app.cfg,
        &app.git,
        args.repo.as_deref().unwrap_or("."),
        &app.cwd,
    )?;
    safety::gate_parent(&app.cfg, &repo)?;
    let _lock = app.state()?.lock_repo(&repo, app.lock_wait)?;
    let state = app.state()?;
    let marker = match state.marker(&repo) {
        Marker::Mine(p) => p,
        Marker::None => {
            return Err(Error::new(
                Code::Conflict,
                format!(
                "{} has nothing promoted. To put it back on its default branch: wt main {} --apply",
                repo.name, repo.name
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
            ))
        }
        Marker::Corrupt => {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "the marker {} cannot be read",
                    state.marker_path(&repo).display()
                ),
            ))
        }
    };
    let branch = marker.branch.clone();
    let main = marker.main.clone().unwrap_or_else(|| {
        refs::default_branch(
            &app.cfg,
            &repo.name,
            &GitRefs {
                git: &app.git,
                repo: &repo.path,
            },
        )
    });
    if branch.starts_with('-') || main.starts_with('-') || main.is_empty() {
        return Err(Error::new(
            Code::Conflict,
            "the marker names a branch that cannot be used",
        ));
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
    // The marker is trusted only when the parent agrees with it. A parent that is
    // already back on its default branch (someone switched by hand) is finished from there; any
    // other branch is refused.
    let parent_already_back = cur == main;
    if !parent_already_back && cur != branch {
        let on = if cur.is_empty() {
            "a detached HEAD"
        } else {
            cur.as_str()
        };
        return Err(Error::new(
            Code::Conflict,
            format!(
                "{} is on {on}, but the marker says {branch} was promoted",
                repo.path.display()
            ),
        )
        .hint(format!(
            "switch the parent to {branch} or {main} and run `wt demote {}` again",
            repo.name
        )));
    }
    // The recorded worktree: still there, still a linked worktree of this repo, still detached.
    let all = worktree::list(&app.git, &repo.path)?;
    let recorded: Option<worktree::Worktree> = marker
        .worktree
        .as_deref()
        .map(Path::new)
        .filter(|p| p.exists())
        .and_then(|p| target::linked_at(app, &all, p).cloned())
        .filter(|w| w.prunable.is_none() && w.branch.is_none());
    if let Some(w) = &recorded {
        safety::gate_linked_worktree(&app.cfg, &repo, &w.path)?;
        // Commits made on the detached HEAD would be left to the reflog by the switch.
        if refs::is_ancestor(&app.git, &repo.path, &w.head, &branch) != Tri::Yes {
            match refs::contained_in_a_ref(&app.git, &repo.path, &w.head) {
                Tri::Yes => {}
                _ => {
                    return Err(Error::new(
                        Code::Unsaved,
                        format!(
                            "{} has commits on its detached HEAD that are on no branch; create a branch for them first",
                            w.path.display()
                        ),
                    ))
                }
            }
        }
    }
    // Uncommitted work in the parent belongs to the promoted branch.
    let mut carried: Option<String> = None;
    if !parent_already_back {
        let Some(dirty) = status::dirty(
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
        let unsaved = dirty.tracked.len() + dirty.untracked.len();
        if unsaved > 0 && !args.carry {
            return Err(Error::new(
                Code::Unsaved,
                format!(
                    "{} has uncommitted work on {branch}. Commit it, or pass --carry to move it into the worktree.",
                    repo.path.display()
                ),
            ));
        }
        if args.dry_run {
            app.say(format!(
                "would switch {} to {main} and put {branch} back into {}",
                repo.path.display(),
                recorded
                    .as_ref()
                    .map(|w| w.path.display().to_string())
                    .unwrap_or_else(|| "a new worktree".to_string())
            ));
            return Ok(Outcome::ok(
                String::new(),
                json!({"repo": repo.name, "branch": branch, "worktree": recorded.as_ref().map(|w| w.path.clone()),
                       "parent_branch": main, "carried": unsaved > 0, "dry_run": true}),
            ));
        }
        if unsaved > 0 {
            carried = stash::push(&app.git, &repo.path, &format!("wt demote {branch}"))?;
            if let Some(c) = &carried {
                app.log(
                    "stash",
                    &[
                        ("repo", json!(repo.name)),
                        ("branch", json!(branch)),
                        ("commit", json!(c)),
                        ("from", json!(repo.path)),
                        ("for", json!("demote")),
                    ],
                );
            }
        }
        // A failed switch must not leave the stash behind without a word.
        let sw = app.git.run(&repo.path, ["switch", main.as_str()]);
        if !sw.ok() {
            let mut msg = format!(
                "could not switch {} to {main}: {}",
                repo.path.display(),
                sw.err_text()
            );
            if let Some(c) = &carried {
                match stash::apply_and_drop(&app.git, &repo.path, c) {
                    Ok(()) => msg.push_str("; the uncommitted work was put back"),
                    Err(e) => msg.push_str(&format!("; {e}")),
                }
            }
            return Err(Error::new(Code::GitFailed, msg));
        }
    } else if args.dry_run {
        app.say(format!(
            "{} is already on {main}; would put {branch} back into its worktree and drop the marker",
            repo.path.display()
        ));
        return Ok(Outcome::ok(
            String::new(),
            json!({"repo": repo.name, "branch": branch, "worktree": recorded.as_ref().map(|w| w.path.clone()),
                   "parent_branch": main, "carried": false, "dry_run": true}),
        ));
    }
    // From here the parent is on its default branch. Anything that fails keeps the marker,
    // so `wt demote` can be run again.
    let keep_marker = |what: String, carried: &Option<String>| {
        let mut e = Error::new(Code::GitFailed, what);
        let mut hint = format!(
            "the parent is on {main} and the marker is kept; fix the cause and run `wt demote {}` again",
            repo.name
        );
        if let Some(c) = carried {
            hint.push_str(&format!(
                ". The uncommitted work is in the stash as {}",
                &c[..c.len().min(10)]
            ));
        }
        e = e.hint(hint);
        e
    };
    let wt_path: PathBuf = match &recorded {
        Some(w) => {
            let back = app.git.run(&w.path, ["switch", branch.as_str()]);
            if !back.ok() {
                return Err(keep_marker(
                    format!(
                        "could not re-attach {branch} in {}: {}",
                        w.path.display(),
                        back.err_text()
                    ),
                    &carried,
                ));
            }
            crate::paths::canon(&w.path)
        }
        // The recorded worktree is gone (or there never was one): a new one, without a
        // fetch, for the repo that was resolved above.
        None => match new::create(app, &repo, &branch, None, false, false) {
            Ok(made) => made.path,
            Err(e) => {
                return Err(keep_marker(
                    format!("could not open {branch} as a worktree: {}", e.message),
                    &carried,
                ))
            }
        },
    };
    // Exactly the stashed commit goes into the worktree.
    let mut carry_note = String::new();
    if let Some(c) = &carried {
        if let Err(e) = stash::apply_and_drop(&app.git, &wt_path, c) {
            app.warn("carry", e.clone());
            carry_note = format!(" {e}.");
        }
    }
    state.remove_marker(&repo)?;
    app.log(
        "demote",
        &[
            ("repo", json!(repo.name)),
            ("branch", json!(branch)),
            ("worktree", json!(wt_path)),
            ("carried", json!(carried.is_some())),
        ],
    );
    app.say(format!(
        "{} is back on {main}; {branch} is in {}.{carry_note}",
        repo.path.display(),
        wt_path.display()
    ));
    Ok(Outcome::ok(
        String::new(),
        json!({"repo": repo.name, "branch": branch, "worktree": wt_path, "parent_branch": main,
               "carried": carried.is_some()}),
    ))
}

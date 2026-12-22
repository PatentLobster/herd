//! The target of `rm`, `promote`: a worktree path, or REPO plus BRANCH or SLUG.

use std::path::{Path, PathBuf};

use crate::error::{Code, Error, Result};
use crate::git::worktree::{self, Worktree};
use crate::ops::App;
use crate::paths;
use crate::repo::{self, Repo};

#[derive(Debug, Clone)]
pub struct Target {
    pub repo: Repo,
    /// The linked worktree, when there is one.
    pub worktree: Option<Worktree>,
    /// The worktree's branch, or the name that was given when no worktree matched.
    pub branch: Option<String>,
}

fn absolute(app: &App, arg: &str) -> PathBuf {
    let p = paths::expand_tilde(arg, app.cfg.home.as_deref());
    if p.is_absolute() {
        p
    } else {
        app.cwd.join(p)
    }
}

/// Find the linked worktree at `path` in the worktree list of `repo`.
pub fn linked_at<'a>(app: &App, all: &'a [Worktree], path: &Path) -> Option<&'a Worktree> {
    let p = paths::canon(path);
    all.iter()
        .skip(1)
        .find(|w| paths::same(&paths::canon(&w.path), &p, app.cfg.fold_case))
}

pub fn resolve(app: &App, pos: &[String], usage: &str) -> Result<Target> {
    match pos {
        [one] => {
            let given = absolute(app, one);
            if given.exists() {
                let p = paths::canon(&given);
                let main = match repo::main_of(&app.git, &p) {
                    Ok(m) => m,
                    // git can't find a repository from the folder: its `.git` file is gone or
                    // broken. A parent may still have it registered (an interrupted removal).
                    Err(e) => return registered_elsewhere(app, &p).and_then(|t| t.ok_or(e)),
                };
                let repo = Repo::at(main);
                if paths::same(&p, &repo.path, app.cfg.fold_case) {
                    return Err(Error::new(
                        Code::OutsideRoots,
                        format!(
                            "{} is a parent checkout, not a linked worktree; wt never removes or detaches a parent",
                            p.display()
                        ),
                    ));
                }
                let all = worktree::list(&app.git, &repo.path)?;
                // It must be the worktree's own top folder.
                let Some(w) = linked_at(app, &all, &p) else {
                    return Err(Error::new(
                        Code::NotFound,
                        format!("{} is not the top folder of a linked worktree", p.display()),
                    ));
                };
                return Ok(Target {
                    repo,
                    branch: w.branch.clone(),
                    worktree: Some(w.clone()),
                });
            }
            // A folder that is gone can still be registered: look it up in every parent.
            if one.contains('/') {
                let p = paths::canon(&given);
                for repo in repo::parents(&app.cfg)? {
                    let all = worktree::list(&app.git, &repo.path)?;
                    if let Some(w) = linked_at(app, &all, &p) {
                        return Ok(Target {
                            repo,
                            branch: w.branch.clone(),
                            worktree: Some(w.clone()),
                        });
                    }
                }
                return Err(Error::new(
                    Code::NotFound,
                    format!("no such worktree: {}", p.display()),
                ));
            }
            Err(Error::usage(usage))
        }
        [repo_arg, key] => {
            let repo = repo::resolve(&app.cfg, &app.git, repo_arg, &app.cwd)?;
            let all = worktree::list(&app.git, &repo.path)?;
            let linked = all.get(1..).unwrap_or(&[]);
            let fold = app.cfg.fold_case;
            // A relative key that names an existing folder is a path.
            let as_path = app.cwd.join(key);
            let mut hit = None;
            if key.contains('/') && as_path.exists() {
                hit = worktree::find(
                    linked,
                    &as_path.to_string_lossy(),
                    &app.cfg.strip_prefixes,
                    fold,
                )?;
            }
            if hit.is_none() {
                hit = worktree::find(linked, key, &app.cfg.strip_prefixes, fold)?;
            }
            Ok(Target {
                branch: match hit {
                    Some(w) => w.branch.clone(),
                    None => Some(key.clone()),
                },
                worktree: hit.cloned(),
                repo,
            })
        }
        _ => Err(Error::usage(usage)),
    }
}

/// The registration of `p` in any parent, for a folder git can't find a repository from. None
/// when no parent has one; a folder under the worktrees root then gets its own words.
fn registered_elsewhere(app: &App, p: &Path) -> Result<Option<Target>> {
    for repo in repo::parents(&app.cfg)? {
        let all = worktree::list(&app.git, &repo.path)?;
        if let Some(w) = linked_at(app, &all, p) {
            return Ok(Some(Target {
                repo,
                branch: w.branch.clone(),
                worktree: Some(w.clone()),
            }));
        }
    }
    let under_root = app.cfg.worktrees.as_deref().is_some_and(|r| {
        paths::under(p, r, app.cfg.fold_case) && !paths::same(p, r, app.cfg.fold_case)
    });
    if under_root {
        return Err(Error::new(
            Code::NotFound,
            format!(
                "{} is not a worktree git knows: no repository has it registered (a removal that stopped halfway leaves such a folder)",
                p.display()
            ),
        )
        .hint(format!(
            "nothing in it is tracked by git; look inside, then delete it by hand with rm -r {}",
            p.display()
        )));
    }
    Ok(None)
}

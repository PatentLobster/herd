//! `wt port [WORKTREE | REPO BRANCH|SLUG] [--export]`: the worktree's port (`crate::port`).

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::error::{Code, Error, Result};
use crate::git::worktree;
use crate::ops::target;
use crate::ops::{App, Outcome};
use crate::paths;
use crate::port;
use crate::repo::{self, Repo};

/// Ports for `wanted`, from the record in the state folder (`crate::port::give`). Each worktree
/// this call moves off its hashed port is a `port_moved` warning. When the record can't be used,
/// the hashed ports and a `port_record` warning.
pub fn give(app: &mut App, wanted: &[port::Wanted]) -> Vec<port::Given> {
    let res = app
        .state()
        .map_err(|e| e.message)
        .and_then(|s| port::give(&s.dir, wanted).map(|g| (g, s.dir.join(port::FILE))));
    match res {
        Ok((given, file)) => {
            for (g, (_, path)) in given.iter().zip(wanted) {
                if let Some(holder) = &g.moved_now {
                    app.warn(
                        "port_moved",
                        format!(
                            "port {} is taken by {}; {} hashes to it too, so it gets {}, kept in {}",
                            g.hashed,
                            holder.display(),
                            path.display(),
                            g.port,
                            file.display()
                        ),
                    );
                }
            }
            given
        }
        Err(why) => {
            app.warn(
                "port_record",
                format!("{why}; ports are not checked against other worktrees"),
            );
            wanted
                .iter()
                .map(|(r, p)| {
                    let n = port::of(r, p);
                    port::Given {
                        port: n,
                        hashed: n,
                        moved_now: None,
                    }
                })
                .collect()
        }
    }
}

/// The port of the worktree at `path` of `repo`, given with the repo's other linked worktrees,
/// so a clash among them is found. `newcomer`: the worktree was made just now, so the others
/// are recorded first, each at its hashed port where it can be: a dev server of one may run on
/// that port already, and the newcomer takes the next free one.
pub fn of_worktree(app: &mut App, repo: &Repo, path: &Path, newcomer: bool) -> port::Given {
    let path = paths::canon(path);
    let mut wanted: Vec<port::Wanted> = worktree::list(&app.git, &repo.path)
        .map(|all| {
            all.into_iter()
                .skip(1)
                .filter(|w| w.path.is_dir())
                .map(|w| (repo.name.clone(), paths::canon(&w.path)))
                .collect()
        })
        .unwrap_or_default();
    if newcomer {
        let others: Vec<port::Wanted> =
            wanted.iter().filter(|(_, p)| p != &path).cloned().collect();
        if !others.is_empty() {
            give(app, &others);
        }
    }
    let at = match wanted.iter().position(|(_, p)| p == &path) {
        Some(i) => i,
        None => {
            wanted.push((repo.name.clone(), path.clone()));
            wanted.len() - 1
        }
    };
    give(app, &wanted).swap_remove(at)
}

/// `port` and, when another worktree had the hashed port first, `port_hashed`.
pub fn stamp(v: &mut serde_json::Value, g: &port::Given) {
    v["port"] = json!(g.port);
    if g.port != g.hashed {
        v["port_hashed"] = json!(g.hashed);
    }
}

pub const USAGE: &str = "usage: wt port [WORKTREE | REPO BRANCH|SLUG] [--export]";

/// The linked worktree that holds `dir`: its repo, branch and top folder.
fn holding(app: &App, dir: &Path) -> Result<(Repo, Option<String>, PathBuf)> {
    let out = app.git.run(dir, ["rev-parse", "--show-toplevel"]);
    let top = out.text();
    if !out.ok() || top.is_empty() {
        return Err(Error::new(
            Code::NotFound,
            format!("{} is not inside a git worktree", dir.display()),
        )
        .hint("name one: wt port REPO BRANCH"));
    }
    let top = paths::canon(Path::new(&top));
    let repo = Repo::at(repo::main_of(&app.git, &top)?);
    if paths::same(&top, &repo.path, app.cfg.fold_case) {
        return Err(Error::new(
            Code::NotFound,
            format!(
                "{} is a parent checkout; a port belongs to a linked worktree",
                top.display()
            ),
        )
        .hint("name one: wt port REPO BRANCH"));
    }
    let all = worktree::list(&app.git, &repo.path)?;
    let Some(w) = target::linked_at(app, &all, &top) else {
        return Err(Error::new(
            Code::NotFound,
            format!("{} is not a linked worktree", top.display()),
        ));
    };
    Ok((repo, w.branch.clone(), top))
}

pub fn run(app: &mut App, pos: &[String], export: bool) -> Result<Outcome> {
    let (repo, branch, path) = match pos {
        [] => {
            let cwd = app.cwd.clone();
            holding(app, &cwd)?
        }
        [one] => {
            let p = paths::expand_tilde(one, app.cfg.home.as_deref());
            let p = if p.is_absolute() { p } else { app.cwd.join(p) };
            if !p.is_dir() {
                return Err(Error::usage(USAGE));
            }
            holding(app, &p)?
        }
        [_, key] => {
            let t = target::resolve(app, pos, USAGE)?;
            let Some(w) = t.worktree else {
                return Err(Error::new(Code::NotFound, format!("no worktree for {key}")));
            };
            (t.repo, w.branch, paths::canon(&w.path))
        }
        _ => return Err(Error::usage(USAGE)),
    };
    let g = of_worktree(app, &repo, &path, false);
    let n = g.port;
    let text = if export {
        format!("export {}={n}\n", port::ENV)
    } else {
        format!("{n}\n")
    };
    let mut result =
        json!({"repo": repo.name, "branch": branch, "path": path, "port": n, "env": port::ENV});
    stamp(&mut result, &g);
    Ok(Outcome::ok(text, result))
}

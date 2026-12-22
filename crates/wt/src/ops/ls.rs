//! `wt ls [REPO...] [--json] [--offline]`, and the inventory `clean` shares.

use serde_json::{json, Value};

use crate::error::Result;
use crate::git::refs::{self, GitRefs};
use crate::git::worktree::{self, Worktree};
use crate::inuse::Snapshot;
use crate::inventory::{self, Inspector, Row};
use crate::ops::{App, Outcome};
use crate::pr::{self, PrMap};
use crate::repo::{self, Repo};

/// What is needed to inspect a worktree of one repo.
pub struct RepoCtx {
    pub repo: Repo,
    pub default: String,
    pub base: String,
    pub prs: PrMap,
    pub has_remote: bool,
}

pub struct Inventory {
    pub rows: Vec<Row>,
    pub repos: Vec<RepoCtx>,
    pub snap: Snapshot,
}

/// The named repos, or every parent when none is named.
pub fn resolve_repos(app: &App, repo_args: &[String]) -> Result<Vec<Repo>> {
    if repo_args.is_empty() {
        return repo::parents(&app.cfg);
    }
    let mut v: Vec<Repo> = Vec::new();
    for a in repo_args {
        let r = repo::resolve(&app.cfg, &app.git, a, &app.cwd)?;
        if !v.contains(&r) {
            v.push(r);
        }
    }
    Ok(v)
}

/// Default branch, base ref and (with `with_prs`) the PR map of one repo. The PR lookup is
/// optional and fails soft: a note on stderr, an empty map.
pub fn repo_ctx(app: &mut App, repo: &Repo, offline: bool, with_prs: bool) -> RepoCtx {
    let prs = if with_prs {
        let mut notes = Vec::new();
        let prs = pr::prs(
            &app.cfg,
            &app.git,
            repo,
            offline || app.cfg.offline,
            app.now,
            &mut notes,
        );
        for n in notes {
            app.warn("pr_lookup", n);
        }
        prs
    } else {
        PrMap::new()
    };
    let default = refs::default_branch(
        &app.cfg,
        &repo.name,
        &GitRefs {
            git: &app.git,
            repo: &repo.path,
        },
    );
    let base = refs::base_ref(&app.cfg, &app.git, &repo.path, &default);
    let has_remote = refs::remote_url(&app.git, &repo.path, &app.cfg.remote).is_some();
    RepoCtx {
        repo: repo.clone(),
        default,
        base,
        prs,
        has_remote,
    }
}

/// Gather the facts of one linked worktree against a snapshot and classify it.
pub fn inspect(app: &App, ctx: &RepoCtx, snap: &Snapshot, w: &Worktree) -> Row {
    Inspector {
        cfg: &app.cfg,
        git: &app.git,
        snap,
        now: app.now,
        has_remote: ctx.has_remote,
    }
    .inspect(&ctx.repo, w, &ctx.default, &ctx.base, &ctx.prs)
}

/// The full inventory of the given repos. Repos without a linked worktree are skipped.
pub fn inventory(app: &mut App, repos: Vec<Repo>, offline: bool) -> Result<Inventory> {
    let mut listed = Vec::new();
    for repo in repos {
        let all = worktree::list(&app.git, &repo.path)?;
        if all.len() >= 2 {
            listed.push((repo, all));
        }
    }
    if listed.is_empty() {
        return Ok(Inventory {
            rows: Vec::new(),
            repos: Vec::new(),
            snap: Snapshot::default(),
        });
    }
    let snap = app.gather();
    let mut rows = Vec::new();
    let mut ctxs = Vec::new();
    for (repo, all) in &listed {
        let ctx = repo_ctx(app, repo, offline, true);
        for w in &all[1..] {
            rows.push(inspect(app, &ctx, &snap, w));
        }
        ctxs.push(ctx);
    }
    Ok(Inventory {
        rows,
        repos: ctxs,
        snap,
    })
}

pub fn rows(app: &mut App, repo_args: &[String], offline: bool) -> Result<Vec<Row>> {
    let repos = resolve_repos(app, repo_args)?;
    Ok(inventory(app, repos, offline)?.rows)
}

/// The rows as JSON, each with the port `wt` gives it (`crate::ops::port::give`).
pub fn rows_json(app: &mut App, rows: &[Row]) -> Vec<Value> {
    // Looked at once: a folder that goes in between must not shift the ports to other rows.
    let there: Vec<bool> = rows.iter().map(|r| r.path.is_dir()).collect();
    let wanted: Vec<crate::port::Wanted> = rows
        .iter()
        .zip(&there)
        .filter(|(_, t)| **t)
        .map(|(r, _)| (r.repo.clone(), r.path.clone()))
        .collect();
    let given = crate::ops::port::give(app, &wanted);
    let mut given = given.into_iter();
    rows.iter()
        .zip(&there)
        .map(|(r, t)| {
            let mut v = r.to_json();
            if *t {
                if let Some(g) = given.next() {
                    crate::ops::port::stamp(&mut v, &g);
                }
            }
            v
        })
        .collect()
}

pub fn run(app: &mut App, repo_args: &[String], offline: bool) -> Result<Outcome> {
    let rows = rows(app, repo_args, offline)?;
    let text = inventory::table(&rows, &app.cfg);
    let json_rows = rows_json(app, &rows);
    Ok(Outcome::ok(text, json!({ "rows": json_rows })))
}

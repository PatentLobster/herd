//! `wt clean [--apply] [--repo R]... [--json]`.
//!
//! A dry run unless `--apply`. With `--apply`: registrations of folders that are gone are
//! pruned, REMOVE rows go through the checked removal (never forced), MOVE rows are moved under
//! the worktrees root, and empty container folders are tidied. KEEP rows are not touched. No
//! branch, tag, stash or remote is ever deleted, and no parent is ever touched.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{Code, Error, Result};
use crate::git::worktree::{self, Worktree};
use crate::inventory::{self, short, Action, Row};
use crate::ops::ls::{self, RepoCtx};
use crate::ops::{removal, App, Outcome};
use crate::paths;
use crate::repo::{self, Repo};
use crate::safety::{self, RemoveOpts};
use crate::slug;

#[derive(Debug, Clone, Default)]
pub struct CleanArgs {
    pub apply: bool,
    pub repos: Vec<String>,
    pub offline: bool,
}

/// What `--apply` did with one row.
#[derive(Debug, Clone, Default)]
struct Done {
    /// `pruned`, `removed`, `moved`, `failed`, `skipped` or `kept`.
    result: &'static str,
    to: Option<PathBuf>,
    error: Option<String>,
}

fn done(result: &'static str) -> Done {
    Done {
        result,
        ..Done::default()
    }
}

fn failed(message: impl Into<String>) -> Done {
    Done {
        result: "failed",
        error: Some(message.into()),
        ..Done::default()
    }
}

fn skipped(message: impl Into<String>) -> Done {
    Done {
        result: "skipped",
        error: Some(message.into()),
        ..Done::default()
    }
}

fn find<'a>(app: &App, all: &'a [Worktree], path: &Path) -> Option<&'a Worktree> {
    all.iter()
        .skip(1)
        .find(|w| paths::same(&paths::canon(&w.path), path, app.cfg.fold_case))
}

/// Keep `--resume` working after a move: the harness files transcripts by start folder, so
/// the new folder's name is linked to the old one. Only for a harness with `resume_links`, and
/// only inside that harness's own state folder.
fn resume_links(app: &mut App, old: &Path, new: &Path) {
    let encode = |p: &Path| -> String {
        p.to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    };
    let mut notes = Vec::new();
    for (name, h) in &app.cfg.harness {
        let (true, true, Some(dir), Some(pattern)) = (
            h.enabled,
            h.resume_links,
            h.state_dir.as_deref(),
            h.transcripts.as_deref(),
        ) else {
            continue;
        };
        // `projects/*/{session_id}.jsonl`: the folder before the first wildcard holds one
        // folder per start directory.
        let Some((prefix, _)) = pattern.split_once("/*/") else {
            continue;
        };
        if prefix.contains('*') || prefix.contains("..") || prefix.starts_with('/') {
            continue;
        }
        let projects = dir.join(prefix);
        let (a, b) = (projects.join(encode(old)), projects.join(encode(new)));
        if !a.is_dir() || b.symlink_metadata().is_ok() {
            continue;
        }
        let Some(target) = a.file_name() else {
            continue;
        };
        if let Err(e) = std::os::unix::fs::symlink(target, &b) {
            notes.push(format!(
                "could not link the {name} transcripts of {} to its new folder: {e}",
                old.display()
            ));
        }
    }
    for n in notes {
        app.warn("resume_link", n);
    }
}

/// Move one stray worktree under the worktrees root.
fn move_one(
    app: &mut App,
    repo: &Repo,
    w: &Worktree,
    all: &[Worktree],
    row: &Row,
) -> Result<PathBuf> {
    let from = safety::gate_removal(&app.cfg, repo, w, all)?;
    if !safety::in_movable_root(&app.cfg, &from) {
        return Err(Error::new(
            Code::OutsideRoots,
            format!(
                "{} is not in a folder wt may move worktrees out of",
                from.display()
            ),
        ));
    }
    let (_, worktrees) = app.cfg.roots()?;
    let folder = match &w.branch {
        Some(b) => slug::slug(b, &app.cfg.strip_prefixes),
        None => from
            .file_name()
            .map(|n| slug::slug(&n.to_string_lossy(), &[]))
            .unwrap_or_else(|| "wt".to_string()),
    };
    let dest = slug::dest_for(worktrees, &repo.name, &folder);
    let dest = safety::gate_create(&app.cfg, repo, &dest)?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            Error::new(
                Code::Failed,
                format!("cannot create {}: {e}", dir.display()),
            )
        })?;
    }
    if row.facts.locked.is_some() && row.facts.lock_stale {
        worktree::unlock(&app.git, &repo.path, &w.path)?;
        app.log(
            "unlock",
            &[
                ("repo", json!(repo.name)),
                ("path", json!(from)),
                ("why", json!("stale lock: its process is gone")),
                ("reason", json!(row.facts.locked)),
            ],
        );
    }
    worktree::move_to(&app.git, &repo.path, &w.path, &dest)?;
    app.log(
        "move",
        &[
            ("repo", json!(repo.name)),
            ("path", json!(from)),
            ("to", json!(dest)),
            ("branch", json!(w.branch)),
        ],
    );
    resume_links(app, &from, &dest);
    Ok(dest)
}

/// The folders `clean` may remove when they are empty: every folder directly under the
/// worktrees root, plus `clean.tidy_empty_dirs` with `{repos}`, `{worktrees}` and `{repo}` (each
/// parent) filled in. Never a root, never a parent, never outside the configured roots.
fn tidy_candidates(app: &App, parents: &[Repo]) -> Vec<PathBuf> {
    let Ok((repos, worktrees)) = app.cfg.roots() else {
        return Vec::new();
    };
    let fold = app.cfg.fold_case;
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(worktrees) {
        for e in rd.flatten() {
            out.push(e.path());
        }
    }
    for template in &app.cfg.tidy_empty_dirs {
        let base = template
            .replace("{repos}", &repos.to_string_lossy())
            .replace("{worktrees}", &worktrees.to_string_lossy());
        if base.contains("{repo}") {
            for p in parents {
                out.push(PathBuf::from(
                    base.replace("{repo}", &p.path.to_string_lossy()),
                ));
            }
        } else {
            out.push(PathBuf::from(base));
        }
    }
    out.retain(|d| {
        let Ok(meta) = std::fs::symlink_metadata(d) else {
            return false;
        };
        if !meta.file_type().is_dir() {
            return false;
        }
        let c = paths::canon(d);
        let inside = paths::under(&c, repos, fold)
            || paths::under(&c, worktrees, fold)
            || app.cfg.extra.iter().any(|e| paths::under(&c, e, fold));
        let is_root = paths::same(&c, repos, fold)
            || paths::same(&c, worktrees, fold)
            || app.cfg.extra.iter().any(|e| paths::same(&c, e, fold));
        let is_parent =
            c.join(".git").exists() || parents.iter().any(|p| paths::same(&c, &p.path, fold));
        inside && !is_root && !is_parent
    });
    out.sort();
    out.dedup();
    out
}

/// `rmdir` each candidate. It only succeeds on an empty folder; anything else stays.
fn tidy(app: &App, parents: &[Repo]) -> Vec<PathBuf> {
    tidy_candidates(app, parents)
        .into_iter()
        .filter(|d| std::fs::remove_dir(d).is_ok())
        .collect()
}

fn apply_repo(
    app: &mut App,
    ctx: &RepoCtx,
    rows: &[Row],
    snap: &mut crate::inuse::Snapshot,
    results: &mut [Done],
) -> Result<()> {
    let repo = &ctx.repo;
    let mine: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| paths::same(&r.repo_path, &repo.path, app.cfg.fold_case))
        .map(|(i, _)| i)
        .collect();
    if !mine.iter().any(|i| rows[*i].action != Action::Keep) {
        return Ok(());
    }
    safety::gate_parent(&app.cfg, repo)?;
    let _lock = app.state()?.lock_repo(repo, app.lock_wait)?;
    // `git worktree prune` works on the whole repo and reads a folder it cannot look at as
    // "gone". While one of this repo's worktree folders is unreadable, nothing is pruned.
    let unreadable = mine.iter().map(|i| &rows[*i]).find(|r| {
        r.facts
            .unknown
            .iter()
            .any(|u| u == inventory::UNREADABLE_FOLDER || u == inventory::GIT_FILE)
    });
    // Registrations of folders that are gone.
    if let Some(blocker) = unreadable {
        for i in mine.iter().filter(|i| rows[**i].action == Action::Prune) {
            results[*i] = skipped(format!(
                "not pruned: git can't read the worktree {} (its folder or its .git file), and pruning would drop its registration too",
                short(&blocker.path, &app.cfg)
            ));
        }
    } else if mine.iter().any(|i| rows[*i].action == Action::Prune) {
        // A gone worktree that was detached at a commit on no branch: keep that commit.
        for i in mine.iter().filter(|i| rows[**i].action == Action::Prune) {
            let row = &rows[*i];
            removal::rescue_gone_head(app, repo, &row.path, row.branch.as_deref(), &row.head);
        }
        let pruned = worktree::prune(&app.git, &repo.path);
        let after = worktree::list(&app.git, &repo.path)?;
        for i in mine.iter().filter(|i| rows[**i].action == Action::Prune) {
            let row = &rows[*i];
            results[*i] = if let Err(e) = &pruned {
                failed(e.message.clone())
            } else if find(app, &after, &row.path).is_some() {
                // git keeps a registration that is locked.
                skipped("still registered (locked?)")
            } else {
                app.log(
                    "prune",
                    &[("repo", json!(repo.name)), ("path", json!(row.path))],
                );
                done("pruned")
            };
        }
    }
    for i in &mine {
        let row = &rows[*i];
        if !matches!(row.action, Action::Remove | Action::Move) {
            continue;
        }
        // Nothing is taken from the listing. List again, read the live probes again,
        // gather the facts again, and act only when the verdict is still the same.
        let all = worktree::list(&app.git, &repo.path)?;
        let Some(w) = find(app, &all, &row.path).cloned() else {
            results[*i] = skipped("no longer registered");
            continue;
        };
        app.refresh(snap);
        let now = ls::inspect(app, ctx, snap, &w);
        if now.action != row.action {
            results[*i] = skipped(format!(
                "changed since the listing: now {} ({})",
                now.action.as_str(),
                now.why
            ));
            continue;
        }
        results[*i] = if row.action == Action::Remove {
            // Never forced: what git or the checks refuse stays.
            let opts = RemoveOpts {
                force: false,
                reason: None,
                soft_block: true,
            };
            let req = removal::Request {
                repo,
                worktree: &w,
                all: &all,
                facts: &now.facts,
                opts: &opts,
                dry_run: false,
                via: None,
            };
            match removal::execute(app, &req) {
                Ok(_) => done("removed"),
                Err(e) => failed(e.message),
            }
        } else {
            match move_one(app, repo, &w, &all, &now) {
                Ok(dest) => Done {
                    result: "moved",
                    to: Some(dest),
                    error: None,
                },
                Err(e) => failed(e.message),
            }
        };
    }
    if unreadable.is_none() {
        let _ = worktree::prune(&app.git, &repo.path);
    }
    Ok(())
}

pub fn run(app: &mut App, args: &CleanArgs) -> Result<Outcome> {
    let repos = ls::resolve_repos(app, &args.repos)?;
    // Nothing outside the configured roots is looked at, dry run or not.
    for r in &repos {
        safety::gate_parent(&app.cfg, r)?;
    }
    let mut inv = ls::inventory(app, repos, args.offline)?;
    let rows = std::mem::take(&mut inv.rows);
    let count = |a: Action| rows.iter().filter(|r| r.action == a).count();
    let counts = json!({
        "prune": count(Action::Prune),
        "remove": count(Action::Remove),
        "move": count(Action::Move),
        "keep": count(Action::Keep),
    });
    let mut text = inventory::table(&rows, &app.cfg);
    text.push_str(&format!(
        "\n{} worktrees: {} prune, {} remove, {} move, {} keep\n",
        rows.len(),
        count(Action::Prune),
        count(Action::Remove),
        count(Action::Move),
        count(Action::Keep)
    ));
    if !args.apply {
        let root = app
            .cfg
            .worktrees
            .as_deref()
            .map(|w| short(w, &app.cfg))
            .unwrap_or_default();
        text.push_str(&format!(
            "Dry run. `wt clean --apply` removes the REMOVE rows (branches are kept), moves the MOVE rows to {root}/<repo>/<slug>, and prunes the missing ones. KEEP rows are not touched.\n"
        ));
        let json_rows = crate::ops::ls::rows_json(app, &rows);
        return Ok(Outcome::ok(
            text,
            json!({"applied": false, "rows": json_rows, "counts": counts}),
        ));
    }
    // The ports as `ls` gives them, read before anything moves (a moved or removed folder has
    // no port left to stamp).
    let json_before = crate::ops::ls::rows_json(app, &rows);
    let mut results: Vec<Done> = rows.iter().map(|_| done("kept")).collect();
    for ctx in &inv.repos {
        if let Err(e) = apply_repo(app, ctx, &rows, &mut inv.snap, &mut results) {
            // The repo could not be worked on at all (lock busy, git failed): its rows fail.
            for (i, row) in rows.iter().enumerate() {
                if paths::same(&row.repo_path, &ctx.repo.path, app.cfg.fold_case)
                    && row.action != Action::Keep
                    && results[i].result == "kept"
                {
                    results[i] = failed(e.message.clone());
                }
            }
        }
    }
    let parents = repo::parents(&app.cfg).unwrap_or_default();
    let tidied = tidy(app, &parents);
    let tally = |name: &str| results.iter().filter(|d| d.result == name).count();
    for (row, d) in rows.iter().zip(&results) {
        let why = d.error.as_deref().unwrap_or("");
        match d.result {
            "failed" => text.push_str(&format!(
                "  FAILED {} {}: {}\n",
                row.action.as_str(),
                short(&row.path, &app.cfg),
                why.chars().take(300).collect::<String>()
            )),
            "skipped" => {
                text.push_str(&format!("  skip {}: {}\n", short(&row.path, &app.cfg), why))
            }
            _ => {}
        }
    }
    let log = app
        .state()
        .map(|s| s.log_path().display().to_string())
        .unwrap_or_default();
    text.push_str(&format!(
        "\n{} pruned, {} removed, {} moved, {} failed{}. Log: {log}\n",
        tally("pruned"),
        tally("removed"),
        tally("moved"),
        tally("failed"),
        match tally("skipped") {
            0 => String::new(),
            n => format!(", {n} skipped"),
        }
    ));
    let json_rows: Vec<Value> = json_before
        .into_iter()
        .zip(&results)
        .map(|(mut v, d)| {
            if let Value::Object(m) = &mut v {
                m.insert("result".to_string(), json!(d.result));
                m.insert("to".to_string(), json!(d.to));
                m.insert("error".to_string(), json!(d.error));
            }
            v
        })
        .collect();
    Ok(Outcome {
        text,
        result: json!({
            "applied": true,
            "rows": json_rows,
            "counts": counts,
            "done": {
                "pruned": tally("pruned"),
                "removed": tally("removed"),
                "moved": tally("moved"),
                "failed": tally("failed"),
                "skipped": tally("skipped"),
            },
            "tidied": tidied,
        }),
        // Non-zero when any row failed.
        exit: if tally("failed") > 0 { 1 } else { 0 },
    })
}

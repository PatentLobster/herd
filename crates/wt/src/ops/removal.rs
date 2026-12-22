//! The one checked removal path. `rm`, `clean --apply` and `hook remove` all come
//! through `execute`: facts gathered now, `safety::vet_removal`, `git::worktree::remove`, the
//! log. This is the structural fix for the v1 defect where `rm` checked nothing about use.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::error::{Code, Error, Result};
use crate::git::worktree::{self, Worktree};
use crate::git::{refs, stash, Tri};
use crate::inventory::{Facts, Row};
use crate::ops::{ls, App};
use crate::paths;
use crate::repo::Repo;
use crate::safety::{self, RemoveOpts};
use crate::state::epoch;

/// What happened to one worktree.
#[derive(Debug, Clone)]
pub struct Report {
    pub repo: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub dry_run: bool,
    pub forced: bool,
    pub reason: Option<String>,
    pub overrode: Vec<String>,
    pub rescue_ref: Option<String>,
    pub unlocked: bool,
    pub registration_only: bool,
    pub unpushed: Option<u64>,
    pub ignored_lost: Vec<String>,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "repo": self.repo,
            "path": self.path,
            "branch": self.branch,
            "head": self.head.chars().take(10).collect::<String>(),
            "branch_kept": true,
            "removed": !self.dry_run,
            "would_remove": self.dry_run,
            "forced": self.forced,
            "reason": self.reason,
            "overrode": self.overrode,
            "rescue_ref": self.rescue_ref,
            "unlocked": self.unlocked,
            "registration_only": self.registration_only,
            "unpushed": self.unpushed,
        })
    }
}

/// List the repo's worktrees again and gather the facts of the one at `path` now, with a full
/// in-use scan. No PR lookup: nothing here uses the network.
pub fn inspect_now(
    app: &mut App,
    repo: &Repo,
    path: &std::path::Path,
) -> Result<(Vec<Worktree>, Worktree, Row)> {
    let all = worktree::list(&app.git, &repo.path)?;
    let p = paths::canon(path);
    let Some(w) = all
        .iter()
        .skip(1)
        .find(|w| paths::same(&paths::canon(&w.path), &p, app.cfg.fold_case))
        .cloned()
    else {
        return Err(Error::new(
            Code::NotFound,
            format!("{} is not a linked worktree of {}", p.display(), repo.name),
        ));
    };
    let snap = app.gather();
    let ctx = ls::repo_ctx(app, repo, true, false);
    let row = ls::inspect(app, &ctx, &snap, &w);
    Ok((all, w, row))
}

/// The folder is there but its `.git` file is missing or broken (what an interrupted removal
/// leaves: git deletes the folder's files before its registration). wt doesn't put the file
/// back by itself: a registration can point at any folder, and the file would make that
/// folder's files removable. The refusal names the registration and the command that puts the
/// file back, for a person who has looked at the folder.
pub fn git_file_missing(app: &App, repo: &Repo, path: &std::path::Path) -> Error {
    let want = paths::canon(path);
    let admin = app
        .git
        .must(
            &repo.path,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .ok()
        .and_then(|common| {
            let rd = std::fs::read_dir(PathBuf::from(common).join("worktrees")).ok()?;
            rd.flatten().map(|e| e.path()).find(|admin| {
                std::fs::read_to_string(admin.join("gitdir"))
                    .ok()
                    .and_then(|t| PathBuf::from(t.trim()).parent().map(paths::canon))
                    .is_some_and(|f| paths::same(&f, &want, app.cfg.fold_case))
            })
        });
    let fix = match admin {
        Some(a) => format!(
            "if it is the worktree you made, put the file back with: printf 'gitdir: {}\\n' > {}/.git; then run wt rm again",
            a.display(),
            want.display()
        ),
        None => format!(
            "look inside; if it is the worktree you made, run git -C {} worktree repair {}, then wt rm again",
            repo.path.display(),
            want.display()
        ),
    };
    Error::new(
        Code::Unverified,
        format!(
            "{}: its .git file is missing or broken (a removal that stopped halfway leaves this), so git can't check it; nothing was removed",
            want.display()
        ),
    )
    .hint(fix)
    .detail("unknown", json!([crate::inventory::GIT_FILE]))
}

/// Before a linked worktree is detached (`promote`, `main`): nobody else may be working in it,
/// because their next commit would land on a detached HEAD. A hard holder refuses (exit 4),
/// a probe that could not be read refuses (exit 9), soft signals warn. `doing` finishes the
/// sentence "... is in use by X; <doing> would leave that work on a detached HEAD". Returns the
/// row with the fresh facts.
pub fn vet_detach(app: &mut App, repo: &Repo, path: &std::path::Path, doing: &str) -> Result<Row> {
    let (_, _, row) = inspect_now(app, repo, path)?;
    let blocking: Vec<&String> = row
        .facts
        .unknown
        .iter()
        .filter(|u| {
            matches!(
                u.as_str(),
                "status" | "processes" | "cwd" | "open_files" | "folder"
            )
        })
        .collect();
    if !blocking.is_empty() {
        return Err(Error::new(
            Code::Unverified,
            format!(
                "{}: could not verify {blocking:?}; nothing was changed",
                path.display()
            ),
        ));
    }
    let hard: Vec<&crate::inuse::Holder> = row
        .facts
        .holders
        .iter()
        .filter(|h| h.strength == crate::inuse::Strength::Hard)
        .collect();
    if !hard.is_empty() {
        let mut names: Vec<&str> = hard.iter().map(|h| h.label.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        return Err(Error::new(
            Code::InUse,
            format!(
                "{} is in use by {}; {doing} would leave that work on a detached HEAD",
                path.display(),
                names.join(", ")
            ),
        )
        .hint("stop the holders first")
        .detail("holders", safety::holders_json(&hard)));
    }
    let soft: Vec<String> = row
        .facts
        .holders
        .iter()
        .filter(|h| h.strength == crate::inuse::Strength::Soft)
        .map(|h| h.label.clone())
        .collect();
    for label in soft {
        app.warn(
            "mentioned",
            format!("{} was mentioned recently by {label}", path.display()),
        );
    }
    Ok(row)
}

/// A registration whose folder is gone still records a HEAD. When that HEAD is detached at a
/// commit no ref contains, dropping the registration would leave the commit to garbage
/// collection. Give it a rescue ref first. Returns the ref when one was made.
pub fn rescue_gone_head(
    app: &mut App,
    repo: &Repo,
    path: &std::path::Path,
    branch: Option<&str>,
    head: &str,
) -> Option<String> {
    if branch.is_some() || head.is_empty() || head.chars().all(|c| c == '0') {
        return None;
    }
    if refs::contained_in_a_ref(&app.git, &repo.path, head) == Tri::Yes {
        return None;
    }
    let name = format!(
        "{}-{}",
        crate::state::utc_compact(epoch(app.now)),
        path.file_name()
            .map(|n| crate::slug::slug(&n.to_string_lossy(), &[]))
            .unwrap_or_else(|| "wt".to_string())
    );
    match stash::rescue_ref(&app.git, &repo.path, &name, head) {
        Ok(r) => {
            app.log(
                "rescue",
                &[
                    ("repo", json!(repo.name)),
                    ("path", json!(path)),
                    ("ref", json!(r)),
                ],
            );
            Some(r)
        }
        Err(e) => {
            app.warn("rescue", e.message);
            None
        }
    }
}

/// One removal to vet and carry out. `facts` must be fresh.
pub struct Request<'a> {
    pub repo: &'a Repo,
    pub worktree: &'a Worktree,
    /// The repo's worktree list, the parent first.
    pub all: &'a [Worktree],
    pub facts: &'a Facts,
    pub opts: &'a RemoveOpts,
    /// Vet only; change nothing.
    pub dry_run: bool,
    /// Where the removal came from, for the log (`claude` for the worktree hook).
    pub via: Option<&'a str>,
}

/// Vet and remove one worktree. The caller holds the repo lock.
pub fn execute(app: &mut App, req: &Request<'_>) -> Result<Report> {
    let Request {
        repo,
        worktree: w,
        all,
        facts,
        opts,
        dry_run,
        via,
    } = *req;
    let ticket = safety::vet_removal(&app.cfg, repo, w, all, facts, opts)?;
    for (code, message) in ticket.warnings() {
        app.warn(code, format!("{}: {message}", ticket.canon().display()));
    }
    let mut report = Report {
        repo: repo.name.clone(),
        path: ticket.canon().to_path_buf(),
        branch: w.branch.clone(),
        head: w.head.clone(),
        dry_run,
        forced: ticket.forced(),
        reason: ticket.reason().map(String::from),
        overrode: ticket.overrode().to_vec(),
        rescue_ref: None,
        unlocked: false,
        registration_only: ticket.missing(),
        unpushed: facts.unpushed,
        ignored_lost: ticket.ignored().to_vec(),
    };
    // Reported, never blocking: the branch keeps the commits.
    if let (Some(n), Some(b)) = (facts.unpushed.filter(|n| *n > 0), &w.branch) {
        let remote = app.cfg.remote.clone();
        let text = if n == 1 {
            format!("{b} has 1 commit that is not on {remote}; the branch is kept")
        } else {
            format!("{b} has {n} commits that are not on {remote}; the branch is kept")
        };
        app.warn("unpushed", text);
    }
    if dry_run {
        return Ok(report);
    }
    let gone_rescue = if ticket.missing() {
        rescue_gone_head(app, repo, ticket.canon(), w.branch.as_deref(), &w.head)
    } else {
        None
    };
    let state = app.state()?;
    let done = worktree::remove(&app.git, &state, epoch(app.now), ticket)?;
    report.rescue_ref = done.rescue_ref.clone().or(gone_rescue);
    report.unlocked = done.unlocked;
    if done.unlocked {
        app.log(
            "unlock",
            &[
                ("repo", json!(repo.name)),
                ("path", json!(report.path)),
                ("why", json!("stale lock: its process is gone")),
            ],
        );
    }
    if let Some(r) = &done.rescue_ref {
        app.log(
            "rescue",
            &[
                ("repo", json!(repo.name)),
                ("path", json!(report.path)),
                ("ref", json!(r)),
            ],
        );
    }
    if report.registration_only {
        app.log(
            "prune",
            &[("repo", json!(repo.name)), ("path", json!(report.path))],
        );
        return Ok(report);
    }
    let mut fields: Vec<(&str, Value)> = vec![
        ("repo", json!(repo.name)),
        ("path", json!(report.path)),
        ("branch", json!(report.branch)),
        ("head", json!(report.head)),
    ];
    if let Some(v) = via {
        fields.push(("via", json!(v)));
    }
    fields.push(("forced", json!(report.forced)));
    if report.forced {
        fields.push(("reason", json!(report.reason)));
        fields.push(("overrode", json!(report.overrode)));
        fields.push(("rescue_ref", json!(report.rescue_ref)));
        if !report.ignored_lost.is_empty() {
            fields.push(("ignored_lost", json!(report.ignored_lost)));
        }
    }
    app.log("remove", &fields);
    Ok(report)
}

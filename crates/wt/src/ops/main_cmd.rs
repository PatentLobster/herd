//! `wt main [REPO...] [--apply] [--pull]`: put parent checkouts back on their
//! default branch. Only clean parents are touched; a branch with open work gets a worktree.

use std::time::Duration;

use serde_json::{json, Value};

use crate::error::Result;
use crate::git::refs::{self, GitRefs};
use crate::git::{status, worktree, Tri};
use crate::inventory::short;
use crate::ops::{new, removal, App, Outcome};
use crate::pr;
use crate::repo::{self, Repo};
use crate::safety;

#[derive(Debug, Clone, Copy)]
pub struct MainArgs {
    pub apply: bool,
    pub pull: bool,
    pub offline: bool,
}

struct Line {
    repo: String,
    was: Option<String>,
    now: Option<String>,
    /// `none`, `would_switch`, `switched`, `left_alone`, `promoted`, `failed`, `fast_forward`.
    action: &'static str,
    why: String,
    worktree: Option<String>,
    fast_forward: Option<String>,
    text: String,
    failed: bool,
}

impl Line {
    fn to_json(&self) -> Value {
        json!({
            "repo": self.repo,
            "was": self.was,
            "now": self.now,
            "action": self.action,
            "why": self.why,
            "worktree": self.worktree,
            "fast_forward": self.fast_forward,
        })
    }
}

/// Fast-forward a clean parent on its default branch to the remote. Returns the text to
/// append to the line; empty when nothing moved.
fn fast_forward(app: &mut App, repo: &Repo, main: &str, offline: bool) -> String {
    let remote = app.cfg.remote.clone();
    if offline {
        return "; not fast-forwarded (offline)".to_string();
    }
    if refs::remote_url(&app.git, &repo.path, &remote).is_none() {
        return String::new();
    }
    match status::dirty(
        &app.git,
        &repo.path,
        &app.cfg.regenerable_names,
        &app.cfg.regenerable_suffixes,
    ) {
        Some(d) if d.tracked.is_empty() => {}
        Some(_) => return "; not fast-forwarded (uncommitted changes)".to_string(),
        None => return "; not fast-forwarded (could not read the status)".to_string(),
    }
    let fetch = app.git.run_timeout(
        &repo.path,
        ["fetch", "-q", remote.as_str(), main],
        Duration::from_secs(90),
    );
    if !fetch.ok() {
        let why: String = fetch.err_text().chars().take(120).collect();
        return format!("; could not fetch ({why})");
    }
    let before = app
        .git
        .run(&repo.path, ["rev-parse", "--short", "HEAD"])
        .text();
    let target = format!("{remote}/{main}");
    let merge = app
        .git
        .run(&repo.path, ["merge", "--ff-only", "-q", target.as_str()]);
    let after = app
        .git
        .run(&repo.path, ["rev-parse", "--short", "HEAD"])
        .text();
    if !merge.ok() {
        let why: String = merge.err_text().chars().take(120).collect();
        return format!("; could not fast-forward ({why})");
    }
    if before != after {
        format!("; fast-forwarded {before}..{after}")
    } else {
        String::new()
    }
}

fn one(app: &mut App, repo: &Repo, args: MainArgs) -> Result<Option<Line>> {
    let name = repo.name.clone();
    let line = |action: &'static str,
                was: Option<String>,
                now: Option<String>,
                why: String,
                text: String| Line {
        repo: name.clone(),
        was,
        now,
        action,
        why,
        worktree: None,
        fast_forward: None,
        text,
        failed: false,
    };
    let left_alone = |was: Option<String>, why: String| {
        let on = was.clone().unwrap_or_else(|| "detached HEAD".to_string());
        Ok(Some(line(
            "left_alone",
            was.clone(),
            was,
            why.clone(),
            format!("on {on}, {why} → left alone"),
        )))
    };
    let main = refs::default_branch(
        &app.cfg,
        &repo.name,
        &GitRefs {
            git: &app.git,
            repo: &repo.path,
        },
    );
    if main.is_empty() || main.starts_with('-') {
        // A name git would read as an option. It can only come from a crafted remote HEAD.
        return left_alone(None, "its default branch has an unusable name".to_string());
    }
    let Some(cur) = refs::current_branch(&app.git, &repo.path) else {
        return left_alone(None, "could not read the current branch".to_string());
    };
    let was = (!cur.is_empty()).then(|| cur.clone());
    let shown = was.clone().unwrap_or_else(|| "detached HEAD".to_string());

    if cur == main {
        if !args.pull {
            return Ok(None); // silent
        }
        if !args.apply {
            // A dry run says what --pull would do.
            let mut l = line(
                "none",
                was.clone(),
                was,
                "would fast-forward".to_string(),
                format!(
                    "on {main} → would fetch and fast-forward to {}/{main}",
                    app.cfg.remote
                ),
            );
            l.fast_forward = Some("would".to_string());
            return Ok(Some(l));
        }
        let _lock = app.state()?.lock_repo(repo, app.lock_wait)?;
        let ff = fast_forward(app, repo, &main, args.offline);
        if ff.is_empty() {
            return Ok(None);
        }
        let mut l = line(
            "fast_forward",
            was.clone(),
            was,
            ff.trim_start_matches("; ").to_string(),
            format!("on {main}{ff}"),
        );
        l.fast_forward = Some(ff.trim_start_matches("; ").to_string());
        return Ok(Some(l));
    }

    // A promoted parent is reported, never touched.
    if let Some(p) = app.state()?.promoted(repo) {
        return Ok(Some(line(
            "promoted",
            was.clone(),
            was,
            format!("promoted {}", p.branch),
            format!("promoted {}  → wt demote {}", p.branch, repo.name),
        )));
    }

    // Tracked changes mean hands off. A status that cannot be read is treated the same.
    let dirty = match status::dirty(
        &app.git,
        &repo.path,
        &app.cfg.regenerable_names,
        &app.cfg.regenerable_suffixes,
    ) {
        Some(d) => d,
        None => return left_alone(was, "could not read the status".to_string()),
    };
    if !dirty.tracked.is_empty() {
        return left_alone(was, format!("{} uncommitted changes", dirty.tracked.len()));
    }
    // Untracked files stay where they are after the switch; say so.
    let untracked_note = if dirty.untracked.is_empty() {
        String::new()
    } else {
        format!("; {} untracked files stay in place", dirty.untracked.len())
    };

    // A detached HEAD whose commits no ref contains would be left to the reflog.
    if cur.is_empty() {
        match refs::contained_in_a_ref(&app.git, &repo.path, "HEAD") {
            Tri::Yes => {}
            Tri::No => {
                return left_alone(
                    None,
                    "its commits are on no branch (create one first)".to_string(),
                )
            }
            Tri::Unknown => {
                return left_alone(
                    None,
                    "could not check whether its commits are on a branch".to_string(),
                )
            }
        }
    }

    // An "open" branch gets a worktree after the switch.
    let mut notes = Vec::new();
    let prs = pr::prs(
        &app.cfg,
        &app.git,
        repo,
        args.offline || app.cfg.offline,
        app.now,
        &mut notes,
    );
    for n in notes {
        app.warn("pr_lookup", n);
    }
    let pr_info = was.as_ref().and_then(|b| prs.get(b));
    let base = refs::base_ref(&app.cfg, &app.git, &repo.path, &main);
    let ahead = refs::count_commits(&app.git, &repo.path, &base, "HEAD");
    let mut opened = match (&was, pr_info) {
        (Some(_), Some(p)) => p.state == "OPEN",
        // An unreadable count is treated as "has commits": keeping a worktree loses nothing.
        (Some(_), None) => ahead.map(|n| n > 0).unwrap_or(true),
        (None, _) => false,
    };
    let mut protected_note = String::new();
    if opened
        && was
            .as_deref()
            .map(|b| app.cfg.is_protected(b, &main))
            .unwrap_or(false)
    {
        opened = false;
        protected_note = format!("; {shown} is protected and gets no worktree");
    }
    let pr_note = pr_info
        .map(|p| format!(" (PR {})", p.short()))
        .unwrap_or_default();

    if !args.apply {
        let mut text = format!("on {shown}{pr_note} → would switch to {main}");
        if opened {
            text.push_str(&format!(" and open {shown} as a worktree"));
        }
        if args.pull {
            text.push_str(" and fast-forward");
        }
        text.push_str(&untracked_note);
        text.push_str(&protected_note);
        return Ok(Some(line(
            "would_switch",
            was,
            Some(main.clone()),
            "dry run".to_string(),
            text,
        )));
    }

    safety::gate_parent(&app.cfg, repo)?;
    let _lock = app.state()?.lock_repo(repo, app.lock_wait)?;
    // A linked worktree that has the default branch checked out is detached first (its files
    // stay as they are) and re-attached when the switch fails.
    let all = worktree::list(&app.git, &repo.path)?;
    let holder = all
        .iter()
        .skip(1)
        .find(|w| w.branch.as_deref() == Some(main.as_str()))
        .cloned();
    if let Some(h) = &holder {
        if let Err(e) = safety::gate_linked_worktree(&app.cfg, repo, &h.path) {
            return left_alone(
                was,
                format!(
                    "{main} is checked out in {} ({})",
                    h.path.display(),
                    e.message
                ),
            );
        }
        // The same check as `promote`: a session working in that worktree would go on
        // committing onto a detached HEAD. On a hit the repo is left as it is.
        if crate::paths::gone(&h.path) != Some(true) {
            if let Err(e) = removal::vet_detach(app, repo, &h.path, "detaching it") {
                return left_alone(
                    was,
                    format!(
                        "{main} is checked out in a worktree that cannot be detached now ({})",
                        e.message
                    ),
                );
            }
        }
        let out = app.git.run(&h.path, ["switch", "--detach"]);
        if !out.ok() {
            let why: String = out.err_text().chars().take(160).collect();
            return left_alone(
                was,
                format!("could not detach {} ({why})", h.path.display()),
            );
        }
    }
    let old_head = app.git.run(&repo.path, ["rev-parse", "HEAD"]).text();
    let sw = app.git.run(&repo.path, ["switch", main.as_str()]);
    if !sw.ok() {
        if let Some(h) = &holder {
            let _ = app.git.run(&h.path, ["switch", main.as_str()]);
        }
        let why: String = sw.err_text().chars().take(160).collect();
        let mut l = line(
            "failed",
            was.clone(),
            was,
            why.clone(),
            format!("could not switch to {main}: {why}"),
        );
        l.failed = true;
        return Ok(Some(l));
    }
    app.log(
        "main",
        &[
            ("repo", json!(repo.name)),
            ("was", json!(was.clone().unwrap_or(old_head))),
        ],
    );
    let mut text = format!("{shown}{pr_note} → {main}");
    let mut l = line(
        "switched",
        was.clone(),
        Some(main.clone()),
        String::new(),
        String::new(),
    );
    if let Some(h) = &holder {
        text.push_str(&format!(
            "; detached {}, which had {main} checked out",
            short(&crate::paths::canon(&h.path), &app.cfg)
        ));
    }
    if opened {
        if let Some(branch) = &was {
            match new::create(app, repo, branch, None, false, false) {
                Ok(made) => {
                    text.push_str(&format!("; branch kept in {}", made.path.display()));
                    l.worktree = Some(made.path.to_string_lossy().into_owned());
                }
                Err(e) => {
                    text.push_str(&format!(
                        "; could not open {branch} as a worktree ({})",
                        e.message
                    ));
                    l.failed = true;
                }
            }
        }
    }
    text.push_str(&untracked_note);
    text.push_str(&protected_note);
    if args.pull {
        let ff = fast_forward(app, repo, &main, args.offline);
        if !ff.is_empty() {
            l.fast_forward = Some(ff.trim_start_matches("; ").to_string());
        }
        text.push_str(&ff);
    }
    l.text = text;
    Ok(Some(l))
}

pub fn run(app: &mut App, repo_args: &[String], args: MainArgs) -> Result<Outcome> {
    let repos: Vec<Repo> = if repo_args.is_empty() {
        repo::parents(&app.cfg)?
    } else {
        let mut v = Vec::new();
        for a in repo_args {
            v.push(repo::resolve(&app.cfg, &app.git, a, &app.cwd)?);
        }
        v
    };
    // Nothing outside the configured roots is looked at, dry run or not.
    for r in &repos {
        safety::gate_parent(&app.cfg, r)?;
    }
    let mut text = String::new();
    let mut rows = Vec::new();
    let mut failed = false;
    for r in &repos {
        if let Some(line) = one(app, r, args)? {
            text.push_str(&format!("  {:<22} {}\n", line.repo, line.text));
            failed |= line.failed;
            rows.push(line.to_json());
        }
    }
    Ok(Outcome {
        text,
        result: json!({"applied": args.apply, "rows": rows}),
        exit: if failed { 1 } else { 0 },
    })
}

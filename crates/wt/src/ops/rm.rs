//! `wt rm WORKTREE` and `wt rm REPO BRANCH|SLUG`.
//!
//! v1 checked nothing about use here. This goes through the same checked removal as `clean`:
//! a process inside the worktree, a live session, a config reference or a lock refuses it, and
//! so does unsaved work. `--force --reason` overrides what can be overridden, after a rescue
//! ref has been made. The branch is never deleted, and nothing here uses the network.

use serde_json::Value;

use crate::config::SoftSignals;
use crate::error::{Code, Error, Result};
use crate::ops::{removal, target, App, Outcome};
use crate::paths;
use crate::safety::{self, RemoveOpts};

pub const USAGE: &str =
    "usage: wt rm WORKTREE|REPO BRANCH [--force --reason TEXT] [--strict] [--dry-run] [--explain]";

#[derive(Debug, Clone, Default)]
pub struct RmArgs {
    pub target: Vec<String>,
    pub force: bool,
    pub reason: Option<String>,
    /// Soft signals block too (as `rm.soft_signals = "block"`).
    pub strict: bool,
    pub dry_run: bool,
    /// List every check and its result; change nothing.
    pub explain: bool,
}

pub fn run(app: &mut App, args: &RmArgs) -> Result<Outcome> {
    let reason = args
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    if args.force && reason.is_none() {
        return Err(Error::usage(
            "--force needs --reason \"<why>\"; the reason goes to the log",
        ));
    }
    if !args.force && reason.is_some() {
        return Err(Error::usage("--reason only goes with --force"));
    }
    let t = target::resolve(app, &args.target, USAGE)?;
    let Some(w) = t.worktree else {
        return Err(Error::new(Code::NotFound, "no such worktree"));
    };
    safety::gate_parent(&app.cfg, &t.repo)?;
    let _lock = app.state()?.lock_repo(&t.repo, app.lock_wait)?;
    // A folder that lost its `.git` file (an interrupted removal): say how to put it back.
    if !args.explain && w.prunable.is_some() && paths::gone(&w.path) == Some(false) {
        return Err(removal::git_file_missing(app, &t.repo, &w.path));
    }
    // Facts are gathered here, after the lock, not taken from an earlier listing.
    let (all, w, row) = removal::inspect_now(app, &t.repo, &w.path)?;
    let opts = RemoveOpts {
        force: args.force,
        reason: reason.map(String::from),
        soft_block: args.strict || app.cfg.rm_soft_signals == SoftSignals::Block,
    };
    if args.explain {
        return Ok(explain(app, &t.repo, &w, &all, &row, &opts));
    }
    let was_inside = paths::under(
        &paths::canon(&app.cwd),
        &paths::canon(&w.path),
        app.cfg.fold_case,
    );
    let report = removal::execute(
        app,
        &removal::Request {
            repo: &t.repo,
            worktree: &w,
            all: &all,
            facts: &row.facts,
            opts: &opts,
            dry_run: args.dry_run,
            via: None,
        },
    )?;
    let branch = report.branch.as_deref().unwrap_or("-");
    let mut line = if args.dry_run {
        format!(
            "would remove {} (branch {branch} kept)",
            report.path.display()
        )
    } else if report.registration_only {
        format!(
            "removed the registration of {} (the folder was already gone; branch {branch} kept)",
            report.path.display()
        )
    } else {
        format!("removed {} (branch {branch} kept)", report.path.display())
    };
    if let Some(r) = &report.rescue_ref {
        line.push_str(&format!("; what was unsaved is in {r}"));
    }
    if !report.ignored_lost.is_empty() && !args.dry_run {
        line.push_str(&format!(
            "; ignored files deleted with it: {}",
            report
                .ignored_lost
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    // The caller's own shell never counts as a holder, so `wt rm .` works. Its folder is
    // gone afterwards; say so, because the next command there fails in a confusing way.
    if !args.dry_run && was_inside {
        line.push_str(&format!(
            "; you were inside it, so change folder: cd {}",
            t.repo.path.display()
        ));
    }
    // One sentence on stderr, nothing on stdout.
    app.say(line);
    let mut result = report.to_json();
    if let Value::Object(m) = &mut result {
        m.insert("why".to_string(), Value::String(row.why.clone()));
    }
    Ok(Outcome::ok(String::new(), result))
}

/// `wt rm --explain`: every check, its result, and what `wt rm` would do. Changes nothing;
/// exits with the code the refusal would have.
fn explain(
    app: &mut App,
    repo: &crate::repo::Repo,
    w: &crate::git::worktree::Worktree,
    all: &[crate::git::worktree::Worktree],
    row: &crate::inventory::Row,
    opts: &RemoveOpts,
) -> Outcome {
    let checks = safety::explain(&app.cfg, repo, w, all, &row.facts, opts);
    let verdict = safety::vet_removal(&app.cfg, repo, w, all, &row.facts, opts);
    let mut text = format!("wt rm --explain {}\n", w.path.display());
    for c in &checks {
        text.push_str(&format!("  {:<7} {:<10} {}\n", c.result, c.check, c.text));
    }
    let (exit, said) = match &verdict {
        Ok(_) => (
            0,
            format!(
                "wt rm would remove it (branch {} kept)",
                w.branch.as_deref().unwrap_or("-")
            ),
        ),
        Err(e) => (
            e.code.exit(),
            format!(
                "wt rm refuses (exit {}): {}{}",
                e.code.exit(),
                e.message,
                e.hint
                    .as_deref()
                    .map(|h| format!("\n  {h}"))
                    .unwrap_or_default()
            ),
        ),
    };
    text.push_str(&format!("{said}\n"));
    let result = serde_json::json!({
        "path": w.path,
        "branch": w.branch,
        "checks": checks.iter().map(|c| serde_json::json!({
            "check": c.check, "result": c.result, "text": c.text,
        })).collect::<Vec<_>>(),
        "removable": verdict.is_ok(),
        "verdict": said,
        "exit": exit,
    });
    Outcome { text, result, exit }
}

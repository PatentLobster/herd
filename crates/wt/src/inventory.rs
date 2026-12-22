//! Facts per worktree and the classification table. `classify` is a pure function;
//! `ls`, `clean`, `rm` and `hook remove` all use the same one.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use regex_lite::Regex;
use serde_json::{json, Value};

use crate::config::Config;
use crate::git::status;
use crate::git::worktree::Worktree;
use crate::git::{refs, Git, Tri};
use crate::inuse::{self, procs, Holder, Snapshot};
use crate::paths;
use crate::pr::{PrInfo, PrMap};
use crate::repo::Repo;
use crate::safety;
use crate::state::epoch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Prune,
    Remove,
    Move,
    Keep,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Prune => "prune",
            Action::Remove => "remove",
            Action::Move => "move",
            Action::Keep => "keep",
        }
    }

    fn order(self) -> u8 {
        match self {
            Action::Prune => 0,
            Action::Remove => 1,
            Action::Move => 2,
            Action::Keep => 3,
        }
    }
}

/// Everything known about one linked worktree. `None` means the fact could not be read.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// The folder is gone or git says the entry is prunable.
    pub missing: bool,
    /// Under the worktrees root.
    pub managed: bool,
    /// Under one of the repo's `extra_worktree_dirs`.
    pub allowed_dir: bool,
    /// Under the repos root or `roots.extra`: `clean` may move it.
    pub movable: bool,
    pub tracked: Option<usize>,
    pub untracked: Option<usize>,
    pub ignored_keep: Option<Vec<String>>,
    pub unique: Option<u64>,
    pub in_main: Option<bool>,
    pub reachable: Option<bool>,
    pub pr: Option<PrInfo>,
    /// The PR's head commit is the worktree's HEAD.
    pub pr_at_head: bool,
    pub touched_h: Option<f64>,
    /// Touched within `clean.recent_hours`. None when the touch time could not be read.
    pub recent: Option<bool>,
    pub holders: Vec<Holder>,
    pub locked: Option<String>,
    /// The lock reason names a process that is gone.
    pub lock_stale: bool,
    pub submodules: bool,
    pub protected: bool,
    /// Commits of HEAD that no remote-tracking ref contains. None when the repo has no remote
    /// or git could not tell.
    pub unpushed: Option<u64>,
    pub unknown: Vec<String>,
    /// Folders in it that git could not open ([`UNREADABLE_INSIDE`]), relative to it.
    pub unreadable: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub recent_hours: f64,
    pub move_strays: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub why: String,
}

fn decide(action: Action, why: impl Into<String>) -> Decision {
    Decision {
        action,
        why: why.into(),
    }
}

/// Reason text for kept and moved rows.
pub fn describe(f: &Facts) -> String {
    let mut bits: Vec<String> = Vec::new();
    if let Some(n) = f.tracked.filter(|n| *n > 0) {
        bits.push(format!("{n} changed"));
    }
    if let Some(n) = f.untracked.filter(|n| *n > 0) {
        bits.push(format!("{n} untracked"));
    }
    if let Some(keep) = f.ignored_keep.as_ref().filter(|k| !k.is_empty()) {
        bits.push(format!(
            "ignored: {}",
            keep.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
        ));
    }
    if f.reachable == Some(false) {
        bits.push("detached commits on no branch".to_string());
    }
    if let Some(pr) = &f.pr {
        bits.push(format!("PR {}", pr.short()));
    } else if let Some(n) = f.unique.filter(|n| *n > 0) {
        bits.push(format!("{n} commits not in main, no PR"));
    }
    if bits.is_empty() {
        "unfinished".to_string()
    } else {
        bits.join(", ")
    }
}

/// What is unsaved in a worktree, for the refusal of `rm`: changes, untracked files, ignored
/// files worth keeping, commits on no branch.
pub fn describe_unsaved(f: &Facts) -> String {
    let mut bits: Vec<String> = Vec::new();
    if let Some(n) = f.tracked.filter(|n| *n > 0) {
        bits.push(format!("{n} changed"));
    }
    if let Some(n) = f.untracked.filter(|n| *n > 0) {
        bits.push(format!("{n} untracked"));
    }
    if let Some(keep) = f.ignored_keep.as_ref().filter(|k| !k.is_empty()) {
        bits.push(format!(
            "ignored: {}",
            keep.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
        ));
    }
    if f.reachable == Some(false) {
        bits.push("detached commits on no branch".to_string());
    }
    bits.join(", ")
}

/// The decision table, first match wins. No I/O.
pub fn classify(f: &Facts, policy: &Policy) -> Decision {
    if f.missing {
        return decide(Action::Prune, "folder is gone");
    }
    if f.unknown.iter().any(|u| u == GIT_FILE) {
        return decide(
            Action::Keep,
            "its .git file is missing (a removal that stopped halfway?); `wt rm` says how to put it back",
        );
    }
    let hard: Vec<&Holder> = f
        .holders
        .iter()
        .filter(|h| h.strength == crate::inuse::Strength::Hard)
        .collect();
    if !hard.is_empty() {
        let mut labels: Vec<&str> = hard.iter().map(|h| h.label.as_str()).collect();
        labels.sort_unstable();
        labels.dedup();
        return decide(Action::Keep, format!("in use by {}", labels.join(", ")));
    }
    if !f.holders.is_empty() {
        let soft: Vec<String> = f
            .holders
            .iter()
            .map(|h| match h.kind {
                "shell" => format!(
                    "an idle shell {} (pid {}) is in it",
                    h.label.rsplit_once(':').map(|(n, _)| n).unwrap_or(&h.label),
                    h.pid.unwrap_or(0)
                ),
                "transcript" => format!("live session {} mentioned it recently", h.label),
                _ => format!("{} names a folder of the same name", h.label),
            })
            .collect();
        return decide(
            Action::Keep,
            format!("{} (`wt rm` warns and removes it)", soft.join("; ")),
        );
    }
    if let Some(h) = f.touched_h {
        if h < policy.recent_hours {
            return decide(
                Action::Keep,
                format!(
                    "touched {h:.1}h ago (clean waits clean.recent_hours = {}h; `wt rm` removes it now)",
                    policy.recent_hours
                ),
            );
        }
    }
    if let (Some(reason), false) = (&f.locked, f.lock_stale) {
        let why = if reason.is_empty() {
            "locked".to_string()
        } else {
            format!("locked: {reason}")
        };
        return decide(Action::Keep, why);
    }
    if !f.unreadable.is_empty() {
        return decide(
            Action::Keep,
            format!(
                "wt can't look inside {} (no permission to read)",
                f.unreadable.join(", ")
            ),
        );
    }
    // A fact that could not be read never reads as "clean" or "finished".
    if !f.unknown.is_empty() {
        return decide(Action::Keep, format!("unknown: [{}]", f.unknown.join(", ")));
    }
    if !(f.managed || f.allowed_dir || f.movable) {
        return decide(Action::Keep, "outside the configured roots");
    }
    let pr_done =
        f.pr.as_ref()
            .map(|p| f.pr_at_head && (p.state == "MERGED" || p.state == "CLOSED"))
            .unwrap_or(false);
    let finished = f.in_main == Some(true) || f.unique == Some(0) || pr_done;
    let unsaved = f.tracked.unwrap_or(0) > 0
        || f.untracked.unwrap_or(0) > 0
        || f.ignored_keep
            .as_ref()
            .map(|k| !k.is_empty())
            .unwrap_or(false)
        || f.reachable == Some(false);
    if finished && !unsaved {
        if f.submodules {
            return decide(Action::Keep, "contains submodules");
        }
        let why = if f.in_main == Some(true) {
            "already in main".to_string()
        } else if f.unique == Some(0) {
            "no commits of its own".to_string()
        } else {
            format!(
                "PR {}",
                f.pr.as_ref().map(PrInfo::short).unwrap_or_default()
            )
        };
        return decide(Action::Remove, why);
    }
    if f.managed || f.allowed_dir || !policy.move_strays {
        return decide(Action::Keep, describe(f));
    }
    decide(Action::Move, describe(f))
}

/// The process id of the harness that wrote a lock reason: the first group of the first of
/// `clean.stale_lock_patterns` that matches the WHOLE reason. None for every other reason.
///
/// A lock is the owner's "do not touch" and `--force` cannot override a live one, so only a
/// reason in a known machine-written form may ever be judged stale. v1 searched any reason for
/// `pid` or `process` followed by a number, which reads `long process 3 of 5, keep` as process
/// 3.
pub fn lock_pid(reason: &str, patterns: &[Regex]) -> Option<i32> {
    patterns.iter().find_map(|re| {
        let pid: i32 = re.captures(reason)?.get(1)?.as_str().parse().ok()?;
        (pid > 0).then_some(pid)
    })
}

/// The name of the unknown fact "the worktree's folder could not be looked at".
pub const UNREADABLE_FOLDER: &str = "folder";

/// The name of the unknown fact "a folder in the worktree could not be opened": git reads it
/// as empty, so whatever is in it, unsaved or ignored, was never looked at.
pub const UNREADABLE_INSIDE: &str = "unreadable folders";

/// The name of the unknown fact "the folder is there, but git can't find its worktree in it":
/// its `.git` file is missing or broken, so git calls the entry prunable. What an interrupted
/// removal leaves. `git worktree prune` would drop the registration and leave the folder.
pub const GIT_FILE: &str = "git_file";

/// The ignored path `rel` (a file, or a folder when it ends in `/`) of `worktree` is the same
/// as the parent's at the same place, so removing the worktree loses nothing of it. Links are
/// compared by target. A folder with more than 2000 entries, or files over 64 MiB in all, is not
/// compared (and counts as different).
pub fn same_as_parent(worktree: &Path, parent: &Path, rel: &str) -> bool {
    fn same(a: &Path, b: &Path, budget: &mut (usize, u64)) -> bool {
        let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) else {
            return false;
        };
        if budget.0 == 0 {
            return false;
        }
        budget.0 -= 1;
        let (ta, tb) = (ma.file_type(), mb.file_type());
        if ta.is_symlink() || tb.is_symlink() {
            return ta.is_symlink()
                && tb.is_symlink()
                && std::fs::read_link(a).ok() == std::fs::read_link(b).ok();
        }
        if ta.is_dir() && tb.is_dir() {
            let names = |p: &Path| -> Option<Vec<std::ffi::OsString>> {
                let mut v: Vec<_> = std::fs::read_dir(p)
                    .ok()?
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<std::io::Result<_>>()
                    .ok()?;
                v.sort();
                Some(v)
            };
            let (Some(na), Some(nb)) = (names(a), names(b)) else {
                return false;
            };
            return na == nb && na.iter().all(|n| same(&a.join(n), &b.join(n), budget));
        }
        if !(ta.is_file() && tb.is_file()) || ma.len() != mb.len() {
            return false;
        }
        if ma.len() > budget.1 {
            return false;
        }
        budget.1 -= ma.len();
        match (std::fs::read(a), std::fs::read(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
    let rel = rel.trim_end_matches('/');
    if rel.is_empty() || rel.split('/').any(|c| c == "..") {
        return false;
    }
    same(
        &worktree.join(rel),
        &parent.join(rel),
        &mut (2000, 64 << 20),
    )
}

/// One row of `ls`.
#[derive(Debug, Clone)]
pub struct Row {
    pub repo: String,
    pub repo_path: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub facts: Facts,
    pub action: Action,
    pub why: String,
}

impl Row {
    /// Every v1 key on every row, plus structured additions.
    pub fn to_json(&self) -> Value {
        let f = &self.facts;
        let users: Vec<String> = {
            let mut u: Vec<String> = f.holders.iter().map(|h| h.label.clone()).collect();
            u.sort();
            u.dedup();
            u
        };
        let locked = match &f.locked {
            None => Value::Null,
            Some(r) if r.is_empty() => Value::Bool(true),
            Some(r) => Value::String(r.clone()),
        };
        json!({
            "repo": self.repo,
            "repo_path": self.repo_path,
            "path": self.path,
            "port": crate::port::of(&self.repo, &self.path),
            "branch": self.branch,
            "head": self.head.chars().take(10).collect::<String>(),
            "state": if f.missing { "missing" } else { "ok" },
            "locked": locked,
            "lock_stale": f.lock_stale,
            "managed": f.managed,
            "tracked": f.tracked,
            "untracked": f.untracked,
            "ignored_keep": f.ignored_keep.as_ref().map(|k| k.iter().take(8).cloned().collect::<Vec<_>>()),
            "unique": f.unique,
            "in_main": f.in_main,
            "reachable": f.reachable,
            "pr": f.pr.as_ref().map(PrInfo::short).unwrap_or_default(),
            "pr_info": f.pr.as_ref().map(|p| json!({"number": p.number, "state": p.state, "head": p.head})),
            "touched_h": f.touched_h.map(|h| (h * 10.0).round() / 10.0),
            "recent": f.recent,
            "users": users,
            "holders": f.holders.iter().map(|h| json!({
                "kind": h.kind, "strength": h.strength.as_str(), "label": h.label, "pid": h.pid,
            })).collect::<Vec<_>>(),
            "submodules": f.submodules,
            "protected": f.protected,
            "unpushed": f.unpushed,
            "unknown": f.unknown,
            "unreadable": f.unreadable,
            "action": self.action.as_str(),
            "why": self.why,
        })
    }
}

/// The git folder of a linked worktree, read from its `.git` file.
fn git_dir_of(worktree: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(worktree.join(".git")).ok()?;
    let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    Some(worktree.join(target))
}

/// Hours since the last commit or checkout: the newest change of `HEAD` and `logs/HEAD` in the
/// worktree's own git folder. The index is left out because read-only commands rewrite it.
fn touched_hours(worktree: &Path, now: SystemTime) -> Option<f64> {
    let gd = git_dir_of(worktree)?;
    let newest = ["HEAD", "logs/HEAD"]
        .iter()
        .filter_map(|n| std::fs::metadata(gd.join(n)).ok()?.modified().ok())
        .max()?;
    Some(((epoch(now) - epoch(newest)).max(0) as f64) / 3600.0)
}

pub struct Inspector<'a> {
    pub cfg: &'a Config,
    pub git: &'a Git,
    pub snap: &'a Snapshot,
    pub now: SystemTime,
    /// The repo has the configured remote; without one "unpushed" has no meaning.
    pub has_remote: bool,
}

impl Inspector<'_> {
    /// Gather the facts of one linked worktree and classify it.
    pub fn inspect(
        &self,
        repo: &Repo,
        w: &Worktree,
        default: &str,
        base: &str,
        prs: &PrMap,
    ) -> Row {
        let cfg = self.cfg;
        let path = paths::canon(&w.path);
        let worktrees = cfg.worktrees.as_deref();
        let mut f = Facts {
            managed: worktrees
                .map(|r| paths::under(&path, r, cfg.fold_case))
                .unwrap_or(false),
            allowed_dir: cfg
                .extra_dirs_of(&repo.name, &repo.path)
                .iter()
                .any(|d| paths::under(&path, d, cfg.fold_case)),
            movable: safety::in_movable_root(cfg, &path),
            locked: w.locked.clone(),
            protected: w
                .branch
                .as_deref()
                .map(|b| cfg.is_protected(b, default))
                .unwrap_or(false),
            pr: w.branch.as_ref().and_then(|b| prs.get(b)).cloned(),
            ..Facts::default()
        };
        if let Some(reason) = &w.locked {
            f.lock_stale = lock_pid(reason, &cfg.stale_lock_patterns)
                .map(|pid| !procs::alive(pid))
                .unwrap_or(false);
        }
        let policy = Policy {
            recent_hours: cfg.recent_hours,
            move_strays: cfg.move_strays,
        };
        let row = |f: Facts| {
            let d = classify(&f, &policy);
            Row {
                repo: repo.name.clone(),
                repo_path: repo.path.clone(),
                path: path.clone(),
                branch: w.branch.clone(),
                head: w.head.clone(),
                facts: f,
                action: d.action,
                why: d.why,
            }
        };
        // "Gone" only when the folder is known to be gone. A folder that cannot be looked at
        // (no permission, a volume that is not mounted) is an unknown fact, also when git calls
        // the entry prunable: git reads the same error as "does not exist".
        match paths::gone(&w.path) {
            Some(false) if w.prunable.is_none() => {}
            Some(false) => {
                // The folder is there; git can't find the worktree in it.
                f.unknown.push(GIT_FILE.to_string());
                return row(f);
            }
            Some(true) => {
                f.missing = true;
                return row(f);
            }
            None => {
                f.unknown.push(UNREADABLE_FOLDER.to_string());
                return row(f);
            }
        }
        match status::dirty(
            self.git,
            &w.path,
            &cfg.regenerable_names,
            &cfg.regenerable_suffixes,
        ) {
            Some(d) => {
                if !d.unreadable.is_empty() {
                    f.unknown.push(UNREADABLE_INSIDE.to_string());
                    f.unreadable = d.unreadable.clone();
                }
                f.tracked = Some(d.tracked.len());
                f.untracked = Some(d.untracked.len());
                // What the parent has the same of is not lost with the worktree (an `.env`
                // copied in by `.worktreeinclude`, an editor's folder).
                f.ignored_keep = Some(
                    d.ignored_keep
                        .into_iter()
                        .filter(|rel| !same_as_parent(&w.path, &repo.path, rel))
                        .collect(),
                );
            }
            None => f.unknown.push("status".to_string()),
        }
        let head = w.head.as_str();
        if head.is_empty() {
            f.unknown.push("head".to_string());
        } else {
            f.unique = refs::count_commits(self.git, &repo.path, base, head);
            if f.unique.is_none() {
                f.unknown.push("unique".to_string());
            }
            f.in_main = refs::is_ancestor(self.git, &repo.path, head, base).as_option();
            if f.in_main.is_none() {
                f.unknown.push("in_main".to_string());
            }
            f.reachable = if w.branch.is_some() {
                Some(true)
            } else {
                match refs::contained_in_a_ref(self.git, &repo.path, head) {
                    Tri::Unknown => {
                        f.unknown.push("reachable".to_string());
                        None
                    }
                    t => t.as_option(),
                }
            };
        }
        if self.has_remote && !head.is_empty() {
            // Reported, never blocking: the branch stays when its worktree goes.
            f.unpushed = refs::count_unpushed(self.git, &repo.path, head);
        }
        f.pr_at_head =
            f.pr.as_ref()
                .and_then(|p| p.head.as_deref())
                .map(|h| !head.is_empty() && h == head)
                .unwrap_or(false);
        f.touched_h = touched_hours(&w.path, self.now);
        f.recent = f.touched_h.map(|h| h < cfg.recent_hours);
        if f.touched_h.is_none() {
            f.unknown.push("touched".to_string());
        }
        f.submodules = w.path.join(".gitmodules").exists();
        f.holders = inuse::holders(&path, self.snap);
        for u in &self.snap.unknown {
            f.unknown.push(u.clone());
        }
        row(f)
    }
}

/// Shorten a path for the table. The labels come from the config: the worktrees root
/// becomes `worktrees`, the repos root its `~` form, `/private/tmp/` becomes `tmp:`.
pub fn short(p: &Path, cfg: &Config) -> String {
    if let Some(w) = &cfg.worktrees {
        if let Ok(rest) = p.strip_prefix(w) {
            if rest.as_os_str().is_empty() {
                return "worktrees".to_string();
            }
            return Path::new("worktrees").join(rest).display().to_string();
        }
    }
    if let Some(r) = &cfg.repos {
        if let Ok(rest) = p.strip_prefix(r) {
            return Path::new(&paths::tilde(r, cfg.home.as_deref()))
                .join(rest)
                .display()
                .to_string();
        }
    }
    let s = p.display().to_string();
    match s.strip_prefix("/private/tmp/") {
        Some(rest) => format!("tmp:{rest}"),
        None => s,
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The grouped table: one block per action in the order prune, remove, move, keep.
pub fn table(rows: &[Row], cfg: &Config) -> String {
    let mut out = String::new();
    let mut actions: Vec<Action> = rows.iter().map(|r| r.action).collect();
    actions.sort_by_key(|a| a.order());
    actions.dedup();
    for act in actions {
        let mut group: Vec<&Row> = rows.iter().filter(|r| r.action == act).collect();
        group.sort_by(|a, b| {
            a.repo
                .to_lowercase()
                .cmp(&b.repo.to_lowercase())
                .then(a.path.cmp(&b.path))
        });
        out.push_str(&format!(
            "\n{} · {}\n",
            act.as_str().to_uppercase(),
            group.len()
        ));
        for r in group {
            out.push_str(&format!(
                "  {:<20} {:<62} {:<48} {}\n",
                r.repo,
                clip(&short(&r.path, cfg), 62),
                clip(r.branch.as_deref().unwrap_or("(detached)"), 48),
                r.why
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inuse::Strength;

    const POLICY: Policy = Policy {
        recent_hours: 24.0,
        move_strays: true,
    };

    /// A managed, clean, old worktree with one commit of its own and no PR.
    fn base() -> Facts {
        Facts {
            managed: true,
            movable: true,
            tracked: Some(0),
            untracked: Some(0),
            ignored_keep: Some(vec![]),
            unique: Some(1),
            in_main: Some(false),
            reachable: Some(true),
            touched_h: Some(100.0),
            ..Facts::default()
        }
    }

    fn pr(state: &str) -> Option<PrInfo> {
        Some(PrInfo {
            number: 12,
            state: state.to_string(),
            head: Some("abc".into()),
        })
    }

    fn holder(kind: &'static str, strength: Strength, label: &str) -> Holder {
        Holder {
            kind,
            strength,
            label: label.to_string(),
            pid: None,
        }
    }

    fn check(f: Facts, action: Action, why: &str) {
        let d = classify(&f, &POLICY);
        assert_eq!((d.action, d.why.as_str()), (action, why));
    }

    #[test]
    fn k7_missing_folder_is_pruned() {
        check(
            Facts {
                missing: true,
                ..Facts::default()
            },
            Action::Prune,
            "folder is gone",
        );
    }

    #[test]
    fn k8_any_holder_keeps() {
        let f = Facts {
            holders: vec![
                holder("cwd", Strength::Hard, "zsh:9"),
                holder("transcript", Strength::Soft, "claude:planner"),
                holder("process", Strength::Hard, "zsh:9"),
            ],
            in_main: Some(true),
            ..base()
        };
        // The hard holders are named; a soft one alone keeps it too, in its own words.
        check(f, Action::Keep, "in use by zsh:9");
        let f = Facts {
            holders: vec![holder("transcript", Strength::Soft, "claude:planner")],
            in_main: Some(true),
            ..base()
        };
        check(
            f,
            Action::Keep,
            "live session claude:planner mentioned it recently (`wt rm` warns and removes it)",
        );
    }

    #[test]
    fn k9_recent_touch_keeps() {
        check(
            Facts {
                touched_h: Some(0.44),
                in_main: Some(true),
                ..base()
            },
            Action::Keep,
            "touched 0.4h ago (clean waits clean.recent_hours = 24h; `wt rm` removes it now)",
        );
        check(
            Facts {
                touched_h: Some(24.0),
                in_main: Some(true),
                ..base()
            },
            Action::Remove,
            "already in main",
        );
    }

    #[test]
    fn k10_locks() {
        check(
            Facts {
                locked: Some("manual".into()),
                in_main: Some(true),
                ..base()
            },
            Action::Keep,
            "locked: manual",
        );
        check(
            Facts {
                locked: Some(String::new()),
                in_main: Some(true),
                ..base()
            },
            Action::Keep,
            "locked",
        );
        // A stale lock (its process is gone) does not keep the row.
        check(
            Facts {
                locked: Some("agent (pid 99999999)".into()),
                lock_stale: true,
                in_main: Some(true),
                ..base()
            },
            Action::Remove,
            "already in main",
        );
    }

    #[test]
    fn h2_unknown_facts_keep() {
        let f = Facts {
            tracked: None,
            untracked: None,
            ignored_keep: None,
            in_main: Some(true),
            unknown: vec!["status".into(), "cwd".into()],
            ..base()
        };
        check(f, Action::Keep, "unknown: [status, cwd]");
        // unknown touch time: not "long ago"
        let f = Facts {
            touched_h: None,
            in_main: Some(true),
            unknown: vec!["touched".into()],
            ..base()
        };
        check(f, Action::Keep, "unknown: [touched]");
    }

    #[test]
    fn k11_finished_and_saved_is_removed_with_the_right_reason() {
        check(
            Facts {
                in_main: Some(true),
                unique: Some(0),
                ..base()
            },
            Action::Remove,
            "already in main",
        );
        check(
            Facts {
                unique: Some(0),
                ..base()
            },
            Action::Remove,
            "no commits of its own",
        );
        check(
            Facts {
                pr: pr("MERGED"),
                pr_at_head: true,
                ..base()
            },
            Action::Remove,
            "PR #12 merged",
        );
        check(
            Facts {
                pr: pr("CLOSED"),
                pr_at_head: true,
                ..base()
            },
            Action::Remove,
            "PR #12 closed",
        );
        // The text names the real reason, not the PR, when the row is finished for another one.
        check(
            Facts {
                pr: pr("OPEN"),
                in_main: Some(true),
                ..base()
            },
            Action::Remove,
            "already in main",
        );
    }

    #[test]
    fn k5_a_merged_pr_with_newer_commits_is_not_finished() {
        check(
            Facts {
                pr: pr("MERGED"),
                pr_at_head: false,
                ..base()
            },
            Action::Keep,
            "PR #12 merged",
        );
    }

    #[test]
    fn unsaved_work_is_never_removed() {
        check(
            Facts {
                in_main: Some(true),
                unique: Some(0),
                tracked: Some(2),
                ..base()
            },
            Action::Keep,
            "2 changed",
        );
        check(
            Facts {
                in_main: Some(true),
                unique: Some(0),
                untracked: Some(1),
                ..base()
            },
            Action::Keep,
            "1 untracked",
        );
        check(
            Facts {
                in_main: Some(true),
                unique: Some(0),
                ignored_keep: Some(vec![".env".into(), "a".into(), "b".into(), "c".into()]),
                ..base()
            },
            Action::Keep,
            "ignored: .env a b",
        );
        check(
            Facts {
                unique: Some(0),
                reachable: Some(false),
                ..base()
            },
            Action::Keep,
            "detached commits on no branch",
        );
    }

    #[test]
    fn k14_submodules_are_kept() {
        check(
            Facts {
                in_main: Some(true),
                submodules: true,
                ..base()
            },
            Action::Keep,
            "contains submodules",
        );
    }

    #[test]
    fn k12_managed_unfinished_is_kept() {
        check(base(), Action::Keep, "1 commits not in main, no PR");
        check(
            Facts {
                pr: pr("OPEN"),
                ..base()
            },
            Action::Keep,
            "PR #12 open",
        );
        check(
            Facts {
                unique: None,
                in_main: Some(false),
                ..base()
            },
            Action::Keep,
            "unfinished",
        );
    }

    #[test]
    fn k13_strays_are_moved_when_allowed() {
        let stray = Facts {
            managed: false,
            ..base()
        };
        check(stray.clone(), Action::Move, "1 commits not in main, no PR");
        let d = classify(
            &stray,
            &Policy {
                recent_hours: 24.0,
                move_strays: false,
            },
        );
        assert_eq!(d.action, Action::Keep);
        // In one of the repo's own extra folders: kept where it is.
        check(
            Facts {
                managed: false,
                allowed_dir: true,
                ..base()
            },
            Action::Keep,
            "1 commits not in main, no PR",
        );
        // Somewhere wt may not touch: kept, even when finished.
        check(
            Facts {
                managed: false,
                movable: false,
                in_main: Some(true),
                ..base()
            },
            Action::Keep,
            "outside the configured roots",
        );
    }

    fn whole(patterns: &[&str]) -> Vec<Regex> {
        patterns
            .iter()
            .map(|p| Regex::new(&format!("^(?:{p})$")).unwrap())
            .collect()
    }

    #[test]
    fn only_a_reason_in_the_harness_form_names_a_process() {
        let default = whole(crate::config::DEFAULT_STALE_LOCK_PATTERNS);
        let pid = |reason: &str| lock_pid(reason, &default);
        assert_eq!(pid("claude agent agent-1 (pid 4242)"), Some(4242));
        assert_eq!(pid("agent session (pid 77)"), Some(77));
        assert_eq!(pid("(pid 5)"), Some(5));
        // Hand-written reasons are live locks, whatever numbers they hold. v1's search read
        // each of these as a process id.
        assert_eq!(pid("long process 3 of 5, keep"), None);
        assert_eq!(pid("process: 77"), None);
        assert_eq!(pid("PID=5"), None);
        assert_eq!(pid("pid 4242"), None);
        assert_eq!(pid("keep (pid 12) until the release is out"), None);
        assert_eq!(pid("agent (pid 12)\nkeep"), None);
        assert_eq!(pid("manual lock"), None);
        assert_eq!(pid("rapid 5"), None);
        assert_eq!(pid(""), None);
        // Not a process id anybody can have.
        assert_eq!(pid("agent (pid 0)"), None);
        assert_eq!(pid("agent (pid 99999999999999)"), None);
    }

    #[test]
    fn stale_lock_patterns_come_from_the_config() {
        let own = whole(&[r"runner-\d+ pid=(\d+)", r"job (\d+)"]);
        assert_eq!(lock_pid("runner-7 pid=4242", &own), Some(4242));
        assert_eq!(lock_pid("job 9", &own), Some(9));
        assert_eq!(lock_pid("claude agent agent-1 (pid 4242)", &own), None);
        assert_eq!(lock_pid("see runner-7 pid=4242 for details", &own), None);
        // No patterns: no lock is ever stale.
        assert_eq!(lock_pid("claude agent agent-1 (pid 4242)", &[]), None);
    }

    #[test]
    fn o3_path_labels_come_from_the_config() {
        let env = crate::config::Env::from_pairs(&[
            ("HOME", "/vroot/home/user"),
            ("WT_CONFIG", ""),
            ("WT_REPOS_DIR", "/vroot/home/user/src"),
            ("WT_ROOT", "/vroot/home/user/src/worktrees"),
            ("WT_STATE", "/vroot/home/user/.local/state/wt"),
        ]);
        let cfg = Config::load(&env).unwrap();
        let sh = |p: &str| short(Path::new(p), &cfg);
        assert_eq!(
            sh("/vroot/home/user/src/worktrees/app/feature-x"),
            "worktrees/app/feature-x"
        );
        assert_eq!(sh("/vroot/home/user/src/.strays/s1"), "~/src/.strays/s1");
        assert_eq!(sh("/private/tmp/scratch/w"), "tmp:scratch/w");
        assert_eq!(sh("/srv/elsewhere/w"), "/srv/elsewhere/w");
    }

    #[test]
    fn describe_lists_what_is_there() {
        let f = Facts {
            tracked: Some(1),
            untracked: Some(2),
            reachable: Some(false),
            pr: pr("OPEN"),
            ..base()
        };
        assert_eq!(
            describe(&f),
            "1 changed, 2 untracked, detached commits on no branch, PR #12 open"
        );
    }
}

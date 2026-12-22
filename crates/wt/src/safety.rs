//! The root gate. Every operation that changes something outside the state folder
//! passes one of these checks first. No flag overrides them.
//!
//! `vet_removal` is the only place that can build a `RemovalTicket`, and
//! `git::worktree::remove` (the only function that removes a worktree) takes nothing else. `rm`,
//! `clean --apply` and `hook remove` therefore share one checked path.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::config::Config;
use crate::error::{Code, Error, Result};
use crate::git::worktree::Worktree;
use crate::inuse::{Holder, Strength};
use crate::inventory::Facts;
use crate::paths;
use crate::repo::{self, Repo};

fn refuse(message: String) -> Error {
    Error::new(Code::OutsideRoots, message)
}

/// Creating a worktree: the repo is a parent under the repos root and the destination is under
/// the worktrees root or one of that repo's extra folders. Returns the canonical destination.
pub fn gate_create(cfg: &Config, repo: &Repo, dest: &Path) -> Result<PathBuf> {
    repo::require_managed(cfg, repo)?;
    let (_, worktrees) = cfg.roots()?;
    let dest = paths::canon(dest);
    if paths::same(&dest, worktrees, cfg.fold_case) {
        return Err(refuse(format!(
            "{} is the worktrees root itself",
            dest.display()
        )));
    }
    let in_root = paths::under(&dest, worktrees, cfg.fold_case);
    let in_extra = cfg
        .extra_dirs_of(&repo.name, &repo.path)
        .iter()
        .any(|d| paths::under(&dest, d, cfg.fold_case) && !paths::same(&dest, d, cfg.fold_case));
    if in_root || in_extra {
        Ok(dest)
    } else {
        Err(refuse(format!(
            "{} is outside the worktrees root {}",
            dest.display(),
            worktrees.display()
        )))
    }
}

/// Switching, detaching or fast-forwarding a parent: it must be a parent under the repos root.
pub fn gate_parent(cfg: &Config, repo: &Repo) -> Result<()> {
    repo::require_managed(cfg, repo)
}

/// Touching an existing linked worktree (detach, re-attach): it must sit under the worktrees
/// root, one of the repo's extra folders, the repos root or `roots.extra`, and it must not be
/// the parent or a root.
pub fn gate_linked_worktree(cfg: &Config, repo: &Repo, worktree: &Path) -> Result<PathBuf> {
    repo::require_managed(cfg, repo)?;
    let (repos, worktrees) = cfg.roots()?;
    let p = paths::canon(worktree);
    let fold = cfg.fold_case;
    if paths::same(&p, &repo.path, fold)
        || paths::same(&p, repos, fold)
        || paths::same(&p, worktrees, fold)
    {
        return Err(refuse(format!(
            "{} is a parent or a root, not a linked worktree",
            p.display()
        )));
    }
    let allowed = paths::under(&p, worktrees, fold)
        || paths::under(&p, repos, fold)
        || cfg.extra.iter().any(|e| paths::under(&p, e, fold))
        || cfg
            .extra_dirs_of(&repo.name, &repo.path)
            .iter()
            .any(|d| paths::under(&p, d, fold));
    if allowed {
        Ok(p)
    } else {
        Err(refuse(format!(
            "{} is outside the configured roots",
            p.display()
        )))
    }
}

/// Whether a stray worktree sits in a folder `clean` may move it out of (the repos root or
/// `roots.extra`).
pub fn in_movable_root(cfg: &Config, worktree: &Path) -> bool {
    let p = paths::canon(worktree);
    let fold = cfg.fold_case;
    cfg.repos
        .as_deref()
        .map(|r| paths::under(&p, r, fold))
        .unwrap_or(false)
        || cfg.extra.iter().any(|e| paths::under(&p, e, fold))
}

/// The folder a linked worktree's `.git` file points at, when it is `<repo>/.git/worktrees/<id>`
/// and that folder's `gitdir` file points back at the worktree. Both directions must agree.
fn registered_both_ways(repo: &Repo, worktree: &Path) -> bool {
    let dot_git = worktree.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&dot_git) else {
        return false;
    };
    let Some(target) = text.lines().find_map(|l| l.strip_prefix("gitdir:")) else {
        return false;
    };
    let admin = paths::canon(&worktree.join(target.trim()));
    let registry = paths::canon(&repo.path.join(".git/worktrees"));
    if admin.parent() != Some(registry.as_path()) {
        return false;
    }
    let Ok(back) = std::fs::read_to_string(admin.join("gitdir")) else {
        return false;
    };
    let back = Path::new(back.trim());
    let back = if back.is_absolute() {
        back.to_path_buf()
    } else {
        admin.join(back)
    };
    paths::canon(&back) == paths::canon(&dot_git)
}

/// Removing or moving a worktree: the repo is a parent under the repos root; the
/// target is under the worktrees root, one of the repo's extra folders, the repos root or
/// `roots.extra`; it is a registered linked worktree of that repo, checked in both directions;
/// it is not the parent, not a root, not a symlink, and contains no other worktree or root.
/// `all` is the repo's worktree list (the parent first). Returns the canonical target.
pub fn gate_removal(cfg: &Config, repo: &Repo, w: &Worktree, all: &[Worktree]) -> Result<PathBuf> {
    repo::require_managed(cfg, repo)?;
    let (repos, worktrees) = cfg.roots()?;
    let fold = cfg.fold_case;
    if w.bare {
        return Err(refuse(format!(
            "{} is a bare repository, not a linked worktree",
            w.path.display()
        )));
    }
    if std::fs::symlink_metadata(&w.path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(refuse(format!(
            "{} is a symlink; wt removes only real worktree folders",
            w.path.display()
        )));
    }
    let p = paths::canon(&w.path);
    if paths::same(&p, &repo.path, fold) {
        return Err(refuse(format!(
            "{} is the parent checkout of {}; wt never removes a parent",
            p.display(),
            repo.name
        )));
    }
    if cfg.is_parent_path(&p) && p.join(".git").is_dir() {
        return Err(refuse(format!(
            "{} is a parent checkout; wt never removes a parent",
            p.display()
        )));
    }
    let extra_dirs = cfg.extra_dirs_of(&repo.name, &repo.path);
    let mut roots: Vec<&Path> = vec![repos, worktrees];
    roots.extend(cfg.extra.iter().map(PathBuf::as_path));
    roots.extend(extra_dirs.iter().map(PathBuf::as_path));
    if let Some(state) = cfg.state.as_deref() {
        roots.push(state);
    }
    // Not a root, and no root inside it.
    if let Some(r) = roots.iter().find(|r| paths::under(r, &p, fold)) {
        return Err(refuse(format!(
            "{} is or contains the configured folder {}",
            p.display(),
            r.display()
        )));
    }
    let allowed = paths::under(&p, worktrees, fold)
        || paths::under(&p, repos, fold)
        || cfg.extra.iter().any(|e| paths::under(&p, e, fold))
        || extra_dirs.iter().any(|d| paths::under(&p, d, fold));
    if !allowed {
        return Err(refuse(format!(
            "{} is outside the configured roots; wt removes nothing there",
            p.display()
        ))
        .hint("add its folder to roots.extra if wt should manage it"));
    }
    let listed = all
        .iter()
        .skip(1)
        .any(|o| paths::same(&paths::canon(&o.path), &p, fold));
    if !listed {
        return Err(refuse(format!(
            "{} is not a linked worktree of {}",
            p.display(),
            repo.name
        )));
    }
    if let Some(inner) = all.iter().find(|o| {
        let op = paths::canon(&o.path);
        !paths::same(&op, &p, fold) && paths::under(&op, &p, fold)
    }) {
        return Err(refuse(format!(
            "{} contains another worktree ({})",
            p.display(),
            inner.path.display()
        )));
    }
    // A folder that is gone has no `.git` file to check; only its registration is dropped.
    if w.path.exists() && !registered_both_ways(repo, &p) {
        return Err(refuse(format!(
            "{} is not registered as a linked worktree of {} in both directions",
            p.display(),
            repo.name
        )));
    }
    Ok(p)
}

#[derive(Debug, Clone, Default)]
pub struct RemoveOpts {
    /// The user passed `--force`. Only valid with a reason.
    pub force: bool,
    pub reason: Option<String>,
    /// Soft signals (a recent touch, a transcript that names the worktree) block instead of
    /// warn: `clean`, `rm --strict`, `rm.soft_signals = "block"`.
    pub soft_block: bool,
}

/// Permission to remove one worktree. Only `vet_removal` can build it.
#[derive(Debug, Clone)]
pub struct RemovalTicket {
    repo: PathBuf,
    path: PathBuf,
    canon: PathBuf,
    head: String,
    branch: Option<String>,
    missing: bool,
    force: bool,
    reason: Option<String>,
    overrode: Vec<String>,
    snapshot: bool,
    rescue_head: bool,
    git_force: bool,
    unlock: bool,
    ignored: Vec<String>,
    warnings: Vec<(String, String)>,
}

impl RemovalTicket {
    /// The parent checkout.
    pub fn repo(&self) -> &Path {
        &self.repo
    }
    /// The worktree as git lists it.
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn canon(&self) -> &Path {
        &self.canon
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }
    /// The folder is gone; only the registration is dropped.
    pub fn missing(&self) -> bool {
        self.missing
    }
    pub fn forced(&self) -> bool {
        self.force
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    /// The refusals `--force` overrode: `in_use`, `soft`, `unsaved`, `ignored`, `unreachable`,
    /// `submodules`.
    pub fn overrode(&self) -> &[String] {
        &self.overrode
    }
    /// Uncommitted work has to be saved to a rescue ref before the removal.
    pub fn needs_snapshot(&self) -> bool {
        self.snapshot
    }
    /// HEAD is on no ref and needs a rescue ref.
    pub fn needs_head_rescue(&self) -> bool {
        self.rescue_head
    }
    /// `git worktree remove` needs `--force` (uncommitted work or submodules, user-forced).
    pub fn git_force(&self) -> bool {
        self.git_force
    }
    /// The lock is stale and is released first.
    pub fn unlock_first(&self) -> bool {
        self.unlock
    }
    /// Ignored files worth keeping that a forced removal deletes; they go to the log.
    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }
    /// Signals that did not block: (code, message).
    pub fn warnings(&self) -> &[(String, String)] {
        &self.warnings
    }
}

/// Facts that `rm` does not need: whether the branch is finished decides `clean`, not `rm`.
const UNKNOWN_IGNORED: &[&str] = &["unique", "in_main", "unpushed"];
/// Facts behind soft signals only.
const UNKNOWN_SOFT: &[&str] = &["touched", "transcripts", "process names"];

pub fn holders_json(holders: &[&Holder]) -> Value {
    Value::Array(
        holders
            .iter()
            .map(|h| json!({"kind": h.kind, "strength": h.strength.as_str(), "label": h.label, "pid": h.pid, "fix": h.fix()}))
            .collect(),
    )
}

fn labels(holders: &[&Holder]) -> String {
    let mut l: Vec<&str> = holders.iter().map(|h| h.label.as_str()).collect();
    l.sort_unstable();
    l.dedup();
    l.join(", ")
}

/// Decide whether one worktree may be removed. `facts` must have been gathered
/// right before this call. The order of the refusals is fixed: the root gate (exit 5, never
/// overridden), a fact that could not be read (9, never), a live lock (4, never), a hard
/// holder (4), a soft signal when those block (4), unsaved work (3), submodules (3).
pub fn vet_removal(
    cfg: &Config,
    repo: &Repo,
    w: &Worktree,
    all: &[Worktree],
    facts: &Facts,
    opts: &RemoveOpts,
) -> Result<RemovalTicket> {
    let canon = gate_removal(cfg, repo, w, all)?;
    let force = opts.force;
    if force
        && opts
            .reason
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return Err(Error::usage("--force needs --reason \"<why>\""));
    }
    let shown = canon.display();
    let mut t = RemovalTicket {
        repo: repo.path.clone(),
        path: w.path.clone(),
        canon: canon.clone(),
        head: w.head.clone(),
        branch: w.branch.clone(),
        missing: facts.missing,
        force,
        reason: opts.reason.clone().filter(|_| force),
        overrode: Vec::new(),
        snapshot: false,
        rescue_head: false,
        git_force: false,
        unlock: false,
        ignored: Vec::new(),
        warnings: Vec::new(),
    };
    let live_lock = |reason: &str| {
        let why = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        Error::new(Code::Locked, format!("{shown} is locked{why}")).hint(format!(
            "git -C {} worktree unlock {}",
            repo.path.display(),
            w.path.display()
        ))
    };
    if facts.missing {
        // Only the registration is left. A lock on it is still respected.
        match (&facts.locked, facts.lock_stale) {
            (Some(reason), false) => return Err(live_lock(reason)),
            (Some(_), true) => t.unlock = true,
            (None, _) => {}
        }
        return Ok(t);
    }
    let blocking: Vec<&str> = facts
        .unknown
        .iter()
        .map(String::as_str)
        .filter(|u| !UNKNOWN_IGNORED.contains(u) && !UNKNOWN_SOFT.contains(u))
        .collect();
    if blocking.contains(&crate::inventory::GIT_FILE) {
        return Err(Error::new(
            Code::Unverified,
            format!("{shown}: its .git file is missing or broken, so git can't check it; nothing was removed"),
        )
        .hint("`wt rm` names the command that puts the file back")
        .detail("unknown", json!(blocking)));
    }
    if blocking.contains(&crate::inventory::UNREADABLE_INSIDE) {
        return Err(unreadable_folders(&canon, &facts.unreadable));
    }
    if !blocking.is_empty() {
        return Err(Error::new(
            Code::Unverified,
            format!(
                "{shown}: could not verify [{}]; nothing was removed",
                blocking.join(", ")
            ),
        )
        .hint("fix the cause and run again (`wt doctor` checks git, ps and lsof); --force does not override this")
        .detail("unknown", json!(blocking)));
    }
    match (&facts.locked, facts.lock_stale) {
        (Some(reason), false) => return Err(live_lock(reason)),
        (Some(_), true) => t.unlock = true,
        (None, _) => {}
    }
    let hard: Vec<&Holder> = facts
        .holders
        .iter()
        .filter(|h| h.strength == Strength::Hard)
        .collect();
    if !hard.is_empty() {
        if !force {
            return Err(Error::new(
                Code::InUse,
                format!(
                    "{shown} is in use by {}; nothing was removed: {}",
                    labels(&hard),
                    crate::inuse::fixes(&hard)
                ),
            )
            .hint("then run wt rm again; or, if nothing there needs the folder, pass --force --reason \"<why>\"")
            .detail("holders", holders_json(&hard)));
        }
        t.overrode.push("in_use".to_string());
    }
    // Soft signals: a transcript that names the worktree, a recent touch, and the facts behind
    // them when they could not be read.
    let soft: Vec<&Holder> = facts
        .holders
        .iter()
        .filter(|h| h.strength == Strength::Soft)
        .collect();
    let mut soft_notes: Vec<(String, String)> = Vec::new();
    let (shells, named): (Vec<&Holder>, Vec<&Holder>) =
        soft.iter().partition(|h| h.kind == "shell");
    if !named.is_empty() {
        soft_notes.push((
            "mentioned".to_string(),
            format!("a live session mentioned it recently: {}", labels(&named)),
        ));
    }
    if !shells.is_empty() {
        soft_notes.push(("idle_shell".to_string(), crate::inuse::fixes(&shells)));
    }
    if let Some(h) = facts.touched_h.filter(|h| *h < cfg.recent_hours) {
        soft_notes.push(("recent".to_string(), format!("touched {h:.1}h ago")));
    }
    let soft_unknown: Vec<&str> = facts
        .unknown
        .iter()
        .map(String::as_str)
        .filter(|u| UNKNOWN_SOFT.contains(u))
        .collect();
    if !soft_unknown.is_empty() {
        soft_notes.push((
            "unverified".to_string(),
            format!("could not read [{}]", soft_unknown.join(", ")),
        ));
    }
    if !soft_notes.is_empty() {
        if opts.soft_block && !force {
            let text: Vec<&str> = soft_notes.iter().map(|(_, m)| m.as_str()).collect();
            // Only facts that could not be read: "unverified", not "in use".
            let seen = soft_notes.iter().any(|(c, _)| c != "unverified");
            let code = if seen { Code::InUse } else { Code::Unverified };
            return Err(
                Error::new(code, format!("{shown} may be in use: {}", text.join("; ")))
                    .hint("wait, or pass --force --reason \"<why>\"")
                    .detail("holders", holders_json(&soft)),
            );
        }
        if opts.soft_block {
            t.overrode.push("soft".to_string());
        }
        t.warnings.extend(soft_notes);
    }
    // Unsaved work, all of it in one message.
    let dirty = facts.tracked.unwrap_or(0) > 0 || facts.untracked.unwrap_or(0) > 0;
    let ignored = facts.ignored_keep.clone().unwrap_or_default();
    let unreachable = facts.reachable == Some(false);
    if dirty || !ignored.is_empty() || unreachable {
        if !force {
            return Err(Error::new(
                Code::Unsaved,
                format!(
                    "{shown} has unsaved work ({})",
                    crate::inventory::describe_unsaved(facts)
                ),
            )
            .hint(
                "commit it, move it out, or delete it, then run wt rm again; or pass --force --reason \"<why>\" (a rescue ref keeps what git can keep; ignored files are lost)",
            ));
        }
        if dirty {
            t.snapshot = true;
            t.git_force = true;
            t.overrode.push("unsaved".to_string());
        }
        if !ignored.is_empty() {
            t.overrode.push("ignored".to_string());
            t.ignored = ignored;
        }
        if unreachable {
            t.rescue_head = true;
            t.overrode.push("unreachable".to_string());
        }
    }
    if facts.submodules {
        if !force {
            return Err(Error::new(
                Code::Submodules,
                format!("{shown} contains submodules; git removes such a worktree only when forced, and wt does not look inside the submodules"),
            )
            .hint("check the submodules yourself, then pass --force --reason \"<why>\""));
        }
        t.git_force = true;
        t.overrode.push("submodules".to_string());
    }
    Ok(t)
}

/// A worktree with folders this process can't look inside (`rel`, relative to it): what is in
/// them was never checked, so nothing is removed. `--force` doesn't override it.
pub fn unreadable_folders(worktree: &Path, rel: &[String]) -> Error {
    let mut named: Vec<&str> = rel.iter().take(5).map(String::as_str).collect();
    let more = format!("and {} more", rel.len().saturating_sub(5));
    if rel.len() > 5 {
        named.push(&more);
    }
    let full: Vec<String> = rel
        .iter()
        .take(5)
        .map(|r| worktree.join(r).display().to_string())
        .collect();
    Error::new(
        Code::Unverified,
        format!(
            "{}: wt can't look inside {} (no permission to read), so it can't tell what in there would be lost; nothing was removed",
            worktree.display(),
            named.join(", ")
        ),
    )
    .hint(format!(
        "look inside; if it is yours, give yourself access with chmod -R u+rwX {}, then run wt rm again; --force does not override this",
        full.join(" ")
    ))
    .detail("unreadable", json!(rel))
}

/// One line of `wt rm --explain`.
#[derive(Debug, Clone)]
pub struct Check {
    pub check: &'static str,
    /// `ok`, `warns` or `blocks`.
    pub result: &'static str,
    pub text: String,
}

/// Every check `vet_removal` makes, with its result, in its order. Pure; `vet_removal` decides,
/// this only explains.
pub fn explain(
    cfg: &Config,
    repo: &Repo,
    w: &Worktree,
    all: &[Worktree],
    facts: &Facts,
    opts: &RemoveOpts,
) -> Vec<Check> {
    let mut out = Vec::new();
    let mut add = |check: &'static str, result: &'static str, text: String| {
        out.push(Check {
            check,
            result,
            text,
        })
    };
    let overridable = |blocks: bool| match (blocks, opts.force) {
        (false, _) => "ok",
        (true, true) => "forced",
        (true, false) => "blocks",
    };
    match gate_removal(cfg, repo, w, all) {
        Ok(_) => add(
            "roots",
            "ok",
            format!(
                "a linked worktree of {}, inside the configured roots",
                repo.name
            ),
        ),
        Err(e) => add("roots", "blocks", e.message),
    }
    if facts.missing {
        add(
            "folder",
            "ok",
            "the folder is gone; only its registration is dropped".into(),
        );
    }
    let blocking: Vec<&str> = facts
        .unknown
        .iter()
        .map(String::as_str)
        .filter(|u| !UNKNOWN_IGNORED.contains(u) && !UNKNOWN_SOFT.contains(u))
        .collect();
    let soft_unknown: Vec<&str> = facts
        .unknown
        .iter()
        .map(String::as_str)
        .filter(|u| UNKNOWN_SOFT.contains(u))
        .collect();
    if blocking.contains(&crate::inventory::GIT_FILE) {
        add("facts", "blocks", "its .git file is missing or broken (a removal that stopped halfway?); `wt rm` says how to put it back".into());
    } else if blocking.contains(&crate::inventory::UNREADABLE_INSIDE) {
        add(
            "facts",
            "blocks",
            format!(
                "wt can't look inside {} (no permission to read)",
                facts.unreadable.join(", ")
            ),
        );
    } else if !blocking.is_empty() {
        add(
            "facts",
            "blocks",
            format!(
                "could not read [{}]; `wt doctor` checks git, ps and lsof",
                blocking.join(", ")
            ),
        );
    } else if !soft_unknown.is_empty() {
        add(
            "facts",
            "warns",
            format!("could not read [{}]", soft_unknown.join(", ")),
        );
    } else {
        add("facts", "ok", "every fact could be read".into());
    }
    match (&facts.locked, facts.lock_stale) {
        (Some(r), false) => add(
            "lock",
            "blocks",
            format!(
                "locked ({}); release it with: git -C {} worktree unlock {}",
                if r.is_empty() { "no reason given" } else { r },
                repo.path.display(),
                w.path.display()
            ),
        ),
        (Some(r), true) => add(
            "lock",
            "ok",
            format!("locked by a process that is gone ({r}); released first"),
        ),
        (None, _) => add("lock", "ok", "not locked".into()),
    }
    let hard: Vec<&Holder> = facts
        .holders
        .iter()
        .filter(|h| h.strength == Strength::Hard)
        .collect();
    let soft: Vec<&Holder> = facts
        .holders
        .iter()
        .filter(|h| h.strength == Strength::Soft)
        .collect();
    if !hard.is_empty() {
        add("in use", overridable(true), crate::inuse::fixes(&hard));
    } else if !soft.is_empty() {
        add(
            "in use",
            if opts.soft_block && !opts.force {
                "blocks"
            } else {
                "warns"
            },
            crate::inuse::fixes(&soft),
        );
    } else {
        add(
            "in use",
            "ok",
            "no process, live session, pane or config file holds it".into(),
        );
    }
    match facts.touched_h {
        Some(h) if h < cfg.recent_hours => add(
            "recent",
            if opts.soft_block && !opts.force {
                "blocks"
            } else {
                "warns"
            },
            format!("last commit or checkout {h:.1}h ago"),
        ),
        Some(h) => add(
            "recent",
            "ok",
            format!("last commit or checkout {h:.1}h ago"),
        ),
        None => {}
    }
    let dirty = facts.tracked.unwrap_or(0) > 0 || facts.untracked.unwrap_or(0) > 0;
    let ignored = facts.ignored_keep.as_ref().is_some_and(|k| !k.is_empty());
    let unsaved = dirty || ignored || facts.reachable == Some(false);
    if facts.missing {
    } else if unsaved {
        add(
            "unsaved",
            overridable(true),
            crate::inventory::describe_unsaved(facts),
        );
    } else {
        add(
            "unsaved",
            "ok",
            "no changed or untracked files, no ignored files worth keeping, HEAD on a branch or a ref".into(),
        );
    }
    if !facts.missing {
        add(
            "submodules",
            overridable(facts.submodules),
            if facts.submodules {
                "it has a .gitmodules file".into()
            } else {
                "none".into()
            },
        );
    }
    match facts.unpushed {
        Some(n) if n > 0 => add(
            "unpushed",
            "warns",
            format!("{n} commits on no remote; the branch keeps them"),
        ),
        _ => {}
    }
    out
}

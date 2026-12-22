//! Local history: when `<root>/.git` exists, publishing commits the
//! artifact's folder, and the serving process commits whatever else has been still for a while.
//!
//! One function runs git, and its argument is an enum of the five subcommands this crate may
//! use. `push`, `fetch`, `pull`, `remote` and `clone` cannot be built.

use crate::config::{Config, HistoryMode};
use crate::exec;
use crate::serve::watch;
use crate::store::{Store, TRASH};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

const LIMIT: Duration = Duration::from_secs(60);

/// Variables that point git at another repository, index or object store.
const REDIRECTS: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
    "GIT_EXEC_PATH",
];

/// Everything this crate may ask of git.
enum Git<'a> {
    /// `status --porcelain -z --untracked-files=all -- <paths>`; no paths means everything but
    /// the trash.
    Status(&'a [String]),
    /// `add -A -- <paths>`; no paths means everything but the trash.
    Add(&'a [String]),
    /// `diff --cached --quiet -- <paths>`: exit 1 when something is staged.
    DiffCached(&'a [String]),
    /// `commit -q -m <message> -- <paths>`.
    Commit(&'a str, &'a [String]),
    /// `rev-parse --is-inside-work-tree`.
    RevParse,
}

/// Temporary files of a write or an `add` in progress, or left by a killed one
/// (`.<pid>.<rand>.tmp`): never committed.
const TEMP_FILES: &str = ":(exclude,glob)**/.*.tmp";

fn scope(paths: &[String]) -> Vec<String> {
    let mut out = if paths.is_empty() { vec![".".into(), format!(":(exclude){TRASH}")] } else { paths.to_vec() };
    out.push(TEMP_FILES.into());
    out
}

fn git(cfg: &Config, root: &Path, what: Git) -> std::io::Result<exec::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root);
    // A background commit must not run the repository's hooks, wait for a signing key or prompt.
    cmd.args(["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false"]);
    match what {
        Git::Status(paths) => {
            cmd.args(["status", "--porcelain", "-z", "--untracked-files=all", "--"]).args(scope(paths));
        }
        Git::Add(paths) => {
            cmd.args(["add", "-A", "--"]).args(scope(paths));
        }
        Git::DiffCached(paths) => {
            cmd.args(["diff", "--cached", "--quiet", "--"]).args(scope(paths));
        }
        Git::Commit(message, paths) => {
            cmd.args(["commit", "-q", "-m", message, "--"]).args(scope(paths));
        }
        Git::RevParse => {
            cmd.args(["rev-parse", "--is-inside-work-tree"]);
        }
    }
    cmd.env_clear().envs(cfg.env.0.iter().filter(|(k, _)| !REDIRECTS.contains(&k.as_str())));
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0");
    exec::run(&mut cmd, LIMIT)
}

/// The resolved root when history is on: `history.mode = "auto"` and `<root>/.git` exists.
/// This crate never creates the repository.
pub fn enabled(store: &Store) -> Option<PathBuf> {
    if store.config().history_mode != HistoryMode::Auto {
        return None;
    }
    let (_, root) = store.root().ok()??;
    root.join(".git").exists().then_some(root)
}

/// Whether git itself sees a work tree at the root.
pub fn is_work_tree(store: &Store) -> bool {
    enabled(store).is_some_and(|root| git(store.config(), &root, Git::RevParse).is_ok_and(|o| o.ok()))
}

/// Commit `paths` (relative to the root; none means everything but the trash) with `message`.
/// `Ok(true)` when a commit was made, `Ok(false)` when history is off or nothing changed.
pub fn commit(store: &Store, paths: &[String], message: &str) -> Result<bool, String> {
    let Some(root) = enabled(store) else {
        return Ok(false);
    };
    let cfg = store.config();
    let step = |what: Git, name: &str| -> Result<exec::Output, String> {
        let out = git(cfg, &root, what).map_err(|e| format!("git {name}: {e}"))?;
        if out.timed_out {
            return Err(format!("git {name}: no answer within {} s", LIMIT.as_secs()));
        }
        Ok(out)
    };
    // Nothing to commit, which includes a folder that was never committed and is gone now (an
    // artifact made a moment ago and then removed): `git add` would call that an error.
    let status = step(Git::Status(paths), "status")?;
    if status.ok() && status.stdout.is_empty() {
        return Ok(false);
    }
    let add = step(Git::Add(paths), "add")?;
    if !add.ok() {
        return Err(format!("git add: {}", add.stderr_text().trim()));
    }
    if step(Git::DiffCached(paths), "diff")?.ok() {
        return Ok(false);
    }
    let done = step(Git::Commit(message, paths), "commit")?;
    if done.ok() {
        Ok(true)
    } else {
        Err(format!("git commit: {}", done.stderr_text().trim()))
    }
}

/// Folders (`<category>/<slug>`, or a shorter path for a file higher up) with changes that are
/// not committed, sorted.
pub fn changed_folders(store: &Store) -> Result<Vec<String>, String> {
    let Some(root) = enabled(store) else {
        return Ok(Vec::new());
    };
    let out = git(store.config(), &root, Git::Status(&[])).map_err(|e| format!("git status: {e}"))?;
    if !out.ok() {
        return Err(format!("git status: {}", out.stderr_text().trim()));
    }
    let text = out.stdout_text();
    let mut folders = std::collections::BTreeSet::new();
    let mut entries = text.split('\0');
    while let Some(entry) = entries.next() {
        if entry.len() <= 3 {
            continue;
        }
        // A rename or copy is followed by the path it came from; that one is skipped.
        if entry.starts_with('R') || entry.starts_with('C') {
            entries.next();
        }
        let path = &entry[3..];
        if path == TRASH || path.starts_with(".trash/") {
            continue;
        }
        folders.insert(path.split('/').take(2).collect::<Vec<_>>().join("/"));
    }
    Ok(folders.into_iter().collect())
}

/// `auto: a, b, … (+N more)`, the message of the catch-all commit.
pub fn auto_message(folders: &[String]) -> String {
    let shown: Vec<&str> = folders.iter().take(8).map(String::as_str).collect();
    let more = folders.len().saturating_sub(8);
    let tail = if more > 0 { format!(" (+{more} more)") } else { String::new() };
    format!("auto: {}{tail}", shown.join(", "))
}

/// One round of the catch-all: commit everything that changed, once every changed folder has
/// been still for `history.quiet_seconds`. Returns the message of the commit it made.
pub fn catch_all(store: &Store) -> Result<Option<String>, String> {
    let Some(root) = enabled(store) else {
        return Ok(None);
    };
    let folders = changed_folders(store)?;
    if folders.is_empty() {
        return Ok(None);
    }
    let mut newest: i128 = 0;
    for f in &folders {
        let p = root.join(f);
        let ns = match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {
                crate::paths::Dir::open_path_nofollow(&p).map(|d| watch::signature(&d).1).unwrap_or(0)
            }
            Ok(m) => m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as i128),
            Err(_) => 0,
        };
        newest = newest.max(ns);
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
    if now - newest < i128::from(store.config().quiet_seconds) * 1_000_000_000 {
        return Ok(None);
    }
    let message = auto_message(&folders);
    Ok(commit(store, &[], &message)?.then_some(message))
}

/// The catch-all loop of the serving process: a failure is one line on stderr and
/// the loop goes on. Ends when `stop` is set.
pub fn run_loop(store: &Store, stop: &AtomicBool) {
    let every = Duration::from_secs(store.config().every_seconds);
    loop {
        let start = std::time::Instant::now();
        while start.elapsed() < every {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100).min(every));
        }
        if let Err(e) = catch_all(store) {
            eprintln!("{} autocommit: {e}", crate::util::now_iso());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g5_auto_message_names_eight_folders() {
        let few: Vec<String> = ["a/x", "b/y"].iter().map(|s| s.to_string()).collect();
        assert_eq!(auto_message(&few), "auto: a/x, b/y");
        let many: Vec<String> = (0..11).map(|i| format!("c/s{i:02}")).collect();
        assert_eq!(auto_message(&many), "auto: c/s00, c/s01, c/s02, c/s03, c/s04, c/s05, c/s06, c/s07 (+3 more)");
    }
}

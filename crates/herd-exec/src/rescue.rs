//! The rescue herd keeps of a worktree before `wt rm` removes it (profile.md section 3,
//! "`[cleanup]`", "Rescues"): `wt rm` deletes the worktree's folder with everything in it,
//! the ignored files `wt` reads as made again by a build included, so nothing of it would be
//! left to look at.
//!
//! A rescue is two things, kept for `[cleanup] rescue_days`:
//!
//! - a ref in the repository, `refs/herd/rescue/<item>/<head, 12 characters>` (the session's
//!   id in place of the item when there is none), on the worktree's head, so its commits stay
//!   reachable after the branch goes;
//! - a folder `state/rescue/<made_at>-<session>/` with `rescue.json` (what was kept and
//!   where), `files/` (the worktree's ignored files, smallest first, at most
//!   `[cleanup] rescue_max_mb` in all) and `left-out.txt` (every ignored path it didn't copy,
//!   one path and size or reason a line: past the cap, links, what it couldn't read, names
//!   that aren't UTF-8, sockets and the like, and, one line each, the folders a build makes
//!   again, which it never copies).
//!
//! A copy that fails for any reason but the file being gone or unreadable (a full disk, an
//! I/O error) fails the rescue, and with it the removal.
//!
//! [`prune`] drops a rescue older than `rescue_days`: its ref, then its folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

/// The folder of every rescue: `state/rescue/`.
pub fn dir(home: &herd_protocol::Home) -> PathBuf {
    home.state_dir().join("rescue")
}

/// The namespace of rescue refs.
pub const REFS: &str = "refs/herd/rescue/";

/// What one rescue kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rescue {
    /// Its folder.
    pub dir: PathBuf,
    /// The ref on the worktree's head.
    pub reference: String,
    /// The worktree's head.
    pub head: String,
    /// Ignored files copied.
    pub copied: usize,
    /// Ignored paths left out, not counting the folders a build makes again.
    pub left_out: usize,
}

/// What `wt` reads as made again by a build (its `clean.regenerable_names` and
/// `clean.regenerable_suffixes`): a path with a part named so, or ending so. A rescue copies
/// none of it and names it once in `left-out.txt`. Empty: everything is copied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rebuilt {
    /// A path part with one of these names (`node_modules`, `target`).
    pub names: Vec<String>,
    /// A path part that ends in one of these (`.pyc`).
    pub suffixes: Vec<String>,
}

impl Rebuilt {
    fn part(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
            || self.suffixes.iter().any(|s| name.ends_with(s.as_str()))
    }

    /// The first part of `rel` (a path inside the worktree) a build makes again, and the path
    /// up to it.
    fn under<'a>(&self, rel: &'a str) -> Option<&'a str> {
        let mut end = 0;
        for part in rel.split('/') {
            end += part.len();
            if !part.is_empty() && self.part(part) {
                return Some(&rel[..end]);
            }
            end += 1;
        }
        None
    }
}

/// The most `left-out.txt` holds; past it, one line says how many more there were.
const LEFT_OUT_MAX: usize = 256 * 1024;

/// What a rescue is for: the worktree, and the names the ref and folder take.
pub struct Ask<'a> {
    /// The worktree's folder.
    pub worktree: &'a Path,
    /// The session whose worktree it is.
    pub session: &'a str,
    /// The item id (`plan/key`), when the session has one.
    pub item: Option<&'a str>,
    /// The folder of every rescue ([`dir`]).
    pub root: &'a Path,
    /// herd's clock now, in ms.
    pub now: i64,
    /// The most of the ignored files to copy, in bytes.
    pub max_bytes: u64,
    /// What a build makes again: never copied.
    pub rebuilt: &'a Rebuilt,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            err.lines().next().unwrap_or("").trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// A piece of a ref name herd writes: letters, digits, `.`, `_` and `-`, not starting with
/// `.` and not ending in `.lock`.
fn ref_part(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with(".lock")
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The rescue ref for a worktree at `head`: under the item's id, else the session's.
pub fn ref_name(item: Option<&str>, session: &str, head: &str) -> String {
    let short: String = head.chars().take(12).collect();
    let under = item
        .filter(|i| i.split('/').all(ref_part))
        .unwrap_or(session);
    format!("{REFS}{under}/{short}")
}

/// One ignored path of a worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Found {
    /// A file to copy, and its size.
    File(u64),
    /// Not copied, for this reason.
    Skip(&'static str),
    /// A folder a build makes again: not copied, and not counted as left out.
    Rebuilt,
}

/// The worktree's ignored paths, relative to it: every file under an ignored folder, and
/// everything not copied with why. A link is never followed.
fn ignored(worktree: &Path, rebuilt: &Rebuilt) -> Result<Vec<(String, Found)>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored=matching",
            "--untracked-files=normal",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // Its warnings in the words read below.
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err("git status failed".into());
    }
    let mut files = Vec::new();
    for entry in out.stdout.split(|b| *b == 0) {
        let Some(rel) = entry.strip_prefix(b"!! ") else {
            continue;
        };
        let rel = match std::str::from_utf8(rel) {
            Ok(r) => r.trim_end_matches('/'),
            Err(_) => {
                let lossy = String::from_utf8_lossy(rel).into_owned();
                files.push((lossy, Found::Skip("name is not UTF-8")));
                continue;
            }
        };
        walk(worktree, rel, rebuilt, &mut files);
    }
    // A folder git couldn't open: what is in it, it never listed.
    const MARK: &str = "could not open directory '";
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        if let Some(rest) = line.find(MARK).map(|i| &line[i + MARK.len()..]) {
            if let Some(end) = rest.rfind("':") {
                let rel = rest[..end].trim_end_matches('/').to_string();
                files.push((rel, Found::Skip("a folder herd can't read")));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);
    Ok(files)
}

fn walk(root: &Path, rel: &str, rebuilt: &Rebuilt, out: &mut Vec<(String, Found)>) {
    if let Some(top) = rebuilt.under(rel) {
        out.push((top.to_string(), Found::Rebuilt));
        return;
    }
    let p = root.join(rel);
    let meta = match std::fs::symlink_metadata(&p) {
        Ok(m) => m,
        // Gone meanwhile (a build's), or in a folder herd can't enter.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            out.push((rel.to_string(), Found::Skip("herd can't read it")));
            return;
        }
    };
    let t = meta.file_type();
    if t.is_symlink() {
        out.push((rel.to_string(), Found::Skip("link")));
    } else if t.is_dir() {
        let Ok(rd) = std::fs::read_dir(&p) else {
            out.push((rel.to_string(), Found::Skip("a folder herd can't read")));
            return;
        };
        for e in rd {
            let Ok(e) = e else {
                out.push((rel.to_string(), Found::Skip("a folder herd can't read")));
                continue;
            };
            match e.file_name().to_str() {
                Some(name) => walk(root, &format!("{rel}/{name}"), rebuilt, out),
                None => out.push((
                    format!("{rel}/{}", e.file_name().to_string_lossy()),
                    Found::Skip("name is not UTF-8"),
                )),
            }
        }
    } else if t.is_file() {
        out.push((rel.to_string(), Found::File(meta.len())));
    } else {
        use std::os::unix::fs::FileTypeExt;
        let what = if t.is_socket() {
            "socket"
        } else if t.is_fifo() {
            "fifo"
        } else {
            "special file"
        };
        out.push((rel.to_string(), Found::Skip(what)));
    }
}

/// Copies `from` to `to`. Ok(Some(why)): left out, because `from` is gone or herd can't read
/// it. Err: anything else (a full disk, an I/O error), which fails the rescue.
fn copy(from: &Path, to: &Path) -> Result<Option<String>, String> {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    match std::fs::File::open(from) {
        Err(e) if matches!(e.kind(), NotFound | PermissionDenied) => {
            return Ok(Some(e.kind().to_string()))
        }
        Err(e) => return Err(format!("{}: {e}", from.display())),
        Ok(_) => {}
    }
    match std::fs::copy(from, to) {
        Ok(_) => Ok(None),
        Err(e) => {
            let _ = std::fs::remove_file(to);
            if !from.exists() {
                return Ok(Some(NotFound.to_string()));
            }
            Err(format!(
                "copying {} to {}: {e}",
                from.display(),
                to.display()
            ))
        }
    }
}

/// Keeps the rescue of `ask.worktree`: the ref first, then its ignored files. None: there is
/// no git worktree to rescue (only `wt`'s registration is left, or the folder has no `.git`
/// of its own, so git would answer for a repository around it). Err: herd kept no rescue, and
/// the worktree must stay.
pub fn keep(ask: &Ask<'_>) -> Result<Option<Rescue>, String> {
    let wt = ask.worktree;
    if !wt.exists() || std::fs::symlink_metadata(wt.join(".git")).is_err() {
        return Ok(None);
    }
    let head = git(wt, &["rev-parse", "--verify", "HEAD"])?;
    let common = git(wt, &["rev-parse", "--git-common-dir"])?;
    let common = {
        let c = PathBuf::from(&common);
        let c = if c.is_absolute() { c } else { wt.join(c) };
        std::fs::canonicalize(&c).unwrap_or(c)
    };
    let reference = ref_name(ask.item, ask.session, &head);
    let had_ref = git(wt, &["rev-parse", "--verify", "-q", &reference]).is_ok();
    git(wt, &["update-ref", &reference, &head])?;
    let dir = ask.root.join(format!("{}-{}", ask.now, ask.session));
    let kept = copy_and_record(ask, &dir, &reference, &head, &common);
    if kept.is_err() {
        // No rescue.json, so `prune` would never find these: take them back.
        let _ = std::fs::remove_dir_all(&dir);
        if !had_ref && !named_by_a_rescue(ask.root, &reference) {
            let _ = git(wt, &["update-ref", "-d", &reference]);
        }
    }
    kept.map(Some)
}

/// Copies the ignored files of `ask.worktree` into `dir/files/` and writes `rescue.json`.
fn copy_and_record(
    ask: &Ask<'_>,
    dir: &Path,
    reference: &str,
    head: &str,
    common: &Path,
) -> Result<Rescue, String> {
    let wt = ask.worktree;
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files = ignored(wt, ask.rebuilt)?;
    // Smallest first: the files people keep by hand (an .env, a local config) are small.
    let size = |f: &Found| match f {
        Found::File(n) => *n,
        _ => 0,
    };
    files.sort_by(|a, b| size(&a.1).cmp(&size(&b.1)).then_with(|| a.0.cmp(&b.0)));
    let (mut total, mut copied, mut left_out) = (0u64, 0usize, 0usize);
    let mut left = LeftOut::default();
    for (rel, found) in files {
        let size = match found {
            Found::Rebuilt => {
                left.push(&rel, "made again by a build");
                continue;
            }
            Found::Skip(why) => {
                left.push(&rel, why);
                left_out += 1;
                continue;
            }
            Found::File(n) if total + n > ask.max_bytes => {
                left.push(&rel, &n.to_string());
                left_out += 1;
                continue;
            }
            Found::File(n) => n,
        };
        let to = files_dir.join(&rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        // A file that went away meanwhile (a build's) or that herd can't read (another
        // user's) is left out and named, not a reason to keep no rescue at all.
        if let Some(why) = copy(&wt.join(&rel), &to)? {
            left.push(&rel, &why);
            left_out += 1;
            continue;
        }
        total += size;
        copied += 1;
    }
    if let Some(text) = left.text() {
        std::fs::write(dir.join("left-out.txt"), text)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let record = json!({
        "made_at": ask.now,
        "session": ask.session,
        "item": ask.item,
        "worktree": wt.to_string_lossy(),
        "git_dir": common.to_string_lossy(),
        "ref": reference,
        "head": head,
        "copied": copied,
        "left_out": left_out,
    });
    std::fs::write(dir.join("rescue.json"), record.to_string())
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Rescue {
        dir: dir.to_path_buf(),
        reference: reference.to_string(),
        head: head.to_string(),
        copied,
        left_out,
    })
}

/// The lines of `left-out.txt`, at most [`LEFT_OUT_MAX`] bytes of them.
#[derive(Default)]
struct LeftOut {
    text: String,
    more: usize,
}

impl LeftOut {
    fn push(&mut self, rel: &str, why: &str) {
        let line = format!("{rel}\t{why}\n");
        if self.more > 0 || self.text.len() + line.len() > LEFT_OUT_MAX {
            self.more += 1;
        } else {
            self.text.push_str(&line);
        }
    }

    fn text(self) -> Option<String> {
        match self.more {
            0 if self.text.is_empty() => None,
            0 => Some(self.text),
            n => Some(format!("{}... and {n} more not listed\n", self.text)),
        }
    }
}

/// The `made_at` and ref of every rescue under `root` with a readable `rescue.json`.
fn records(root: &Path) -> Vec<(PathBuf, Value)> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path().join("rescue.json")).ok()?;
            Some((e.path(), serde_json::from_str::<Value>(&text).ok()?))
        })
        .collect()
}

/// Some rescue under `root` names `reference`.
fn named_by_a_rescue(root: &Path, reference: &str) -> bool {
    records(root)
        .iter()
        .any(|(_, v)| v["ref"].as_str() == Some(reference))
}

/// Drops every rescue under `root` made more than `days` days before `now`: its ref (when its
/// repository is still there), then its folder. A folder without a readable `rescue.json` is
/// left alone. Returns the folders dropped.
pub fn prune(root: &Path, now: i64, days: u32) -> Vec<PathBuf> {
    let cutoff = now - i64::from(days) * 86_400_000;
    let all = records(root);
    let old = |v: &Value| v["made_at"].as_i64().is_some_and(|m| m < cutoff);
    // Two rescues of one item at one head share a ref: it goes with the last of them.
    let still_named: Vec<String> = all
        .iter()
        .filter(|(_, v)| !old(v))
        .filter_map(|(_, v)| v["ref"].as_str().map(String::from))
        .collect();
    let mut out = Vec::new();
    for (dir, v) in all {
        if v["made_at"].as_i64().is_none() || !old(&v) {
            continue;
        }
        if let (Some(git_dir), Some(r)) = (v["git_dir"].as_str(), v["ref"].as_str()) {
            let git_dir = Path::new(git_dir);
            if r.starts_with(REFS) && git_dir.exists() && !still_named.iter().any(|n| n == r) {
                let dropped = Command::new("git")
                    .arg("--git-dir")
                    .arg(git_dir)
                    .args(["update-ref", "-d", r])
                    .env_remove("GIT_WORK_TREE")
                    .env_remove("GIT_INDEX_FILE")
                    .stdin(std::process::Stdio::null())
                    .output()
                    .is_ok_and(|o| o.status.success());
                if !dropped {
                    continue;
                }
            }
        }
        if std::fs::remove_dir_all(&dir).is_ok() {
            out.push(dir);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rescue_ref_is_under_the_item_else_the_session() {
        let h = "abc1234def5678900000";
        assert_eq!(
            ref_name(Some("adhoc/app-12"), "s_1", h),
            "refs/herd/rescue/adhoc/app-12/abc1234def56"
        );
        for odd in ["adhoc/.hidden", "adhoc/x.lock", "a b/c", "adhoc/a..b"] {
            assert_eq!(
                ref_name(Some(odd), "s_1", h),
                "refs/herd/rescue/s_1/abc1234def56",
                "{odd}"
            );
        }
        assert_eq!(
            ref_name(None, "s_1", h),
            "refs/herd/rescue/s_1/abc1234def56"
        );
    }

    /// A folder with no `.git` of its own is no worktree to rescue: herd writes no ref in a
    /// repository around it.
    #[test]
    fn a_folder_inside_another_repository_gets_no_ref_there() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("outer");
        std::fs::create_dir_all(repo.join("inner")).unwrap();
        let g = |args: &[&str]| {
            git(
                &repo,
                &[
                    &["-c", "user.name=E", "-c", "user.email=e@example.com"],
                    args,
                ]
                .concat(),
            )
            .unwrap()
        };
        g(&["init", "-q"]);
        g(&["commit", "-q", "--allow-empty", "-m", "x"]);
        let root = dir.path().join("rescue");
        let ask = Ask {
            worktree: &repo.join("inner"),
            session: "s_1",
            item: Some("adhoc/app-1"),
            root: &root,
            now: 1,
            max_bytes: 1024,
            rebuilt: &Rebuilt::default(),
        };
        assert_eq!(keep(&ask).unwrap(), None);
        assert_eq!(g(&["for-each-ref", REFS]), "");
        assert!(!root.exists());
    }

    /// A repository at `dir/repo` with one commit, `target/` ignored. Returns the runner.
    fn repo_with_ignored(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let g = |args: &[&str]| {
            git(
                &repo,
                &[
                    &["-c", "user.name=E", "-c", "user.email=e@example.com"],
                    args,
                ]
                .concat(),
            )
            .unwrap();
        };
        g(&["init", "-q"]);
        std::fs::write(repo.join(".gitignore"), "target/\n.env\n").unwrap();
        g(&["add", ".gitignore"]);
        g(&["commit", "-q", "-m", "x"]);
        repo
    }

    /// An ignored file herd can't read (another user's, mode 000) is left out and named in
    /// left-out.txt; the rescue is kept. PR #70 failed the whole rescue on it, which left a
    /// ref and a folder without rescue.json behind and the worktree for good.
    #[test]
    fn an_unreadable_ignored_file_is_left_out_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_ignored(dir.path());
        std::fs::create_dir_all(repo.join("target/debug")).unwrap();
        let locked = repo.join("target/debug/.lock");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(repo.join(".env"), "A=1\n").unwrap();
        let root = dir.path().join("rescue");
        let ask = Ask {
            worktree: &repo,
            session: "s_1",
            item: Some("adhoc/app-1"),
            root: &root,
            now: 5,
            max_bytes: 1 << 20,
            rebuilt: &Rebuilt::default(),
        };
        let r = keep(&ask);
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644));
        let r = r.unwrap().unwrap();
        assert_eq!(r.copied, 1, "the .env");
        assert_eq!(r.left_out, 1);
        let left = std::fs::read_to_string(r.dir.join("left-out.txt")).unwrap();
        assert!(left.contains("target/debug/.lock"), "{left}");
        assert!(r.dir.join("rescue.json").is_file());
    }

    /// What a build makes again isn't copied, and is named once, not counted as left out.
    /// Everything else herd doesn't copy is named in left-out.txt: a folder it can't read, a
    /// name that isn't UTF-8, a socket, a fifo. PR #71 skipped those without a word.
    #[test]
    fn every_path_not_copied_is_named() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_ignored(dir.path());
        std::fs::write(repo.join(".gitignore"), "target/\n.env\nlocal/\n").unwrap();
        std::fs::create_dir_all(repo.join("target/debug")).unwrap();
        std::fs::write(repo.join("target/debug/big"), vec![1u8; 4096]).unwrap();
        std::fs::create_dir_all(repo.join("local/node_modules/x")).unwrap();
        std::fs::write(repo.join("local/node_modules/x/i.js"), "x").unwrap();
        std::fs::write(repo.join("local/keep.txt"), "mine").unwrap();
        std::fs::create_dir_all(repo.join("local/secret")).unwrap();
        std::fs::write(repo.join("local/secret/key"), "k").unwrap();
        // macOS's file systems refuse such a name; Linux's take it.
        let odd = std::ffi::OsStr::from_bytes(b"odd-\xff");
        let odd = std::fs::write(repo.join("local").join(odd), "x").is_ok();
        assert!(Command::new("mkfifo")
            .arg(repo.join("local/pipe"))
            .status()
            .unwrap()
            .success());
        let secret = repo.join("local/secret");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        let root = dir.path().join("rescue");
        let rebuilt = Rebuilt {
            names: vec!["target".into(), "node_modules".into()],
            suffixes: vec![".pyc".into()],
        };
        let ask = Ask {
            worktree: &repo,
            session: "s_1",
            item: None,
            root: &root,
            now: 5,
            max_bytes: 1024,
            rebuilt: &rebuilt,
        };
        let r = keep(&ask);
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r = r.unwrap().unwrap();
        assert_eq!(r.copied, 1, "local/keep.txt");
        assert!(r.dir.join("files/local/keep.txt").is_file());
        assert!(!r.dir.join("files/target").exists());
        let left = std::fs::read_to_string(r.dir.join("left-out.txt")).unwrap();
        let mut want = vec![
            "target\tmade again by a build",
            "local/node_modules\tmade again by a build",
            "local/secret\ta folder herd can't read",
            "local/pipe\tfifo",
        ];
        if odd {
            want.push("local/odd-\u{fffd}\tname is not UTF-8");
        }
        for line in &want {
            assert!(left.lines().any(|l| l == *line), "{line}: {left}");
        }
        assert_eq!(r.left_out, want.len() - 2, "{left}");
    }

    /// A copy that fails for a reason other than the file being gone or unreadable (a full
    /// disk, an I/O error, here a folder herd can't write to) fails the rescue, so nothing is
    /// removed. PR #71 listed it as left out and went on.
    #[test]
    fn a_copy_that_fails_otherwise_fails_the_rescue() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_ignored(dir.path());
        std::fs::write(repo.join(".env"), "A=1\n").unwrap();
        let root = dir.path().join("rescue");
        let files = root.join("5-s_1/files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ask = Ask {
            worktree: &repo,
            session: "s_1",
            item: Some("adhoc/app-1"),
            root: &root,
            now: 5,
            max_bytes: 1024,
            rebuilt: &Rebuilt::default(),
        };
        let r = keep(&ask);
        let _ = std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o755));
        let e = r.unwrap_err();
        assert!(e.contains(".env"), "{e}");
        assert!(git(&repo, &["for-each-ref", REFS]).unwrap().is_empty());
    }

    /// left-out.txt stops at its cap and says how many more there were.
    #[test]
    fn left_out_is_capped() {
        let mut l = LeftOut::default();
        for i in 0..50_000 {
            l.push(&format!("build/file-{i:06}"), "12");
        }
        let text = l.text().unwrap();
        assert!(text.len() <= LEFT_OUT_MAX + 64, "{}", text.len());
        assert!(
            text.ends_with(" more not listed\n"),
            "{}",
            &text[text.len() - 80..]
        );
    }

    /// Two rescues of one item at one head share a ref; dropping the older one leaves the ref
    /// the newer one still names.
    #[test]
    fn prune_keeps_a_ref_a_newer_rescue_still_names() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_ignored(dir.path());
        let root = dir.path().join("rescue");
        let rebuilt = Rebuilt::default();
        let ask = |now| Ask {
            worktree: &repo,
            session: "s_1",
            item: Some("adhoc/app-1"),
            root: &root,
            now,
            max_bytes: 1024,
            rebuilt: &rebuilt,
        };
        let old = keep(&ask(1)).unwrap().unwrap();
        let new = keep(&ask(10 * 86_400_000)).unwrap().unwrap();
        assert_eq!(old.reference, new.reference);
        let dropped = prune(&root, 10 * 86_400_000 + 1, 7);
        assert_eq!(dropped, vec![old.dir.clone()]);
        assert!(new.dir.is_dir());
        assert_eq!(
            git(&repo, &["rev-parse", "--verify", "-q", &new.reference]).unwrap(),
            new.head
        );
        // once the last one goes, the ref goes too
        prune(&root, 30 * 86_400_000, 7);
        assert!(git(&repo, &["rev-parse", "--verify", "-q", &new.reference]).is_err());
    }
}

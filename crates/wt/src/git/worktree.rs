//! `git worktree list --porcelain -z` and worktree lookup by key.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::error::{Code, Error, Result};
use crate::git::{stash, Git};
use crate::paths;
use crate::safety::RemovalTicket;
use crate::slug::slug;
use crate::state::State;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: String,
    /// Short branch name (`refs/heads/` removed). None when detached or bare.
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    /// Lock reason (possibly empty) when locked.
    pub locked: Option<String>,
    /// Git's reason when the entry can be pruned.
    pub prunable: Option<String>,
}

/// Parse the `-z` form: fields end with NUL, records with an empty field.
pub fn parse_list(bytes: &[u8]) -> Vec<Worktree> {
    let mut items = Vec::new();
    let mut cur: Option<Worktree> = None;
    for field in bytes.split(|b| *b == 0) {
        if field.is_empty() {
            if let Some(w) = cur.take() {
                items.push(w);
            }
            continue;
        }
        let text = String::from_utf8_lossy(field);
        let (key, value) = match text.split_once(' ') {
            Some((k, v)) => (k, v),
            None => (text.as_ref(), ""),
        };
        let w = cur.get_or_insert_with(Worktree::default);
        match key {
            "worktree" => w.path = PathBuf::from(value),
            "HEAD" => w.head = value.to_string(),
            "branch" => {
                w.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                )
            }
            "detached" => w.detached = true,
            "bare" => w.bare = true,
            "locked" => w.locked = Some(value.to_string()),
            "prunable" => w.prunable = Some(value.to_string()),
            _ => {}
        }
    }
    if let Some(w) = cur.take() {
        items.push(w);
    }
    items
}

/// All worktrees of `repo`; the first one is the parent.
pub fn list(git: &Git, repo: &Path) -> Result<Vec<Worktree>> {
    let out = git.run(repo, ["worktree", "list", "--porcelain", "-z"]);
    if !out.ok() {
        return Err(Error::new(
            Code::GitFailed,
            format!("git worktree list ({}): {}", repo.display(), out.err_text()),
        ));
    }
    Ok(parse_list(&out.stdout))
}

/// Find one linked worktree by key. Fixed precedence: path, branch, slug, folder name. More than
/// one match at the level that matches first is an `ambiguous` error. A detached worktree has
/// no slug, so the fallback slug `wt` does not match it.
pub fn find<'a>(
    linked: &'a [Worktree],
    key: &str,
    strip_prefixes: &[String],
    fold: bool,
) -> Result<Option<&'a Worktree>> {
    let key_path = Path::new(key);
    type Level<'a> = Box<dyn Fn(&Worktree) -> bool + 'a>;
    let levels: [Level<'_>; 4] = [
        Box::new(|w: &Worktree| {
            key_path.is_absolute()
                && paths::same(&paths::canon(&w.path), &paths::canon(key_path), fold)
        }),
        Box::new(|w: &Worktree| w.branch.as_deref() == Some(key)),
        Box::new(|w: &Worktree| {
            w.branch
                .as_deref()
                .map(|b| slug(b, strip_prefixes) == key)
                .unwrap_or(false)
        }),
        Box::new(|w: &Worktree| {
            w.path
                .file_name()
                .map(|n| n.to_string_lossy() == key)
                .unwrap_or(false)
        }),
    ];
    for level in levels.iter() {
        let hits: Vec<&Worktree> = linked.iter().filter(|w| level(w)).collect();
        match hits.len() {
            0 => continue,
            1 => return Ok(Some(hits[0])),
            _ => {
                let names: Vec<String> =
                    hits.iter().map(|w| w.path.display().to_string()).collect();
                return Err(Error::new(
                    Code::Ambiguous,
                    format!("{key} matches more than one worktree: {}", names.join(", ")),
                )
                .hint("name the worktree by its branch or its path"));
            }
        }
    }
    Ok(None)
}

/// What a removal did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    /// The ref that keeps uncommitted work or commits that were on no branch.
    pub rescue_ref: Option<String>,
    /// A stale lock was released first.
    pub unlocked: bool,
    /// Only the registration was dropped; the folder was already gone.
    pub registration_only: bool,
}

fn git_failed(what: &str, path: &Path, out: &crate::exec::Output) -> Error {
    Error::new(
        Code::GitFailed,
        format!("git worktree {what} {}: {}", path.display(), out.err_text()),
    )
}

/// Release the lock of one worktree.
pub fn unlock(git: &Git, repo: &Path, worktree: &Path) -> Result<()> {
    let out = git.run(
        repo,
        [
            OsStr::new("worktree"),
            OsStr::new("unlock"),
            worktree.as_os_str(),
        ],
    );
    if out.ok() {
        Ok(())
    } else {
        Err(git_failed("unlock", worktree, &out))
    }
}

/// Drop the registrations of folders that no longer exist.
pub fn prune(git: &Git, repo: &Path) -> Result<()> {
    git.must(repo, ["worktree", "prune"]).map(|_| ())
}

/// `git worktree move`. The caller has passed the removal gate for `from` and the creation gate
/// for `to`.
pub fn move_to(git: &Git, repo: &Path, from: &Path, to: &Path) -> Result<()> {
    let out = git.run(
        repo,
        [
            OsStr::new("worktree"),
            OsStr::new("move"),
            from.as_os_str(),
            to.as_os_str(),
        ],
    );
    if out.ok() {
        Ok(())
    } else {
        Err(git_failed("move", from, &out))
    }
}

/// The only function that removes a worktree, and it takes nothing but a ticket from
/// `safety::vet_removal`. A plain `git worktree remove`; `--force` is added only when the user
/// forced the removal and the rescue snapshot succeeded. Never `-f -f`: a live
/// lock is refused before a ticket exists. The branch is never deleted.
pub fn remove(git: &Git, state: &State, now_secs: i64, ticket: RemovalTicket) -> Result<Removed> {
    let repo = ticket.repo();
    let path = ticket.path();
    let mut done = Removed {
        registration_only: ticket.missing(),
        ..Removed::default()
    };
    // Every folder must be one wt can look inside before anything changes: what is in the
    // others was never checked. Those it can read but not write are made writable now.
    let opened = if ticket.missing() {
        Vec::new()
    } else {
        open_folders(path)?
    };
    if ticket.unlock_first() {
        if let Err(e) = unlock(git, repo, path) {
            restore_modes(&opened);
            return Err(e);
        }
        done.unlocked = true;
    }
    if !ticket.missing() && (ticket.needs_snapshot() || ticket.needs_head_rescue()) {
        let name = format!(
            "{}-{}",
            crate::state::utc_compact(now_secs),
            ticket
                .branch()
                .map(|b| slug(b, &[]))
                .or_else(|| path.file_name().map(|n| slug(&n.to_string_lossy(), &[])))
                .unwrap_or_else(|| "wt".to_string())
        );
        let commit = if ticket.needs_snapshot() {
            let index = state.scratch("rescue-index")?;
            let made = stash::snapshot_commit(
                git,
                path,
                &index,
                &format!(
                    "wt rescue: uncommitted work of {} before a forced removal ({})",
                    path.display(),
                    ticket.reason().unwrap_or("no reason given")
                ),
            );
            // The scratch index is wt's own file in its state folder.
            let _ = state.remove_own_file(&index);
            made.map_err(|e| {
                restore_modes(&opened);
                Error::new(e.code, format!("{}; nothing was removed", e.message))
            })?
        } else {
            ticket.head().to_string()
        };
        done.rescue_ref = Some(stash::rescue_ref(git, repo, &name, &commit).map_err(|e| {
            restore_modes(&opened);
            Error::new(e.code, format!("{}; nothing was removed", e.message))
        })?);
    }
    let mut args: Vec<&OsStr> = vec![OsStr::new("worktree"), OsStr::new("remove")];
    if ticket.git_force() && ticket.forced() && !ticket.missing() {
        args.push(OsStr::new("--force"));
    }
    args.push(path.as_os_str());
    // No short time limit: a removal killed halfway (a large `target/` on a slow disk) leaves a
    // folder without its files, which every later check reads as changed.
    let out = git.run_timeout(repo, args, REMOVE_TIMEOUT);
    if out.ok() {
        return Ok(done);
    }
    let still = list(git, repo)
        .map(|all| {
            all.iter()
                .skip(1)
                .any(|w| paths::same(&paths::canon(&w.path), ticket.canon(), false))
        })
        .unwrap_or(true);
    // Still registered: the removal didn't happen, so the folders get their modes back. Not
    // when git dropped the registration: what is left is for the owner to delete by hand.
    if still {
        restore_modes(&opened);
    }
    Err(failed_removal(
        path,
        &out,
        still || ticket.missing() || !path.exists(),
    ))
}

/// What a `git worktree remove` that failed did, as far as wt knows. `kept`: the registration
/// is still there (or there was only a registration). git deletes the folder's files first and
/// drops the registration last; it refuses before deleting anything, so a refusal that keeps
/// the registration removed nothing, unless git was stopped partway (the time limit, a signal).
pub fn failed_removal(path: &Path, out: &crate::exec::Output, kept: bool) -> Error {
    let stopped = out.timed_out || (out.code.is_none() && out.spawn_error.is_none());
    if kept && stopped {
        let why = if out.timed_out {
            format!(
                "did not finish within {} minutes and was stopped",
                REMOVE_TIMEOUT.as_secs() / 60
            )
        } else {
            "was stopped by a signal".to_string()
        };
        return Error::new(
            Code::Failed,
            format!(
                "git worktree remove {} {why}: it may have deleted part of the folder's files already; its registration and the rest are still there",
                path.display()
            ),
        )
        .hint("look inside: git reads a deleted file as a change, so `wt rm` refuses it now; `wt rm --explain` shows every check");
    }
    if kept {
        return git_failed("remove", path, out)
            .hint("nothing was removed; `wt rm --explain` shows every check again");
    }
    Error::new(
        Code::Failed,
        format!(
            "git dropped the registration of {} but stopped before the folder was gone: {}",
            path.display(),
            out.err_text()
        ),
    )
    .hint(format!(
        "nothing left in it is tracked by git any more (a process may have written into it meanwhile); look inside, then delete it by hand with rm -r {}",
        path.display()
    ))
}

/// How long `git worktree remove` may take.
const REMOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3600);

/// This process may access `p` as `mode` asks (`libc::R_OK` and so on).
fn may(p: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a NUL-terminated path that lives through the call.
    unsafe { libc::access(c.as_ptr(), mode) == 0 }
}

/// Every folder under `root` (itself too), never through a link: the ones this process can't
/// read or enter go to `unreadable`, and the ones it can but can't write to go to
/// `unwritable` with their modes.
fn survey(root: &Path, unreadable: &mut Vec<PathBuf>, unwritable: &mut Vec<(PathBuf, u32)>) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if !meta.file_type().is_dir() {
        return;
    }
    let rd = match std::fs::read_dir(root) {
        Ok(rd) if may(root, libc::R_OK | libc::X_OK) => rd,
        _ => {
            unreadable.push(root.to_path_buf());
            return;
        }
    };
    if !may(root, libc::W_OK) {
        unwritable.push((root.to_path_buf(), meta.permissions().mode()));
    }
    for e in rd.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            survey(&e.path(), unreadable, unwritable);
        }
    }
}

/// Before git deletes a worktree's files. A folder wt can't look inside refuses the removal:
/// `git status` only warns about it, so what is in it, an ignored `.env` say, was never
/// checked. A folder it can read but not write to (a Go module cache's) is made writable,
/// because git deletes the files, then drops the registration even when the first fails, and
/// such a folder would be left half deleted. Returns the folders changed and their modes, for
/// [`restore_modes`] when the removal doesn't happen.
pub fn open_folders(root: &Path) -> Result<Vec<(PathBuf, u32)>> {
    use std::os::unix::fs::PermissionsExt;
    let (mut unreadable, mut unwritable) = (Vec::new(), Vec::new());
    survey(root, &mut unreadable, &mut unwritable);
    let rel = |p: &Path| {
        p.strip_prefix(root)
            .ok()
            .filter(|r| !r.as_os_str().is_empty())
            .map_or_else(|| ".".to_string(), |r| format!("{}/", r.display()))
    };
    if !unreadable.is_empty() {
        let names: Vec<String> = unreadable.iter().map(|p| rel(p)).collect();
        return Err(crate::safety::unreadable_folders(root, &names));
    }
    let mut changed = Vec::new();
    for (dir, mode) in unwritable {
        if let Err(e) =
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode | 0o200))
        {
            restore_modes(&changed);
            return Err(Error::new(
                Code::Failed,
                format!(
                    "{}: wt can't make {} writable ({e}), so git would stop partway through deleting it; nothing was removed",
                    root.display(),
                    rel(&dir)
                ),
            )
            .hint("look at who owns it; give yourself write access, then run wt rm again"));
        }
        changed.push((dir, mode));
    }
    Ok(changed)
}

/// Put back the modes [`open_folders`] changed, on the folders still there.
pub fn restore_modes(changed: &[(PathBuf, u32)]) {
    use std::os::unix::fs::PermissionsExt;
    for (dir, mode) in changed.iter().rev() {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(*mode));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(path: &str, branch: Option<&str>) -> Worktree {
        Worktree {
            path: PathBuf::from(path),
            head: "0123456789abcdef".into(),
            branch: branch.map(String::from),
            detached: branch.is_none(),
            ..Worktree::default()
        }
    }

    #[test]
    fn parses_the_z_format() {
        let raw = b"worktree /r/app\0HEAD aaa\0branch refs/heads/main\0\0worktree /w/app/x y\nz\0HEAD bbb\0detached\0locked claude agent (pid 99)\0\0worktree /w/app/gone\0HEAD ccc\0branch refs/heads/feature/ACME-1\0prunable gitdir file points to non-existent location\0\0worktree /w/app/l\0HEAD ddd\0branch refs/heads/l\0locked\0\0";
        let v = parse_list(raw);
        assert_eq!(v.len(), 4);
        assert_eq!(v[0].branch.as_deref(), Some("main"));
        assert_eq!(
            v[1].path,
            PathBuf::from("/w/app/x y\nz"),
            "a newline in a path survives"
        );
        assert!(v[1].detached && v[1].branch.is_none());
        assert_eq!(v[1].locked.as_deref(), Some("claude agent (pid 99)"));
        assert_eq!(v[2].branch.as_deref(), Some("feature/ACME-1"));
        assert!(v[2].prunable.is_some());
        assert_eq!(v[3].locked.as_deref(), Some(""));
    }

    /// git stopped partway (the hour's limit, a signal) may have deleted files: the message
    /// says so instead of "nothing was removed".
    #[test]
    fn a_removal_stopped_partway_says_files_may_be_gone() {
        let out = |code, timed_out| crate::exec::Output {
            code,
            stdout: Vec::new(),
            stderr: b"fatal: no".to_vec(),
            timed_out,
            spawn_error: None,
        };
        let p = Path::new("/w/app/x");
        for o in [out(None, true), out(None, false)] {
            let e = failed_removal(p, &o, true);
            assert!(
                e.message.contains("may have deleted part")
                    && !e.message.contains("nothing was removed"),
                "{}",
                e.message
            );
            assert!(!e.hint.unwrap_or_default().contains("nothing was removed"));
        }
        let e = failed_removal(p, &out(None, true), true);
        assert!(e.message.contains("within 60 minutes"), "{}", e.message);
        // a refusal before git deleted anything
        let e = failed_removal(p, &out(Some(128), false), true);
        assert!(e.hint.unwrap().starts_with("nothing was removed"));
        // the registration dropped, the folder left
        let e = failed_removal(p, &out(Some(1), false), false);
        assert!(
            e.message.contains("dropped the registration"),
            "{}",
            e.message
        );
    }

    /// A folder wt can't look inside refuses the removal before anything changes; one it can
    /// read but not write is made writable and gets its mode back.
    #[test]
    fn folders_are_looked_inside_before_a_removal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let ro = root.join("target/mod/pkg@v1");
        std::fs::create_dir_all(&ro).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/.env"), "A=1\n").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let set =
            |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        set(&ro, 0o555);
        let changed = open_folders(&root).unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(mode(&ro), 0o755);
        restore_modes(&changed);
        assert_eq!(mode(&ro), 0o555);
        set(&root.join("config"), 0o000);
        let e = open_folders(&root).unwrap_err();
        set(&root.join("config"), 0o755);
        let untouched = mode(&ro);
        set(&ro, 0o755);
        assert_eq!(e.code, Code::Unverified);
        assert!(
            e.message.contains("can't look inside config/")
                && e.message.contains("nothing was removed"),
            "{}",
            e.message
        );
        assert_eq!(untouched, 0o555, "a refusal changes no mode");
    }

    #[test]
    fn parses_bare_and_empty() {
        assert!(parse_list(b"").is_empty());
        let v = parse_list(b"worktree /r/bare.git\0bare\0\0");
        assert!(v[0].bare);
    }

    #[test]
    fn lookup_precedence_branch_before_slug_before_folder() {
        let list = vec![
            wt("/w/app/feature-x", Some("other")),
            wt("/w/app/two", Some("feature-x")),
            wt("/w/app/three", Some("feature/x")),
        ];
        // "feature-x" is a branch, a slug and a folder name of three different worktrees.
        let hit = find(&list, "feature-x", &[], false).unwrap().unwrap();
        assert_eq!(hit.path, PathBuf::from("/w/app/two"));
        let hit = find(&list, "feature/x", &[], false).unwrap().unwrap();
        assert_eq!(hit.path, PathBuf::from("/w/app/three"));
        let hit = find(&list, "three", &[], false).unwrap().unwrap();
        assert_eq!(hit.path, PathBuf::from("/w/app/three"));
        assert!(find(&list, "nope", &[], false).unwrap().is_none());
    }

    #[test]
    fn two_branches_with_one_slug_are_ambiguous() {
        let list = vec![
            wt("/w/app/a", Some("fix/a b")),
            wt("/w/app/b", Some("fix/a-b")),
        ];
        // exact branch still works
        assert_eq!(
            find(&list, "fix/a-b", &[], false).unwrap().unwrap().path,
            PathBuf::from("/w/app/b")
        );
        // the slug of both is fix-a-b
        let err = find(&list, "fix-a-b", &[], false).unwrap_err();
        assert_eq!(err.code, Code::Ambiguous);
    }

    #[test]
    fn the_fallback_slug_does_not_match_detached_worktrees() {
        let list = vec![wt("/w/app/d1", None), wt("/w/app/d2", None)];
        assert!(find(&list, "wt", &[], false).unwrap().is_none());
        assert_eq!(
            find(&list, "d2", &[], false).unwrap().unwrap().path,
            PathBuf::from("/w/app/d2")
        );
    }

    #[test]
    fn lookup_by_path_and_stripped_prefix() {
        let list = vec![wt("/w/app/x", Some("user/x"))];
        assert!(find(&list, "/w/app/x", &[], false).unwrap().is_some());
        assert!(find(&list, "/W/APP/X", &[], false).unwrap().is_none());
        assert!(find(&list, "/W/APP/X", &[], true).unwrap().is_some());
        assert!(find(&list, "x", &["user/".to_string()], false)
            .unwrap()
            .is_some());
    }
}

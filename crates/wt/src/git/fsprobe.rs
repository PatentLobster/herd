//! Read-only repository probe that answers from files, without starting git.
//! The guard uses it so a hook call stays in the low milliseconds. Only a repository that
//! stores its refs as reftable needs a git call.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::git::refs::RefSource;
use crate::git::Git;
use crate::paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A normal checkout: `.git` is a folder.
    Main,
    /// A linked worktree: `.git` is a file and its git folder has a `commondir`.
    Linked,
    /// Anything else with a git folder: a submodule, a bare repository.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Top folder of the checkout, when there is one.
    pub top: Option<PathBuf>,
    /// The git folder of this checkout (for a linked worktree: `<common>/worktrees/<id>`).
    pub git_dir: PathBuf,
    /// The folder that holds the shared refs.
    pub common_dir: PathBuf,
    pub kind: Kind,
}

impl Found {
    /// The parent checkout this belongs to: its own top for a normal checkout, the folder that
    /// holds the common `.git` for a linked worktree.
    pub fn parent_top(&self) -> Option<PathBuf> {
        match self.kind {
            Kind::Main => self.top.clone(),
            Kind::Linked => {
                if self
                    .common_dir
                    .file_name()
                    .map(|n| n == ".git")
                    .unwrap_or(false)
                {
                    self.common_dir.parent().map(Path::to_path_buf)
                } else {
                    None
                }
            }
            Kind::Other => None,
        }
    }
}

/// What the guard rules need to know about the file system and a repository.
pub trait RepoProbe {
    fn exists(&self, p: &Path) -> bool;
    fn canon(&self, p: &Path) -> PathBuf;
    /// Walk up from `dir` to the first `.git`.
    fn discover(&self, dir: &Path) -> Option<Found>;
    /// Describe a git folder named directly (`--git-dir`, `GIT_DIR`).
    fn describe_git_dir(&self, git_dir: &Path) -> Option<Found>;
    /// A full ref name (`refs/heads/x`) exists, loose or packed.
    fn ref_exists(&self, f: &Found, full: &str) -> bool;
    fn remote_names(&self, f: &Found) -> Vec<String>;
    /// The branch `refs/remotes/<remote>/HEAD` points at.
    fn remote_head(&self, f: &Found, remote: &str) -> Option<String>;
    /// `FETCH_HEAD`, `ORIG_HEAD` and the like exist for this checkout.
    fn pseudo_ref(&self, f: &Found, name: &str) -> bool;
}

/// Adapter so the shared default-branch rule can ask a probe.
pub struct ProbeRefs<'a> {
    pub probe: &'a dyn RepoProbe,
    pub found: &'a Found,
}

impl RefSource for ProbeRefs<'_> {
    fn remote_head(&self, remote: &str) -> Option<String> {
        self.probe.remote_head(self.found, remote)
    }

    fn has_local(&self, branch: &str) -> bool {
        self.probe
            .ref_exists(self.found, &format!("refs/heads/{branch}"))
    }
}

pub struct FsProbe {
    git: Git,
    /// Time limit for the git calls a reftable repository needs.
    pub git_timeout: Duration,
    packed: RefCell<HashMap<PathBuf, HashSet<String>>>,
    /// A git call hit `git_timeout`: its answer is not known, which is not "no".
    ran_out: Cell<bool>,
}

impl Default for FsProbe {
    fn default() -> Self {
        FsProbe::new()
    }
}

impl FsProbe {
    pub fn new() -> FsProbe {
        FsProbe {
            git: Git::new(),
            git_timeout: Duration::from_millis(30),
            packed: RefCell::new(HashMap::new()),
            ran_out: Cell::new(false),
        }
    }

    /// A git call ran out of time, so some answer of this probe was a guess.
    pub fn ran_out_of_time(&self) -> bool {
        self.ran_out.get()
    }

    fn git_call(&self, dir: &Path, args: &[&str]) -> crate::exec::Output {
        if self.ran_out.get() {
            // The time is gone: the next call could only run out too.
            return crate::exec::Output {
                timed_out: true,
                ..Default::default()
            };
        }
        let out = self.git.run_timeout(dir, args, self.git_timeout);
        if out.timed_out {
            self.ran_out.set(true);
        }
        out
    }

    fn reftable(&self, common: &Path) -> bool {
        common.join("reftable").is_dir()
    }

    fn packed_has(&self, common: &Path, full: &str) -> bool {
        self.with_packed(common, |set| set.contains(full))
    }

    fn with_packed<T>(&self, common: &Path, f: impl FnOnce(&HashSet<String>) -> T) -> T {
        let mut cache = self.packed.borrow_mut();
        let set = cache.entry(common.to_path_buf()).or_insert_with(|| {
            let mut set = HashSet::new();
            if let Ok(text) = std::fs::read_to_string(common.join("packed-refs")) {
                for line in text.lines() {
                    if line.starts_with('#') || line.starts_with('^') {
                        continue;
                    }
                    if let Some((_, name)) = line.split_once(' ') {
                        set.insert(name.trim().to_string());
                    }
                }
            }
            set
        });
        f(set)
    }

    fn read_git_file(&self, top: &Path, file: &Path) -> Option<Found> {
        let text = std::fs::read_to_string(file).ok()?;
        let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
        let git_dir = paths::canon(&top.join(target));
        let (common_dir, kind) = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(c) => (paths::canon(&git_dir.join(c.trim())), Kind::Linked),
            Err(_) => (git_dir.clone(), Kind::Other),
        };
        Some(Found {
            top: Some(top.to_path_buf()),
            git_dir,
            common_dir,
            kind,
        })
    }
}

/// Names that could escape the refs folder or are not ref names at all.
pub fn plausible_ref_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.starts_with('-')
        && !name.ends_with('/')
        && !name
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}

impl RepoProbe for FsProbe {
    fn exists(&self, p: &Path) -> bool {
        p.symlink_metadata().is_ok()
    }

    fn canon(&self, p: &Path) -> PathBuf {
        paths::canon(p)
    }

    fn discover(&self, dir: &Path) -> Option<Found> {
        let mut cur = std::fs::canonicalize(dir).ok()?;
        loop {
            let dot_git = cur.join(".git");
            if let Ok(meta) = std::fs::metadata(&dot_git) {
                if meta.is_dir() {
                    return Some(Found {
                        top: Some(cur.clone()),
                        git_dir: dot_git.clone(),
                        common_dir: dot_git,
                        kind: Kind::Main,
                    });
                }
                if meta.is_file() {
                    return self.read_git_file(&cur, &dot_git);
                }
            }
            if !cur.pop() {
                return None;
            }
        }
    }

    fn describe_git_dir(&self, git_dir: &Path) -> Option<Found> {
        let git_dir = std::fs::canonicalize(git_dir).ok()?;
        if git_dir.is_file() {
            // `--git-dir` may also name a `.git` file of a linked worktree.
            let top = git_dir.parent()?.to_path_buf();
            return self.read_git_file(&top, &git_dir);
        }
        if let Ok(c) = std::fs::read_to_string(git_dir.join("commondir")) {
            let top = std::fs::read_to_string(git_dir.join("gitdir"))
                .ok()
                .and_then(|g| Path::new(g.trim()).parent().map(Path::to_path_buf));
            return Some(Found {
                top,
                common_dir: paths::canon(&git_dir.join(c.trim())),
                git_dir,
                kind: Kind::Linked,
            });
        }
        if git_dir.file_name().map(|n| n == ".git").unwrap_or(false)
            && git_dir.join("HEAD").is_file()
        {
            return Some(Found {
                top: git_dir.parent().map(Path::to_path_buf),
                common_dir: git_dir.clone(),
                git_dir,
                kind: Kind::Main,
            });
        }
        Some(Found {
            top: None,
            common_dir: git_dir.clone(),
            git_dir,
            kind: Kind::Other,
        })
    }

    fn ref_exists(&self, f: &Found, full: &str) -> bool {
        if !plausible_ref_name(full) {
            return false;
        }
        if self.reftable(&f.common_dir) {
            return self
                .git_call(&f.common_dir, &["rev-parse", "--verify", "-q", full])
                .ok();
        }
        f.common_dir.join(full).is_file() || self.packed_has(&f.common_dir, full)
    }

    fn remote_names(&self, f: &Found) -> Vec<String> {
        if self.reftable(&f.common_dir) {
            let out = self.git_call(&f.common_dir, &["remote"]);
            return out.text().lines().map(String::from).collect();
        }
        let mut names: BTreeSet<String> = BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(f.common_dir.join("refs/remotes")) {
            for e in rd.flatten() {
                names.insert(e.file_name().to_string_lossy().into_owned());
            }
        }
        self.with_packed(&f.common_dir, |set| {
            for name in set {
                if let Some(rest) = name.strip_prefix("refs/remotes/") {
                    if let Some((remote, _)) = rest.split_once('/') {
                        names.insert(remote.to_string());
                    }
                }
            }
        });
        names.into_iter().collect()
    }

    fn remote_head(&self, f: &Found, remote: &str) -> Option<String> {
        if !plausible_ref_name(remote) {
            return None;
        }
        let prefix = format!("refs/remotes/{remote}/");
        if self.reftable(&f.common_dir) {
            let name = format!("{prefix}HEAD");
            let out = self.git_call(&f.common_dir, &["symbolic-ref", "-q", name.as_str()]);
            return out
                .ok()
                .then(|| out.text())
                .and_then(|t| t.strip_prefix(&prefix).map(String::from));
        }
        let text = std::fs::read_to_string(f.common_dir.join(&prefix).join("HEAD")).ok()?;
        text.trim()
            .strip_prefix("ref:")
            .map(str::trim)
            .and_then(|t| t.strip_prefix(&prefix))
            .map(String::from)
    }

    fn pseudo_ref(&self, f: &Found, name: &str) -> bool {
        f.git_dir.join(name).is_file()
    }
}

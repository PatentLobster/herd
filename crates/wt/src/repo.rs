//! Parent checkouts: discovery under the repos root, resolving a REPO argument and the
//! "outside the roots" check for mutating commands.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::error::{Code, Error, Result};
use crate::git::{refs, Git};
use crate::paths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Canonical top folder of the parent checkout.
    pub path: PathBuf,
    /// Folder name; the key for per-repo config, state files and `<worktrees>/<name>/`.
    pub name: String,
}

impl Repo {
    pub fn at(path: PathBuf) -> Repo {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Repo { path, name }
    }
}

/// Every parent under the repos root, sorted by name without case. A folder is a parent when it
/// holds a `.git` folder; folders that are not are searched down to `repos.max_depth`.
pub fn parents(cfg: &Config) -> Result<Vec<Repo>> {
    let (repos, worktrees) = cfg.roots()?;
    if !repos.is_dir() {
        return Err(Error::new(
            Code::NotFound,
            format!("the repos root {} does not exist", repos.display()),
        ));
    }
    let mut found: BTreeSet<PathBuf> = BTreeSet::new();
    scan(cfg, repos, worktrees, 1, &mut found);
    let mut out: Vec<Repo> = found.into_iter().map(Repo::at).collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.path.cmp(&b.path))
    });
    Ok(out)
}

fn scan(cfg: &Config, dir: &Path, worktrees: &Path, depth: usize, found: &mut BTreeSet<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if cfg.exclude.contains(&name) {
            continue;
        }
        let canon = paths::canon(&path);
        if paths::under(&canon, worktrees, cfg.fold_case) {
            continue;
        }
        if path.join(".git").is_dir() {
            if cfg.is_parent_path(&canon) {
                found.insert(canon);
            }
        } else if depth < cfg.max_depth {
            scan(cfg, &path, worktrees, depth + 1, found);
        }
    }
}

/// The parent checkout of whatever repository or worktree `path` is in.
pub fn main_of(git: &Git, path: &Path) -> Result<PathBuf> {
    let out = git.run(
        path,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let common = out.text();
    if !out.ok() || common.is_empty() {
        return Err(Error::new(
            Code::NotFound,
            format!("{} is not inside a git repository", path.display()),
        ));
    }
    let c = PathBuf::from(common);
    let top = if c.file_name().map(|n| n == ".git").unwrap_or(false) {
        c.parent().map(Path::to_path_buf).unwrap_or(c)
    } else {
        c
    };
    Ok(paths::canon(&top))
}

/// Last path segment of a remote URL without `.git`: the repository's name on the server.
pub fn url_repo_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty()).then(|| name.to_string())
}

/// Resolve a REPO argument, in this order: `.` or empty (the repo of the current folder), a
/// folder name under the repos root, the same without case, the repository name from the remote
/// URL, an existing path.
pub fn resolve(cfg: &Config, git: &Git, arg: &str, cwd: &Path) -> Result<Repo> {
    if arg.is_empty() || arg == "." {
        return Ok(Repo::at(main_of(git, cwd)?));
    }
    let all = parents(cfg)?;
    let pick = |hits: Vec<&Repo>, how: &str| -> Result<Option<Repo>> {
        match hits.len() {
            0 => Ok(None),
            1 => Ok(Some(hits[0].clone())),
            _ => Err(Error::new(
                Code::Ambiguous,
                format!(
                    "{arg} matches more than one repo by {how}: {}",
                    hits.iter()
                        .map(|r| r.path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
            .hint("name the repo by its path")),
        }
    };
    if let Some(r) = pick(
        all.iter().filter(|r| r.name == arg).collect(),
        "folder name",
    )? {
        return Ok(r);
    }
    let lower = arg.to_lowercase();
    if let Some(r) = pick(
        all.iter()
            .filter(|r| r.name.to_lowercase() == lower)
            .collect(),
        "folder name",
    )? {
        return Ok(r);
    }
    if !arg.contains('/') {
        let by_url: Vec<&Repo> = all
            .iter()
            .filter(|r| {
                refs::remote_url(git, &r.path, &cfg.remote)
                    .and_then(|u| url_repo_name(&u))
                    .map(|n| n.to_lowercase() == lower)
                    .unwrap_or(false)
            })
            .collect();
        if let Some(r) = pick(by_url, "remote name")? {
            return Ok(r);
        }
    }
    let as_path = paths::expand_tilde(arg, cfg.home.as_deref());
    let as_path = if as_path.is_absolute() {
        as_path
    } else {
        cwd.join(as_path)
    };
    if as_path.exists() {
        return Ok(Repo::at(main_of(git, &as_path)?));
    }
    let (repos, _) = cfg.roots()?;
    Err(Error::new(
        Code::NotFound,
        format!(
            "no repo called {arg} in {}",
            paths::tilde(repos, cfg.home.as_deref())
        ),
    ))
}

/// Mutating commands act only on parents under the configured repos root.
pub fn require_managed(cfg: &Config, repo: &Repo) -> Result<()> {
    cfg.roots()?;
    if cfg.is_parent_path(&repo.path) && repo.path.join(".git").is_dir() {
        return Ok(());
    }
    Err(Error::new(
        Code::OutsideRoots,
        format!(
            "{} is not a parent checkout under the repos root; wt changes nothing outside the configured roots",
            repo.path.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_name_from_urls() {
        assert_eq!(
            url_repo_name("https://git.example.test/example-org/example-repo.git").as_deref(),
            Some("example-repo")
        );
        assert_eq!(
            url_repo_name("git@git.example.test:example-org/example-repo.git").as_deref(),
            Some("example-repo")
        );
        assert_eq!(
            url_repo_name("ssh://git@git.example.test:22/example-org/example-repo").as_deref(),
            Some("example-repo")
        );
        assert_eq!(
            url_repo_name("/srv/git/example-repo.git/").as_deref(),
            Some("example-repo")
        );
        assert_eq!(url_repo_name(""), None);
    }
}

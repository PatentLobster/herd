//! Default branch, base ref and ref questions answered through git.

use std::path::Path;

use crate::config::{Config, OrderItem};
use crate::git::{Git, Tri};

/// The two questions the default-branch rule asks. Answered by git here and from files in the
/// guard (`fsprobe`), so both follow the same configured order.
pub trait RefSource {
    /// The branch `refs/remotes/<remote>/HEAD` points at.
    fn remote_head(&self, remote: &str) -> Option<String>;
    fn has_local(&self, branch: &str) -> bool;
}

/// Per-repo override, then the configured order, then the fallback.
pub fn default_branch(cfg: &Config, repo_name: &str, src: &dyn RefSource) -> String {
    if let Some(b) = cfg
        .repo
        .get(repo_name)
        .and_then(|r| r.default_branch.clone())
    {
        return b;
    }
    for item in &cfg.default_order {
        match item {
            OrderItem::RemoteHead => {
                if let Some(b) = src.remote_head(&cfg.remote) {
                    return b;
                }
            }
            OrderItem::Local(name) => {
                if src.has_local(name) {
                    return name.clone();
                }
            }
        }
    }
    cfg.fallback.clone()
}

pub struct GitRefs<'a> {
    pub git: &'a Git,
    pub repo: &'a Path,
}

impl RefSource for GitRefs<'_> {
    fn remote_head(&self, remote: &str) -> Option<String> {
        let name = format!("refs/remotes/{remote}/HEAD");
        let out = self
            .git
            .run(self.repo, ["symbolic-ref", "--short", "-q", name.as_str()]);
        if !out.ok() {
            return None;
        }
        let text = out.text();
        text.strip_prefix(&format!("{remote}/")).map(String::from)
    }

    fn has_local(&self, branch: &str) -> bool {
        ref_exists(self.git, self.repo, &format!("refs/heads/{branch}")) == Tri::Yes
    }
}

/// Whether a full ref name exists. `rev-parse --verify -q` exits 1 for "no"; anything else that
/// is not 0 is unknown.
pub fn ref_exists(git: &Git, repo: &Path, full: &str) -> Tri {
    let out = git.run(repo, ["rev-parse", "--verify", "-q", full]);
    match out.code {
        Some(0) => Tri::Yes,
        Some(1) => Tri::No,
        _ => Tri::Unknown,
    }
}

/// `<remote>/<default>` when that ref exists, else the local default branch.
pub fn base_ref(cfg: &Config, git: &Git, repo: &Path, default: &str) -> String {
    let remote_ref = format!("refs/remotes/{}/{}", cfg.remote, default);
    if ref_exists(git, repo, &remote_ref) == Tri::Yes {
        format!("{}/{}", cfg.remote, default)
    } else {
        default.to_string()
    }
}

/// The checked-out branch of a checkout; empty when detached. None when git failed.
pub fn current_branch(git: &Git, dir: &Path) -> Option<String> {
    let out = git.run(dir, ["branch", "--show-current"]);
    out.ok().then(|| out.text())
}

/// Number of commits in `base..head`, or None when git could not tell.
pub fn count_commits(git: &Git, repo: &Path, base: &str, head: &str) -> Option<u64> {
    let range = format!("{base}..{head}");
    let out = git.run(repo, ["rev-list", "--count", range.as_str()]);
    if !out.ok() {
        return None;
    }
    out.text().parse().ok()
}

/// Number of commits reachable from `head` that no remote-tracking ref contains.
pub fn count_unpushed(git: &Git, repo: &Path, head: &str) -> Option<u64> {
    let out = git.run(repo, ["rev-list", "--count", head, "--not", "--remotes"]);
    if !out.ok() {
        return None;
    }
    out.text().parse().ok()
}

/// `head` is an ancestor of `base`. Exit 1 is "no"; other failures are unknown.
pub fn is_ancestor(git: &Git, repo: &Path, head: &str, base: &str) -> Tri {
    let out = git.run(repo, ["merge-base", "--is-ancestor", head, base]);
    match out.code {
        Some(0) => Tri::Yes,
        Some(1) => Tri::No,
        _ => Tri::Unknown,
    }
}

/// Some branch, remote branch or tag contains `head`.
pub fn contained_in_a_ref(git: &Git, repo: &Path, head: &str) -> Tri {
    let out = git.run(
        repo,
        [
            "for-each-ref",
            "--count=1",
            "--contains",
            head,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    );
    if !out.ok() {
        return Tri::Unknown;
    }
    Tri::from_bool(!out.text().is_empty())
}

/// The URL of a remote, when the remote exists.
pub fn remote_url(git: &Git, repo: &Path, remote: &str) -> Option<String> {
    let key = format!("remote.{remote}.url");
    let out = git.run(repo, ["config", "--get", key.as_str()]);
    if out.ok() {
        Some(out.text()).filter(|u| !u.is_empty())
    } else {
        None
    }
}

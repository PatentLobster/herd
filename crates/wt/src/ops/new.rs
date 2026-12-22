//! `wt new` and `wt open`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::error::{Code, Error, Result};
use crate::git::refs::{self, GitRefs};
use crate::git::{worktree, Tri};
use crate::ops::{App, Outcome};
use crate::repo::{self, Repo};
use crate::safety;
use crate::slug;

#[derive(Debug, Clone)]
pub struct NewArgs {
    pub repo: String,
    pub branch: String,
    pub base: Option<String>,
    /// False with `--no-fetch`.
    pub fetch: bool,
    /// `wt open`: fail when the branch exists neither locally nor on the remote.
    pub must_exist: bool,
    /// `--warm`: clone the parent's build folders into the worktree (`crate::warm`).
    pub warm: bool,
    /// Plain output: say the worktree's port on stderr.
    pub say_port: bool,
}

#[derive(Debug, Clone)]
pub struct Created {
    pub repo: Repo,
    pub branch: String,
    pub path: PathBuf,
    /// False when an existing worktree was reused.
    pub created: bool,
    pub branch_created: bool,
    pub base: Option<String>,
    pub fetched: bool,
    /// The worktree's port (`crate::port`), given once the worktree is there.
    pub port: Option<crate::port::Given>,
}

impl Created {
    pub fn to_json(&self) -> serde_json::Value {
        let mut v = json!({
            "repo": self.repo.name,
            "repo_path": self.repo.path,
            "branch": self.branch,
            "path": self.path,
            "created": self.created,
            "branch_created": self.branch_created,
            "base": self.base,
            "fetched": self.fetched,
        });
        let g = self.port.clone().unwrap_or_else(|| {
            let n = crate::port::of(&self.repo.name, &self.path);
            crate::port::Given {
                port: n,
                hashed: n,
                moved_now: None,
            }
        });
        crate::ops::port::stamp(&mut v, &g);
        v
    }
}

pub fn run(app: &mut App, args: &NewArgs) -> Result<Outcome> {
    let repo = repo::resolve(&app.cfg, &app.git, &args.repo, &app.cwd)?;
    safety::gate_parent(&app.cfg, &repo)?;
    let _lock = app.state()?.lock_repo(&repo, app.lock_wait)?;
    let made = create(
        app,
        &repo,
        &args.branch,
        args.base.as_deref(),
        args.fetch,
        args.must_exist,
    )?;
    let warm = args.warm.then(|| warm(app, &repo, &made.path));
    let mut result = made.to_json();
    result["warm"] = warm.map_or(serde_json::Value::Null, |w| w.to_json());
    if args.say_port {
        let n = made.port.as_ref().map_or(0, |g| g.port);
        app.say(format!("wt: port {n} ({})", crate::port::ENV));
    }
    // stdout is the path and nothing else, one line: callers read the last stdout line.
    Ok(Outcome::ok(format!("{}\n", made.path.display()), result))
}

/// `--warm` for the worktree at `path`: only one under the configured roots, and every
/// problem is a warning.
fn warm(app: &mut App, repo: &Repo, path: &std::path::Path) -> crate::warm::Warm {
    let worktree = match safety::gate_linked_worktree(&app.cfg, repo, path) {
        Ok(p) => p,
        Err(e) => {
            app.warn(
                "warm_skipped",
                format!("--warm: nothing cloned: {}", e.message),
            );
            return crate::warm::Warm::default();
        }
    };
    let manifests = match crate::warm::manifests(&app.git, &repo.path) {
        Ok(m) => m,
        Err(why) => {
            app.warn(
                "warm_manifests",
                format!(
                    "--warm: could not list package.json files ({why}); only target is looked at"
                ),
            );
            Vec::new()
        }
    };
    let steps = crate::warm::plan(&repo.path, &worktree, &crate::warm::candidates(&manifests));
    let mut warnings = Vec::new();
    let mut notes = Vec::new();
    let done = crate::warm::apply(
        &repo.path,
        &worktree,
        steps,
        crate::warm::clone_tree,
        |code, m| warnings.push((code.to_string(), m)),
        |m| notes.push(m),
    );
    for (code, m) in warnings {
        app.warn(&code, m);
    }
    for m in notes {
        app.say(m);
    }
    done
}

fn check_name(what: &str, name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('-') || name.chars().any(|c| c.is_control()) {
        return Err(Error::new(
            Code::NameNotAllowed,
            format!("{name:?} is not a usable {what}"),
        ));
    }
    Ok(())
}

/// Create the worktree for `branch`, or return the one that exists. The caller holds the repo
/// lock and has checked that `repo` is a managed parent.
pub fn create(
    app: &mut App,
    repo: &Repo,
    branch: &str,
    base: Option<&str>,
    fetch: bool,
    must_exist: bool,
) -> Result<Created> {
    let mut made = make(app, repo, branch, base, fetch, must_exist)?;
    made.port = Some(crate::ops::port::of_worktree(
        app,
        repo,
        &made.path,
        made.created,
    ));
    Ok(made)
}

/// `create` without the port.
fn make(
    app: &mut App,
    repo: &Repo,
    branch: &str,
    base: Option<&str>,
    fetch: bool,
    must_exist: bool,
) -> Result<Created> {
    let (_, worktrees_root) = app.cfg.roots()?;
    let worktrees_root = worktrees_root.to_path_buf();
    check_name("branch name", branch)?;
    if let Some(b) = base {
        check_name("base ref", b)?;
    }
    if !app
        .git
        .run(&repo.path, ["check-ref-format", "--branch", branch])
        .ok()
    {
        return Err(Error::new(
            Code::NameNotAllowed,
            format!("{branch:?} is not a valid branch name"),
        ));
    }
    let default = refs::default_branch(
        &app.cfg,
        &repo.name,
        &GitRefs {
            git: &app.git,
            repo: &repo.path,
        },
    );
    if app.cfg.is_protected(branch, &default) {
        return Err(Error::new(
            Code::ProtectedBranch,
            format!(
                "{branch} is a protected branch of {}; it belongs in the parent checkout and gets no worktree",
                repo.name
            ),
        ));
    }

    let all = worktree::list(&app.git, &repo.path)?;
    let (parent, linked) = match all.split_first() {
        Some(x) => x,
        None => {
            return Err(Error::new(
                Code::GitFailed,
                format!("git lists no worktree for {}", repo.path.display()),
            ))
        }
    };
    let reused = |path: PathBuf| Created {
        repo: repo.clone(),
        branch: branch.to_string(),
        path,
        created: false,
        branch_created: false,
        base: None,
        fetched: false,
        port: None,
    };
    if let Some(w) = linked.iter().find(|w| w.branch.as_deref() == Some(branch)) {
        if w.prunable.is_none() && w.path.exists() {
            if base.is_some() {
                app.warn(
                    "base_ignored",
                    format!("--base is ignored: {branch} already has a worktree"),
                );
            }
            return Ok(reused(crate::paths::canon(&w.path)));
        }
        // The registration is left over from a folder that is gone: drop it and recreate. A
        // folder that cannot be looked at is not "gone", and neither is one that lost its
        // `.git` file (a removal that stopped halfway): dropping the registration would leave
        // a worktree's files with nothing that knows them.
        match crate::paths::gone(&w.path) {
            Some(true) => {}
            Some(false) => {
                return Err(crate::ops::removal::git_file_missing(app, repo, &w.path));
            }
            None => {
                return Err(Error::new(
                    Code::Unverified,
                    format!(
                        "{branch} is registered at {}, and that folder cannot be read; nothing was changed",
                        w.path.display()
                    ),
                ));
            }
        }
        if w.locked.is_some() {
            return Err(Error::new(
                Code::Locked,
                format!(
                    "{branch} is registered at {} (folder gone) and locked",
                    w.path.display()
                ),
            )
            .hint(format!(
                "git -C {} worktree unlock {}",
                repo.path.display(),
                w.path.display()
            )));
        }
        // This registration only: `git worktree prune` would drop every other one whose
        // folder git can't find, a half-removed worktree's too.
        app.git.must(
            &repo.path,
            [
                std::ffi::OsStr::new("worktree"),
                std::ffi::OsStr::new("remove"),
                w.path.as_os_str(),
            ],
        )?;
        app.warn(
            "pruned",
            format!("{} was gone; its registration was pruned", w.path.display()),
        );
        app.log(
            "prune",
            &[("repo", json!(repo.name)), ("path", json!(w.path))],
        );
    }
    if parent.branch.as_deref() == Some(branch) {
        return Err(Error::new(
            Code::Conflict,
            format!(
                "{branch} is checked out in the parent {}. Run `wt demote {}` or `wt main {} --apply` first.",
                repo.path.display(),
                repo.name,
                repo.name
            ),
        ));
    }

    let dest = slug::dest_for(
        &worktrees_root,
        &repo.name,
        &slug::slug(branch, &app.cfg.strip_prefixes),
    );
    let dest = safety::gate_create(&app.cfg, repo, &dest)?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            Error::new(
                Code::Failed,
                format!("cannot create {}: {e}", dir.display()),
            )
        })?;
    }
    let dest_s = dest.to_string_lossy().into_owned();

    let unknown = |what: &str| {
        Error::new(
            Code::GitFailed,
            format!("could not check whether {what} exists in {}", repo.name),
        )
    };
    let mut fetched = false;
    let mut branch_created = false;
    let mut used_base = None;
    match refs::ref_exists(&app.git, &repo.path, &format!("refs/heads/{branch}")) {
        Tri::Unknown => return Err(unknown(branch)),
        Tri::Yes => {
            if base.is_some() {
                app.warn(
                    "base_ignored",
                    format!("--base is ignored: the branch {branch} already exists"),
                );
            }
            app.git
                .must(&repo.path, ["worktree", "add", dest_s.as_str(), branch])?;
        }
        Tri::No => {
            let remote = app.cfg.remote.clone();
            let want_fetch = fetch && app.cfg.fetch && !app.cfg.offline;
            if want_fetch && refs::remote_url(&app.git, &repo.path, &remote).is_some() {
                let out = app.git.run_timeout(
                    &repo.path,
                    ["fetch", "-q", remote.as_str()],
                    Duration::from_secs(app.cfg.fetch_timeout_seconds.max(1)),
                );
                if out.ok() {
                    fetched = true;
                } else {
                    let why: String = out.err_text().chars().take(200).collect();
                    app.warn(
                        "fetch_failed",
                        format!("fetch from {remote} failed ({why}); the base may be stale"),
                    );
                }
            }
            let remote_branch = format!("{remote}/{branch}");
            match refs::ref_exists(
                &app.git,
                &repo.path,
                &format!("refs/remotes/{remote_branch}"),
            ) {
                Tri::Unknown => return Err(unknown(&remote_branch)),
                Tri::Yes => {
                    if base.is_some() {
                        app.warn(
                            "base_ignored",
                            format!("--base is ignored: {remote_branch} already exists"),
                        );
                    }
                    app.git.must(
                        &repo.path,
                        [
                            "worktree",
                            "add",
                            "--track",
                            "-b",
                            branch,
                            dest_s.as_str(),
                            remote_branch.as_str(),
                        ],
                    )?;
                    branch_created = true;
                }
                Tri::No => {
                    if must_exist {
                        return Err(Error::new(
                            Code::NotFound,
                            format!("the branch {branch} exists neither locally nor on {remote}"),
                        )
                        .hint(format!("create it with `wt new {} {branch}`", repo.name)));
                    }
                    if !app.cfg.new_patterns.is_empty()
                        && !app.cfg.new_patterns.iter().any(|re| re.is_match(branch))
                    {
                        return Err(Error::new(
                            Code::NameNotAllowed,
                            format!("{branch} matches none of branch.new_patterns"),
                        ));
                    }
                    let b = match base {
                        Some(b) => b.to_string(),
                        None => refs::base_ref(&app.cfg, &app.git, &repo.path, &default),
                    };
                    app.git.must(
                        &repo.path,
                        [
                            "worktree",
                            "add",
                            "--no-track",
                            "-b",
                            branch,
                            dest_s.as_str(),
                            b.as_str(),
                        ],
                    )?;
                    branch_created = true;
                    used_base = Some(b);
                }
            }
        }
    }
    app.log(
        "new",
        &[
            ("repo", json!(repo.name)),
            ("path", json!(dest)),
            ("branch", json!(branch)),
        ],
    );
    if app.cfg.copy_worktreeinclude {
        copy_worktreeinclude(app, repo, &dest);
    }
    Ok(Created {
        repo: repo.clone(),
        branch: branch.to_string(),
        path: dest,
        created: true,
        branch_created,
        base: used_base,
        fetched,
        port: None,
    })
}

/// Most files one `.worktreeinclude` may bring along.
const MAX_INCLUDED: usize = 5_000;

/// Copy the files named in the parent's `.worktreeinclude` into a new worktree. The file
/// uses gitignore syntax. Only files that are untracked and ignored by git are copied (local
/// settings, env files); nothing that exists in the worktree is overwritten, symlinks are left
/// out, and a failure is a warning, never an error.
fn copy_worktreeinclude(app: &mut App, repo: &Repo, dest: &std::path::Path) {
    let list = repo.path.join(".worktreeinclude");
    if !list.is_file() {
        return;
    }
    let from = format!("--exclude-from={}", list.display());
    let out = app.git.run(
        &repo.path,
        ["ls-files", "--others", "--ignored", from.as_str(), "-z"],
    );
    if !out.ok() {
        app.warn(
            "worktreeinclude",
            format!("could not read .worktreeinclude: {}", out.err_text()),
        );
        return;
    }
    let mut copied = 0usize;
    let mut skipped = 0usize;
    for raw in out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty()) {
        let rel = String::from_utf8_lossy(raw).into_owned();
        let rel_path = std::path::Path::new(&rel);
        // Paths from git are relative and stay inside the repo; anything else is left alone.
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        // Only what git itself ignores: a pattern must not pull in ordinary untracked work.
        let ignored = app
            .git
            .run(&repo.path, ["check-ignore", "-q", "--", rel.as_str()]);
        if !ignored.ok() {
            continue;
        }
        let src = repo.path.join(rel_path);
        let dst = dest.join(rel_path);
        let is_file = std::fs::symlink_metadata(&src)
            .map(|m| m.file_type().is_file())
            .unwrap_or(false);
        if !is_file || dst.symlink_metadata().is_ok() {
            skipped += 1;
            continue;
        }
        if copied >= MAX_INCLUDED {
            app.warn(
                "worktreeinclude",
                format!(
                    ".worktreeinclude matches more than {MAX_INCLUDED} files; the rest was not copied"
                ),
            );
            break;
        }
        let ok = dst
            .parent()
            .map(|d| std::fs::create_dir_all(d).is_ok())
            .unwrap_or(false)
            && std::fs::copy(&src, &dst).is_ok();
        if ok {
            copied += 1;
        } else {
            skipped += 1;
            app.warn("worktreeinclude", format!("could not copy {rel}"));
        }
    }
    if copied > 0 || skipped > 0 {
        eprintln!("wt: .worktreeinclude: {copied} files copied, {skipped} left out");
    }
}

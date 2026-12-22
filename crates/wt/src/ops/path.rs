//! `wt path REPO BRANCH|SLUG`.

use serde_json::json;

use crate::error::{Code, Error, Result};
use crate::git::worktree;
use crate::ops::{App, Outcome};
use crate::paths;
use crate::repo;

pub fn run(app: &mut App, repo_arg: &str, key: &str) -> Result<Outcome> {
    let repo = repo::resolve(&app.cfg, &app.git, repo_arg, &app.cwd)?;
    let all = worktree::list(&app.git, &repo.path)?;
    let linked = all.get(1..).unwrap_or(&[]);
    // A relative key that names an existing folder is a path.
    let as_path = app.cwd.join(key);
    let key_abs = if key.contains('/') && as_path.exists() {
        as_path.to_string_lossy().into_owned()
    } else {
        key.to_string()
    };
    let hit = match worktree::find(linked, &key_abs, &app.cfg.strip_prefixes, app.cfg.fold_case)? {
        Some(w) => Some(w),
        None if key_abs != key => {
            worktree::find(linked, key, &app.cfg.strip_prefixes, app.cfg.fold_case)?
        }
        None => None,
    };
    let Some(w) = hit else {
        return Err(Error::new(Code::NotFound, format!("no worktree for {key}")));
    };
    let path = paths::canon(&w.path);
    let branch = w.branch.clone();
    let g = crate::ops::port::of_worktree(app, &repo, &path, false);
    let mut result = json!({"repo": repo.name, "branch": branch, "path": path});
    crate::ops::port::stamp(&mut result, &g);
    Ok(Outcome::ok(format!("{}\n", path.display()), result))
}

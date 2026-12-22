//! `wt new --warm`: clone the parent checkout's build folders into a new worktree with APFS
//! `clonefile(2)`, so the first build there starts warm. A clone shares the blocks of the
//! original until either side changes a file, so it costs little time and no space.
//!
//! What is cloned: `target` at the top of the checkout, and `node_modules` beside every
//! `package.json` git tracks. Nothing else is looked at, so there is no walk of the tree.
//! A folder that is a symbolic link, or that sits below one, is never followed and never
//! cloned. A folder that already exists in the worktree is left as it is. Every write lands
//! inside the worktree. A failure is a warning: the worktree is there either way.

use std::path::{Component, Path};

use serde_json::{json, Value};

use crate::git::Git;

/// What `--warm` did, by path relative to the checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Warm {
    pub cloned: Vec<String>,
    /// `(path, why)`.
    pub skipped: Vec<(String, String)>,
}

impl Warm {
    pub fn to_json(&self) -> Value {
        let skipped: Vec<Value> = self
            .skipped
            .iter()
            .map(|(path, why)| json!({"path": path, "why": why}))
            .collect();
        json!({"cloned": self.cloned, "skipped": skipped})
    }
}

/// One folder `--warm` looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Clone(String),
    /// Left out, and why. `link` is true when a symbolic link was in the way.
    Skip {
        path: String,
        why: String,
        link: bool,
    },
}

/// The folders to look for: `target`, and `node_modules` beside each tracked `package.json`
/// (`manifests`, paths relative to the checkout). Sorted, without repeats; a manifest inside a
/// `node_modules` folder is left out.
pub fn candidates(manifests: &[String]) -> Vec<String> {
    let mut out = vec!["target".to_string()];
    for m in manifests {
        let p = Path::new(m);
        if p.file_name().map(|n| n != "package.json").unwrap_or(true) {
            continue;
        }
        if p.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        let dir = p.parent().unwrap_or(Path::new(""));
        let modules = dir.join("node_modules");
        out.push(modules.to_string_lossy().into_owned());
    }
    out.sort();
    out.dedup();
    out
}

fn plain(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// The first folder above `rel` inside `top` that is not a plain folder: `Err((prefix, link))`,
/// with `link` true for a symbolic link and false for something missing or not a folder.
fn folders_above(top: &Path, rel: &Path) -> Result<(), (String, bool)> {
    let mut at = top.to_path_buf();
    let mut shown = std::path::PathBuf::new();
    let parts: Vec<Component> = rel.components().collect();
    for c in &parts[..parts.len().saturating_sub(1)] {
        at.push(c);
        shown.push(c);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err((shown.to_string_lossy().into_owned(), true))
            }
            Ok(m) if m.is_dir() => {}
            _ => return Err((shown.to_string_lossy().into_owned(), false)),
        }
    }
    Ok(())
}

/// What to do with each candidate, looking at `parent` and `worktree` without following a
/// link. A candidate the parent doesn't have is left out without a word.
pub fn plan(parent: &Path, worktree: &Path, candidates: &[String]) -> Vec<Step> {
    let mut steps = Vec::new();
    let skip = |path: &str, why: String, link: bool| Step::Skip {
        path: path.to_string(),
        why,
        link,
    };
    for rel in candidates {
        if !plain(rel) {
            continue;
        }
        let r = Path::new(rel);
        match folders_above(parent, r) {
            Ok(()) => {}
            Err((at, true)) => {
                steps.push(skip(
                    rel,
                    format!(
                        "{at} is a symbolic link in the parent checkout; links are not followed"
                    ),
                    true,
                ));
                continue;
            }
            Err((_, false)) => continue,
        }
        match std::fs::symlink_metadata(parent.join(r)) {
            Err(_) => continue,
            Ok(m) if m.file_type().is_symlink() => {
                steps.push(skip(
                    rel,
                    "is a symbolic link in the parent checkout; links are not followed or cloned"
                        .into(),
                    true,
                ));
                continue;
            }
            Ok(m) if !m.is_dir() => {
                steps.push(skip(
                    rel,
                    "is not a folder in the parent checkout".into(),
                    false,
                ));
                continue;
            }
            Ok(_) => {}
        }
        match folders_above(worktree, r) {
            Ok(()) => {}
            Err((at, true)) => {
                steps.push(skip(
                    rel,
                    format!("{at} is a symbolic link in the worktree; links are not followed"),
                    true,
                ));
                continue;
            }
            Err((at, false)) => {
                steps.push(skip(
                    rel,
                    format!("{at} is not a folder in the worktree"),
                    false,
                ));
                continue;
            }
        }
        if std::fs::symlink_metadata(worktree.join(r)).is_ok() {
            steps.push(skip(
                rel,
                "already exists in the worktree; left as it is".into(),
                false,
            ));
            continue;
        }
        steps.push(Step::Clone(rel.clone()));
    }
    steps
}

/// The tracked `package.json` files of the parent checkout, from git's index.
pub fn manifests(git: &Git, parent: &Path) -> Result<Vec<String>, String> {
    let out = git.run(
        parent,
        [
            "ls-files",
            "-z",
            "--",
            "package.json",
            ":(glob)**/package.json",
        ],
    );
    if !out.ok() {
        return Err(out.err_text());
    }
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect())
}

/// Why cloning cannot work here at all, from the error of the first clone; None when the
/// error is about that one folder only.
pub fn unavailable(e: &std::io::Error) -> Option<String> {
    let code = e.raw_os_error();
    if code == Some(libc::ENOTSUP) || code == Some(libc::EOPNOTSUPP) {
        Some("this file system cannot clone files (clonefile: not supported)".into())
    } else if code == Some(libc::EXDEV) {
        Some("the worktree and the parent checkout are on different volumes".into())
    } else if e.kind() == std::io::ErrorKind::Unsupported {
        Some("clonefile(2) is only on macOS".into())
    } else {
        None
    }
}

/// Clone the folder `src` to `dst`, which must not exist, with `clonefile(2)`. A link at `src`
/// is cloned as a link, never followed (`CLONE_NOFOLLOW`); links inside the folder stay links.
#[cfg(target_os = "macos")]
pub fn clone_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // <sys/clonefile.h>
    const CLONE_NOFOLLOW: u32 = 0x0001;
    const CLONE_NOOWNERCOPY: u32 = 0x0002;
    let s = CString::new(src.as_os_str().as_bytes())?;
    let d = CString::new(dst.as_os_str().as_bytes())?;
    // SAFETY: two NUL-terminated paths that live for the call.
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW | CLONE_NOOWNERCOPY) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
pub fn clone_tree(_src: &Path, _dst: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "clonefile(2) is only on macOS",
    ))
}

/// Carry out `steps`. `warn(code, message)` reports a problem, `note(message)` the rest. After
/// the first error that says cloning cannot work here, the remaining folders are skipped.
pub fn apply(
    parent: &Path,
    worktree: &Path,
    steps: Vec<Step>,
    clone: impl Fn(&Path, &Path) -> std::io::Result<()>,
    mut warn: impl FnMut(&str, String),
    mut note: impl FnMut(String),
) -> Warm {
    let mut done = Warm::default();
    let mut off: Option<String> = None;
    for step in steps {
        match step {
            Step::Skip { path, why, link } => {
                if link {
                    warn("warm_link", format!("--warm: {path} not cloned: {why}"));
                } else {
                    note(format!("wt: --warm: {path} not cloned: {why}"));
                }
                done.skipped.push((path, why));
            }
            Step::Clone(rel) => {
                if let Some(why) = &off {
                    done.skipped.push((rel, why.clone()));
                    continue;
                }
                match clone(&parent.join(&rel), &worktree.join(&rel)) {
                    Ok(()) => done.cloned.push(rel),
                    Err(e) => match unavailable(&e) {
                        Some(why) => {
                            warn(
                                "warm_unavailable",
                                format!("--warm: nothing more is cloned: {why}"),
                            );
                            done.skipped.push((rel, why.clone()));
                            off = Some(why);
                        }
                        None => {
                            let why = format!("clonefile failed: {e}");
                            warn("warm_failed", format!("--warm: {rel} not cloned: {why}"));
                            done.skipped.push((rel, why));
                        }
                    },
                }
            }
        }
    }
    if !done.cloned.is_empty() {
        note(format!("wt: --warm: cloned {}", done.cloned.join(", ")));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn candidates_are_target_and_node_modules_beside_tracked_manifests() {
        let got = candidates(&s(&[
            "package.json",
            "web/package.json",
            "web/package.json",
            "tools/ui/package.json",
            "vendor/node_modules/left-pad/package.json",
            "docs/not-a-package.json",
        ]));
        assert_eq!(
            got,
            s(&[
                "node_modules",
                "target",
                "tools/ui/node_modules",
                "web/node_modules"
            ])
        );
        assert_eq!(candidates(&[]), s(&["target"]));
    }

    struct Two {
        _tmp: tempfile::TempDir,
        parent: std::path::PathBuf,
        wt: std::path::PathBuf,
        outside: std::path::PathBuf,
    }

    fn two() -> Two {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (parent, wt, outside) = (root.join("parent"), root.join("wt"), root.join("outside"));
        for d in [&parent, &wt, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        Two {
            _tmp: tmp,
            parent,
            wt,
            outside,
        }
    }

    #[test]
    fn the_plan_clones_what_the_parent_has_and_skips_links_and_existing_folders() {
        let t = two();
        std::fs::create_dir_all(t.parent.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(t.parent.join("web/node_modules")).unwrap();
        std::fs::create_dir_all(t.wt.join("web/node_modules")).unwrap();
        std::fs::create_dir_all(t.parent.join("api/node_modules")).unwrap();
        // The worktree's branch has no `api` folder.
        symlink(&t.outside, t.parent.join("target")).unwrap();
        let steps = plan(
            &t.parent,
            &t.wt,
            &s(&[
                "api/node_modules",
                "gone/node_modules",
                "node_modules",
                "target",
                "web/node_modules",
            ]),
        );
        assert_eq!(steps.len(), 4, "{steps:?}");
        assert!(
            matches!(&steps[0], Step::Skip { path, link: false, why } if path == "api/node_modules" && why.contains("api is not a folder in the worktree"))
        );
        assert_eq!(steps[1], Step::Clone("node_modules".into()));
        assert!(
            matches!(&steps[2], Step::Skip { path, link: true, why } if path == "target" && why.contains("symbolic link"))
        );
        assert!(
            matches!(&steps[3], Step::Skip { path, link: false, why } if path == "web/node_modules" && why.contains("already exists"))
        );
    }

    #[test]
    fn no_link_on_the_way_is_followed_on_either_side() {
        let t = two();
        // In the parent, `web` is a link to a folder outside that has node_modules.
        std::fs::create_dir_all(t.outside.join("node_modules")).unwrap();
        symlink(&t.outside, t.parent.join("web")).unwrap();
        // In the worktree, `ui` is a link to a folder outside.
        std::fs::create_dir_all(t.parent.join("ui/node_modules")).unwrap();
        symlink(&t.outside, t.wt.join("ui")).unwrap();
        let steps = plan(
            &t.parent,
            &t.wt,
            &s(&["ui/node_modules", "web/node_modules"]),
        );
        assert!(
            matches!(&steps[0], Step::Skip { link: true, why, .. } if why.starts_with("ui is a symbolic link in the worktree")),
            "{steps:?}"
        );
        assert!(
            matches!(&steps[1], Step::Skip { link: true, why, .. } if why.starts_with("web is a symbolic link in the parent")),
            "{steps:?}"
        );
        // A path from git that is not plain is never used.
        assert!(plan(&t.parent, &t.wt, &s(&["../outside/node_modules", "/abs"])).is_empty());
    }

    #[test]
    fn apply_stops_cloning_once_the_file_system_cannot() {
        let t = two();
        let steps = vec![
            Step::Clone("a".into()),
            Step::Skip {
                path: "b".into(),
                why: "is a symbolic link".into(),
                link: true,
            },
            Step::Clone("c".into()),
            Step::Clone("d".into()),
        ];
        let calls = std::cell::RefCell::new(Vec::new());
        let mut warnings = Vec::new();
        let done = apply(
            &t.parent,
            &t.wt,
            steps,
            |src, _| {
                calls.borrow_mut().push(src.to_path_buf());
                if src.ends_with("c") {
                    Err(std::io::Error::from_raw_os_error(libc::ENOTSUP))
                } else {
                    Ok(())
                }
            },
            |code, m| warnings.push((code.to_string(), m)),
            |_| {},
        );
        assert_eq!(done.cloned, s(&["a"]));
        let skipped: Vec<&str> = done.skipped.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(skipped, ["b", "c", "d"]);
        assert!(done.skipped[2].1.contains("cannot clone"));
        assert_eq!(calls.borrow().len(), 2, "d is never tried");
        let codes: Vec<&str> = warnings.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, ["warm_link", "warm_unavailable"]);
        assert_eq!(
            done.to_json()["skipped"][0],
            json!({"path": "b", "why": "is a symbolic link"})
        );
    }

    #[test]
    fn a_failure_of_one_folder_does_not_stop_the_others() {
        let t = two();
        let done = apply(
            &t.parent,
            &t.wt,
            vec![Step::Clone("a".into()), Step::Clone("b".into())],
            |src, _| {
                if src.ends_with("a") {
                    Err(std::io::Error::from_raw_os_error(libc::EACCES))
                } else {
                    Ok(())
                }
            },
            |_, _| {},
            |_| {},
        );
        assert_eq!(done.cloned, s(&["b"]));
        assert!(done.skipped[0].1.starts_with("clonefile failed"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clone_tree_clones_a_folder_with_its_links_as_links() {
        let t = two();
        let src = t.parent.join("target");
        std::fs::create_dir_all(src.join("debug")).unwrap();
        std::fs::write(src.join("debug/app"), b"binary").unwrap();
        symlink("debug/app", src.join("latest")).unwrap();
        let dst = t.wt.join("target");
        match clone_tree(&src, &dst) {
            Ok(()) => {
                assert_eq!(std::fs::read(dst.join("debug/app")).unwrap(), b"binary");
                let link = std::fs::symlink_metadata(dst.join("latest")).unwrap();
                assert!(link.file_type().is_symlink());
                // The clone is a copy: a change to it leaves the original alone.
                std::fs::write(dst.join("debug/app"), b"changed").unwrap();
                assert_eq!(std::fs::read(src.join("debug/app")).unwrap(), b"binary");
                // An existing destination is refused, never merged.
                assert!(clone_tree(&src, &dst).is_err());
            }
            Err(e) => assert!(unavailable(&e).is_some(), "{e}"),
        }
    }
}

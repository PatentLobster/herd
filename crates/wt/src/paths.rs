//! Canonical paths, containment, case folding and display shortening.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Expand a leading `~` or `~/`. Anything else is returned as it is.
pub fn expand_tilde(s: &str, home: Option<&Path>) -> PathBuf {
    if let Some(h) = home {
        if s == "~" {
            return h.to_path_buf();
        }
        if let Some(rest) = s.strip_prefix("~/") {
            return h.join(rest);
        }
    }
    PathBuf::from(s)
}

/// Collapse `.` and `..` without touching the file system. Meant for absolute paths.
pub fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Canonical form: the deepest existing ancestor is resolved with `realpath`, the rest is
/// normalised. Works for paths that do not exist yet.
pub fn canon(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    let norm = lexical(p);
    let mut cur = norm.clone();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for t in tail.iter().rev() {
                out.push(t);
            }
            return out;
        }
        match cur.file_name() {
            Some(n) => {
                tail.push(n.to_os_string());
                if !cur.pop() {
                    return norm;
                }
            }
            None => return norm,
        }
    }
}

/// Whether the file system that holds `dir` ignores case. Probed by looking the folder up under
/// a name with the case of its last component flipped. A folder that does not exist reads as
/// case-sensitive.
pub fn case_insensitive(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return false;
    };
    let name = name.to_string_lossy();
    let flipped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    if flipped == name {
        return false;
    }
    match std::fs::metadata(parent.join(flipped)) {
        Ok(other) => other.dev() == meta.dev() && other.ino() == meta.ino(),
        Err(_) => false,
    }
}

fn folded(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// `path` is `root` or below it. Both must already be canonical. `fold` compares without case.
pub fn under(path: &Path, root: &Path, fold: bool) -> bool {
    if fold {
        folded(path).starts_with(folded(root))
    } else {
        path.starts_with(root)
    }
}

/// Same path, with the same folding rule as `under`.
pub fn same(a: &Path, b: &Path, fold: bool) -> bool {
    if fold {
        folded(a) == folded(b)
    } else {
        a == b
    }
}

/// Replace the home folder with `~` for messages.
pub fn tilde(p: &Path, home: Option<&Path>) -> String {
    if let Some(h) = home {
        if let Ok(rest) = p.strip_prefix(h) {
            if rest.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rest.display());
        }
    }
    p.display().to_string()
}

/// Number of path components below `root`, or None when `path` is not under it.
pub fn depth_below(path: &Path, root: &Path, fold: bool) -> Option<usize> {
    if !under(path, root, fold) {
        return None;
    }
    Some(path.components().count() - root.components().count())
}

/// Whether nothing is at `p`. `Some(true)`: it does not exist. `Some(false)`: something is
/// there (a dangling symlink counts). `None`: it could not be looked at (no permission, an
/// input/output error), which is not the same as "gone".
pub fn gone(p: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(p) {
        Ok(_) => Some(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(true),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_expands_only_at_the_start() {
        let home = Path::new("/home/user");
        assert_eq!(expand_tilde("~", Some(home)), PathBuf::from("/home/user"));
        assert_eq!(
            expand_tilde("~/src", Some(home)),
            PathBuf::from("/home/user/src")
        );
        assert_eq!(expand_tilde("/a/~/b", Some(home)), PathBuf::from("/a/~/b"));
        assert_eq!(
            expand_tilde("~other/x", Some(home)),
            PathBuf::from("~other/x")
        );
        assert_eq!(expand_tilde("~/src", None), PathBuf::from("~/src"));
    }

    #[test]
    fn lexical_collapses_dots() {
        assert_eq!(lexical(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(lexical(Path::new("/../..")), PathBuf::from("/"));
    }

    #[test]
    fn canon_handles_paths_that_do_not_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(tmp.path()).unwrap();
        let missing = tmp.path().join("a/../b/c");
        assert_eq!(canon(&missing), real.join("b/c"));
    }

    #[test]
    fn under_is_component_wise() {
        assert!(under(Path::new("/a/b/c"), Path::new("/a/b"), false));
        assert!(under(Path::new("/a/b"), Path::new("/a/b"), false));
        assert!(!under(Path::new("/a/bc"), Path::new("/a/b"), false));
        assert!(!under(Path::new("/a/B/c"), Path::new("/a/b"), false));
        assert!(under(Path::new("/a/B/c"), Path::new("/a/b"), true));
    }

    #[test]
    fn tilde_shortens_home() {
        let home = Path::new("/home/user");
        assert_eq!(tilde(Path::new("/home/user/src/x"), Some(home)), "~/src/x");
        assert_eq!(tilde(Path::new("/home/user"), Some(home)), "~");
        assert_eq!(tilde(Path::new("/srv/x"), Some(home)), "/srv/x");
    }

    #[test]
    fn depth_counts_components() {
        assert_eq!(
            depth_below(Path::new("/a/b/c"), Path::new("/a"), false),
            Some(2)
        );
        assert_eq!(
            depth_below(Path::new("/a"), Path::new("/a"), false),
            Some(0)
        );
        assert_eq!(depth_below(Path::new("/x"), Path::new("/a"), false), None);
    }
}

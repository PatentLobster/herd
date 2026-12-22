//! Small glob helpers: `*`, `?` inside one name, `**` for any number of folders.

use std::path::{Path, PathBuf};

/// Wildcard match where `*` matches any run of characters (including `/`) and `?` one character.
pub fn wild(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn has_wild(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

const MAX_DEPTH: usize = 12;

/// Expand an absolute glob pattern into existing paths, sorted. At most `limit` results.
pub fn expand(pattern: &str, limit: usize) -> Vec<PathBuf> {
    if !pattern.starts_with('/') {
        return Vec::new();
    }
    let segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let mut out = Vec::new();
    walk(Path::new("/"), &segs, 0, limit, &mut out);
    out.sort();
    out.dedup();
    out
}

fn walk(base: &Path, segs: &[&str], depth: usize, limit: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= limit {
        return;
    }
    let Some((first, rest)) = segs.split_first() else {
        if base.exists() {
            out.push(base.to_path_buf());
        }
        return;
    };
    if *first == "**" {
        walk(base, rest, depth, limit, out);
        if depth >= MAX_DEPTH {
            return;
        }
        for (name, is_dir) in entries(base) {
            if is_dir {
                walk(&base.join(name), segs, depth + 1, limit, out);
            }
        }
    } else if has_wild(first) {
        for (name, _) in entries(base) {
            if wild(first, &name) {
                walk(&base.join(name), rest, depth, limit, out);
            }
        }
    } else {
        walk(&base.join(first), rest, depth, limit, out);
    }
}

/// Names in a folder with "is a real folder" (symlinks are not followed).
fn entries(dir: &Path) -> Vec<(String, bool)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<(String, bool)> = rd
        .flatten()
        .map(|e| {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            (e.file_name().to_string_lossy().into_owned(), is_dir)
        })
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wild("release/*", "release/1.2"));
        assert!(wild("*", "anything/at/all"));
        assert!(wild("v?", "v1"));
        assert!(!wild("v?", "v12"));
        assert!(wild("a*b*c", "a-x-b-y-c"));
        assert!(!wild("a*b*c", "a-x-b-y"));
        assert!(wild("main", "main"));
        assert!(!wild("main", "mainline"));
        assert!(wild("", ""));
        assert!(!wild("", "x"));
    }

    #[test]
    fn expand_finds_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::write(root.join("a/one.jsonl"), "").unwrap();
        std::fs::write(root.join("a/b/two.jsonl"), "").unwrap();
        std::fs::write(root.join("a/b/c/three.jsonl.zst"), "").unwrap();
        std::fs::write(root.join("a/b/c/other.txt"), "").unwrap();
        let r = root.display().to_string();

        let all = expand(&format!("{r}/a/**/*.jsonl*"), 100);
        assert_eq!(all.len(), 3, "{all:?}");

        let one = expand(&format!("{r}/a/*.jsonl"), 100);
        assert_eq!(one, vec![root.join("a/one.jsonl")]);

        let exact = expand(&format!("{r}/a/b/two.jsonl"), 100);
        assert_eq!(exact, vec![root.join("a/b/two.jsonl")]);

        assert!(expand(&format!("{r}/missing/*.x"), 100).is_empty());
        assert!(expand("relative/*.x", 100).is_empty());
        assert_eq!(expand(&format!("{r}/a/**/*.jsonl*"), 2).len(), 2);
    }
}

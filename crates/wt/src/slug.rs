//! Branch name to folder name and the destination path.

use std::path::{Path, PathBuf};

/// Strip the first matching prefix, replace every run of characters outside
/// `A-Z a-z 0-9 . _ + -` with `-`, trim `-` and `.`, fall back to `wt`.
pub fn slug(branch: &str, strip_prefixes: &[String]) -> String {
    let mut b = branch;
    for p in strip_prefixes {
        if !p.is_empty() {
            if let Some(rest) = b.strip_prefix(p.as_str()) {
                b = rest;
                break;
            }
        }
    }
    let mut out = String::with_capacity(b.len());
    let mut in_run = false;
    for c in b.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        "wt".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `<worktrees>/<repo folder name>/<slug>`; `-2`, `-3` and so on when the folder exists.
pub fn dest_for(worktrees: &Path, repo_name: &str, slug: &str) -> PathBuf {
    let dir = worktrees.join(repo_name);
    let mut dest = dir.join(slug);
    let mut n = 2;
    while dest.symlink_metadata().is_ok() {
        dest = dir.join(format!("{slug}-{n}"));
        n += 1;
    }
    dest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(b: &str) -> String {
        slug(b, &[])
    }

    #[test]
    fn slug_rules() {
        assert_eq!(s("feature/ACME-123"), "feature-ACME-123");
        assert_eq!(s("a//b  c"), "a-b-c");
        assert_eq!(s("-x-"), "x");
        assert_eq!(s(".."), "wt");
        assert_eq!(s(""), "wt");
        assert_eq!(s("a/../b"), "a-..-b");
        assert_eq!(s("v1.2+build_3"), "v1.2+build_3");
        assert_eq!(s("fix/ünï"), "fix-n");
    }

    #[test]
    fn slug_strips_one_configured_prefix() {
        let p = vec!["user/".to_string(), "team/".to_string()];
        assert_eq!(slug("user/feature/x", &p), "feature-x");
        assert_eq!(slug("team/y", &p), "y");
        assert_eq!(slug("other/y", &p), "other-y");
        assert_eq!(slug("user/", &p), "wt");
    }

    #[test]
    fn dest_adds_a_number_when_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert_eq!(
            dest_for(root, "example-repo", "x"),
            root.join("example-repo/x")
        );
        std::fs::create_dir_all(root.join("example-repo/x")).unwrap();
        assert_eq!(
            dest_for(root, "example-repo", "x"),
            root.join("example-repo/x-2")
        );
        std::fs::create_dir_all(root.join("example-repo/x-2")).unwrap();
        assert_eq!(
            dest_for(root, "example-repo", "x"),
            root.join("example-repo/x-3")
        );
    }
}

//! `git status --porcelain=v2 -z` split into tracked changes, untracked files and
//! ignored paths worth keeping.

use std::path::Path;

use crate::git::Git;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dirty {
    pub tracked: Vec<String>,
    pub untracked: Vec<String>,
    /// Ignored paths that are not regenerable.
    pub ignored_keep: Vec<String>,
    /// Folders git could not open (no permission): what is in them was not looked at.
    pub unreadable: Vec<String>,
}

impl Dirty {
    pub fn is_clean(&self) -> bool {
        self.tracked.is_empty() && self.untracked.is_empty() && self.ignored_keep.is_empty()
    }
}

/// An ignored path is regenerable when any of its components is in `names` or ends with one of
/// `suffixes`.
pub fn regenerable(path: &str, names: &[String], suffixes: &[String]) -> bool {
    path.trim_end_matches('/')
        .split('/')
        .filter(|c| !c.is_empty())
        .any(|c| names.iter().any(|n| n == c) || suffixes.iter().any(|s| c.ends_with(s.as_str())))
}

/// Parse porcelain v2 with `-z`. Entry kinds: `1` changed, `2` renamed or copied (followed by one
/// extra field, the original path), `u` unmerged, `?` untracked, `!` ignored, `#` header.
pub fn parse(bytes: &[u8], names: &[String], suffixes: &[String]) -> Dirty {
    let mut d = Dirty::default();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(field);
        let mut it = text.splitn(2, ' ');
        let kind = it.next().unwrap_or("");
        let rest = it.next().unwrap_or("");
        match kind {
            "1" => d.tracked.push(nth_field(rest, 7).to_string()),
            "2" => {
                d.tracked.push(nth_field(rest, 8).to_string());
                fields.next(); // the original path
            }
            "u" => d.tracked.push(nth_field(rest, 9).to_string()),
            "?" => d.untracked.push(rest.to_string()),
            "!" if !regenerable(rest, names, suffixes) => d.ignored_keep.push(rest.to_string()),
            _ => {}
        }
    }
    d
}

/// The text after `n` space-separated fields (the path may contain spaces).
fn nth_field(s: &str, n: usize) -> &str {
    let mut rest = s;
    for _ in 0..n {
        match rest.split_once(' ') {
            Some((_, r)) => rest = r,
            None => return "",
        }
    }
    rest
}

/// The folders git's warnings say it could not open, as it names them (relative, ending in
/// `/`). git reads such a folder as empty and still exits 0.
pub fn unopened(stderr: &str) -> Vec<String> {
    const MARK: &str = "could not open directory '";
    stderr
        .lines()
        .filter_map(|l| {
            let rest = &l[l.find(MARK)? + MARK.len()..];
            Some(rest[..rest.rfind("':")?].to_string())
        })
        .collect()
}

/// The dirty state of a worktree, or None when git could not tell (unknown, never "clean").
pub fn dirty(git: &Git, path: &Path, names: &[String], suffixes: &[String]) -> Option<Dirty> {
    // In the C locale, so its warnings are the words `unopened` reads.
    let out = git.run_env(
        path,
        [
            "status",
            "--porcelain=v2",
            "-z",
            "--ignored=matching",
            "--untracked-files=normal",
        ],
        &[("LC_ALL", std::ffi::OsStr::new("C"))],
        super::DEFAULT_TIMEOUT,
    );
    if !out.ok() {
        return None;
    }
    let mut d = parse(&out.stdout, names, suffixes);
    d.unreadable = unopened(&String::from_utf8_lossy(&out.stderr));
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_every_entry_kind() {
        let raw = b"# branch.oid abc\x001 .M N... 100644 100644 100644 aaa bbb src/a b.rs\x002 RM N... 100644 100644 100644 aaa bbb R100 new name.txt\x00old name.txt\x00u UU N... 100644 100644 100644 100644 a b c conflicted.txt\x00? notes.md\x00? dir with space/\x00! node_modules/\x00! .env\x00! pkg/thing.egg-info/\x00! deep/build/out.bin\x00";
        let d = parse(raw, &v(&["node_modules", "build"]), &v(&[".egg-info"]));
        assert_eq!(
            d.tracked,
            v(&["src/a b.rs", "new name.txt", "conflicted.txt"])
        );
        assert_eq!(d.untracked, v(&["notes.md", "dir with space/"]));
        assert_eq!(d.ignored_keep, v(&[".env"]));
        assert!(!d.is_clean());
    }

    #[test]
    fn folders_git_could_not_open() {
        let err = "warning: could not open directory 'config/': Permission denied\nwarning: could not open directory 'a b/it's/': Permission denied\nwarning: something else\n";
        assert_eq!(unopened(err), v(&["config/", "a b/it's/"]));
        assert!(unopened("").is_empty());
    }

    #[test]
    fn empty_output_is_clean() {
        assert!(parse(b"", &[], &[]).is_clean());
    }

    #[test]
    fn regenerable_looks_at_every_component() {
        let names = v(&["target", ".DS_Store"]);
        let suff = v(&[".pyc"]);
        assert!(regenerable("target/", &names, &suff));
        assert!(regenerable("crates/x/target/debug/foo", &names, &suff));
        assert!(regenerable("a/b/mod.pyc", &names, &suff));
        assert!(regenerable(".DS_Store", &names, &suff));
        assert!(!regenerable("targets/", &names, &suff));
        assert!(!regenerable(".env.local", &names, &suff));
    }
}

//! What the lanes read of an item's pull request (profile.md section 3, "Lanes"): the files
//! it changes at its head, matched against path globs, how many files and lines it changes,
//! and the labels its bands read (`risk:N` and `complexity:N` unless `[band_labels]` names
//! others). Read from the PR's forge snapshot (data.md section 6), never from GitHub.

use serde_json::Value;

/// Why `glob` is not a path glob herd reads; `None` when it is.
///
/// A glob names files from the repository's root, with `/` between folders. `*` matches any
/// run of characters within one name, `?` one character, and `**` (only as a whole name) any
/// number of folders.
pub fn glob_problem(glob: &str) -> Option<String> {
    if glob.is_empty() {
        return Some("a path glob may not be empty".into());
    }
    if glob.starts_with('/') {
        return Some(format!(
            "{glob:?} starts with /: a glob is read from the repository's root"
        ));
    }
    if glob.ends_with('/') {
        return Some(format!(
            "{glob:?} ends with /: write {:?} for everything in a folder",
            format!("{glob}**")
        ));
    }
    if glob.contains('\\') || glob.chars().any(char::is_control) {
        return Some(format!("{glob:?} holds a backslash or a control character"));
    }
    for name in glob.split('/') {
        if name.is_empty() || name == "." || name == ".." {
            return Some(format!("{glob:?} has an empty, . or .. folder"));
        }
        if name != "**" && name.contains("**") {
            return Some(format!(
                "{glob:?}: ** stands only as a whole name, as in docs/**"
            ));
        }
    }
    None
}

/// Whether `path` (a file a pull request changes, from the repository's root) matches `glob`.
/// A glob with no `/` matches a file's name in any folder (`*.tf`, `CLAUDE.md`); one with a `/`
/// matches the whole path (`.github/**`, `helm/**`).
pub fn glob_matches(glob: &str, path: &str) -> bool {
    let path = path.trim_start_matches('/');
    if !glob.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return name_matches(
            &glob.chars().collect::<Vec<_>>(),
            &name.chars().collect::<Vec<_>>(),
        );
    }
    let g: Vec<&str> = glob.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    names_match(&g, &p)
}

fn names_match(g: &[&str], p: &[&str]) -> bool {
    match g.split_first() {
        None => p.is_empty(),
        Some((&"**", rest)) => (0..=p.len()).any(|i| names_match(rest, &p[i..])),
        Some((first, rest)) => match p.split_first() {
            Some((name, after)) => {
                name_matches(
                    &first.chars().collect::<Vec<_>>(),
                    &name.chars().collect::<Vec<_>>(),
                ) && names_match(rest, after)
            }
            None => false,
        },
    }
}

fn name_matches(g: &[char], n: &[char]) -> bool {
    match g.split_first() {
        None => n.is_empty(),
        Some(('*', rest)) => (0..=n.len()).any(|i| name_matches(rest, &n[i..])),
        Some(('?', rest)) => !n.is_empty() && name_matches(rest, &n[1..]),
        Some((c, rest)) => n.first() == Some(c) && name_matches(rest, &n[1..]),
    }
}

/// The first glob of `globs` that `path` matches.
pub fn first_match<'a>(globs: &'a [String], path: &str) -> Option<&'a str> {
    globs
        .iter()
        .find(|g| glob_matches(g, path))
        .map(String::as_str)
}

/// A pull request as the lanes read it from its forge snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanePr {
    /// `owner/name#n`, for the reasons herd gives.
    pub name: String,
    /// Its head commit when herd read it.
    pub head: String,
    /// The files it changes at `head`, as far as herd read them; `None`: herd has not read
    /// them (it reads them only for the PRs of open items).
    pub files: Option<Vec<String>>,
    /// How many files it changes; more than `files` holds when herd read only some.
    pub files_total: u64,
    /// Its labels; `None`: not read.
    pub labels: Option<Vec<String>>,
    /// The lines it changes at `head`, added and deleted together; `None`: not read.
    pub lines: Option<u64>,
    /// herd read it in full, files and labels included (the read of an item's pull request).
    /// A full read without `files` means GitHub didn't answer them.
    pub full: bool,
}

impl LanePr {
    /// The pull request `name` (`owner/name#n`) as its forge snapshot says.
    pub fn from_snapshot(name: &str, snap: &Value) -> LanePr {
        let list = |k: &str| {
            snap.get(k).and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
        };
        let files = list("files");
        let listed = files.as_ref().map_or(0, |f| f.len() as u64);
        let lines = snap["additions"]
            .as_u64()
            .zip(snap["deletions"].as_u64())
            .map(|(a, d)| a.saturating_add(d));
        LanePr {
            name: name.to_string(),
            head: snap["head"].as_str().unwrap_or_default().to_string(),
            files_total: snap["files_total"].as_u64().unwrap_or(listed).max(listed),
            files,
            labels: list("labels"),
            lines,
            full: snap["full"] == true,
        }
    }

    /// How many files it changes at `head`; `None`: herd has not read its files.
    pub fn changed_files(&self) -> Option<u64> {
        self.files.as_ref().map(|_| self.files_total)
    }

    /// Every file it changes, when herd read them all.
    pub fn all_files(&self) -> Option<&[String]> {
        self.files
            .as_deref()
            .filter(|f| f.len() as u64 == self.files_total)
    }

    /// The head as herd names it in a sentence: its first 7 characters.
    pub fn short_head(&self) -> &str {
        self.head.get(..7).unwrap_or(&self.head)
    }

    /// The number its labels give for the label prefix `prefix` (`risk:`, say): the highest
    /// `N` of a label that reads `prefix` then `N`. Case and white space don't count, so
    /// `Risk: 45` reads as `risk:45`. `None`: no such label, or its labels were not read.
    pub fn band(&self, prefix: &str) -> Option<u32> {
        let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let prefix = squeeze(prefix);
        if prefix.is_empty() {
            return None;
        }
        self.labels
            .as_ref()?
            .iter()
            .filter_map(|l| {
                let l = squeeze(l);
                let head = l.get(..prefix.len())?;
                head.eq_ignore_ascii_case(&prefix)
                    .then(|| l[prefix.len()..].parse::<u32>().ok())
                    .flatten()
            })
            .max()
    }

    /// Why a hard stop forces the item of this pull request Lit, or `None`. Names the first
    /// file that matches one of `globs`. When herd read only some of the files and none of
    /// them matches, it can't rule a hard stop out, and says so; the same when it read the
    /// pull request in full and GitHub gave no files. Files a brief read leaves out hit
    /// nothing: herd reads them in full for the PRs of open items.
    pub fn hard_stop(&self, globs: &[String]) -> Option<String> {
        if globs.is_empty() {
            return None;
        }
        let Some(files) = self.files.as_ref() else {
            return self.full.then(|| {
                format!(
                    "GitHub gave herd no files of {} at {}, so it can't rule out a hard stop",
                    self.name,
                    self.short_head()
                )
            });
        };
        for f in files {
            if let Some(g) = first_match(globs, f) {
                return Some(format!(
                    "{} changes {f} at {}, a hard stop ({g})",
                    self.name,
                    self.short_head()
                ));
            }
        }
        (self.all_files().is_none()).then(|| {
            format!(
                "herd read {} of the {} files {} changes at {}, so it can't rule out a hard stop",
                files.len(),
                self.files_total,
                self.name,
                self.short_head()
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_glob_without_a_slash_matches_a_name_in_any_folder() {
        for (g, p, want) in [
            ("*.tf", "main.tf", true),
            ("*.tf", "infra/prod/main.tf", true),
            ("*.tf", "main.tfvars", false),
            ("CLAUDE.md", "CLAUDE.md", true),
            ("CLAUDE.md", "crates/app/CLAUDE.md", true),
            ("CLAUDE.md", "docs/CLAUDE.md.bak", false),
            ("AGENTS.md", "agents.md", false),
            ("?.md", "a.md", true),
            ("?.md", "ab.md", false),
        ] {
            assert_eq!(glob_matches(g, p), want, "{g} {p}");
        }
    }

    #[test]
    fn a_glob_with_a_slash_matches_from_the_root() {
        for (g, p, want) in [
            (".github/**", ".github/workflows/ci.yml", true),
            (".github/**", ".github/CODEOWNERS", true),
            (".github/**", "docs/.github/x", false),
            (".github/**", ".githubx/y", false),
            ("helm/**", "helm/values.yaml", true),
            ("helm/**", "charts/helm/values.yaml", false),
            ("docs/*.md", "docs/a.md", true),
            ("docs/*.md", "docs/sub/a.md", false),
            ("docs/**/*.md", "docs/a.md", true),
            ("docs/**/*.md", "docs/sub/deep/a.md", true),
            ("**/.claude/**", "pkg/.claude/settings.json", true),
            ("**/.claude/**", ".claude/settings.json", true),
            (".claude/**", "pkg/.claude/settings.json", false),
        ] {
            assert_eq!(glob_matches(g, p), want, "{g} {p}");
        }
    }

    #[test]
    fn a_bad_glob_is_named() {
        for g in [
            "", "/abs/**", "docs/", "a//b", "a/../b", "a**", "**x/y", "a\\b",
        ] {
            assert!(glob_problem(g).is_some(), "{g:?}");
        }
        for g in ["*.tf", ".github/**", "**/x", "docs/**/*.md", "AGENTS.md"] {
            assert_eq!(glob_problem(g), None, "{g}");
        }
    }

    fn pr(files: &[&str], total: u64, labels: &[&str]) -> LanePr {
        LanePr::from_snapshot(
            "example-org/app#12",
            &json!({"head": "9f2c1ab0000000000000000000000000000000aa", "files": files,
                    "files_total": total, "labels": labels}),
        )
    }

    #[test]
    fn a_hard_stop_names_the_file_that_hit_it() {
        let stops: Vec<String> = [".github/**", "*.tf"].map(String::from).to_vec();
        let p = pr(&["src/main.rs", ".github/workflows/ci.yml"], 2, &[]);
        assert_eq!(
            p.hard_stop(&stops).as_deref(),
            Some("example-org/app#12 changes .github/workflows/ci.yml at 9f2c1ab, a hard stop (.github/**)")
        );
        assert_eq!(pr(&["src/main.rs"], 1, &[]).hard_stop(&stops), None);
        assert_eq!(p.hard_stop(&[]), None, "no hard stop, no hit");
        // Some files not read: herd can't rule a hit out.
        let some = pr(&["src/main.rs"], 240, &[]);
        assert_eq!(some.all_files(), None);
        assert!(some
            .hard_stop(&stops)
            .unwrap()
            .starts_with("herd read 1 of the 240 files example-org/app#12 changes"));
        // Files a brief read left out: nothing to hit, herd reads them in full later.
        let unread = LanePr::from_snapshot("example-org/app#12", &json!({"head": "abc"}));
        assert_eq!(unread.files, None);
        assert_eq!(unread.hard_stop(&stops), None);
    }

    /// GitHub can answer a pull request without its files. A full read like that once read
    /// as "changes no files", which ruled every hard stop out (fail open).
    #[test]
    fn a_full_read_without_files_cant_rule_out_a_hard_stop() {
        let stops: Vec<String> = [".github/**".to_string()].to_vec();
        let p = LanePr::from_snapshot(
            "example-org/app#12",
            &json!({"head": "9f2c1ab0000000000000000000000000000000aa", "full": true,
                    "labels": []}),
        );
        assert_eq!(p.files, None);
        assert_eq!(p.changed_files(), None);
        assert_eq!(
            p.hard_stop(&stops).as_deref(),
            Some("GitHub gave herd no files of example-org/app#12 at 9f2c1ab, so it can't rule out a hard stop")
        );
        assert_eq!(p.hard_stop(&[]), None, "no hard stop, nothing to rule out");
    }

    #[test]
    fn a_band_is_the_highest_number_of_its_labels() {
        let p = pr(
            &[],
            0,
            &[
                "risk:30",
                "complexity: 8",
                "Risk:45",
                "bug",
                "risk:high",
                "risk : 40",
            ],
        );
        assert_eq!(p.band("risk:"), Some(45));
        assert_eq!(p.band("complexity:"), Some(8));
        assert_eq!(pr(&[], 0, &["bug"]).band("risk:"), None);
        let unread = LanePr::from_snapshot("example-org/app#12", &json!({}));
        assert_eq!(unread.band("risk:"), None);
    }

    /// The profile names the label prefixes (`[band_labels]`); nothing but the defaults is
    /// compiled in.
    #[test]
    fn a_band_reads_the_prefix_it_is_given() {
        let p = pr(
            &[],
            0,
            &["size/L", "size/3", "Size/ 7", "risk:90", "sizes/9"],
        );
        assert_eq!(p.band("size/"), Some(7));
        assert_eq!(p.band("risk/"), None, "risk:90 has another prefix");
        assert_eq!(p.band(""), None, "an empty prefix reads nothing");
    }

    #[test]
    fn the_size_of_a_change_is_its_files_and_lines() {
        let p = LanePr::from_snapshot(
            "example-org/app#12",
            &json!({"head": "abc", "files": ["a.rs"], "files_total": 240,
                    "additions": 300, "deletions": 25}),
        );
        assert_eq!((p.changed_files(), p.lines), (Some(240), Some(325)));
        let brief = LanePr::from_snapshot("example-org/app#12", &json!({"head": "abc"}));
        assert_eq!((brief.changed_files(), brief.lines), (None, None));
    }
}

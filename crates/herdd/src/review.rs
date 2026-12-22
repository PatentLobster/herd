//! An independent review (agents.md, "An independent review"): what herd answers a reviewer
//! session, and when a `merge` verdict holds.
//!
//! - A reviewer reads without the words others wrote about the work: no reports, no milestone
//!   notes, no messages but its own, no replies typed into a worker. Its event reads are its
//!   inbox only ([`blind`], [`redact`]).
//! - A reviewer's `merge` holds only with an evidence table that has a row for every "Done
//!   when" bullet of the item's note and fails none ([`gap`]); otherwise it counts as `fix`.
//! - What a passing row's proof cites, a file (and line) or a test by name, must be in the
//!   tree at the verdict's head ([`cites`], [`check_cited`]); herd reads git at that commit,
//!   never the working tree. A command and its output can't be checked, so they aren't.

use std::path::{Path, PathBuf};
use std::time::Duration;

use herd_protocol::kinds::Evidence;
use herd_protocol::{methods, EvidenceResult, Role};
use serde_json::Value;

use crate::wire::Caller;

/// The largest note herd reads for its criteria.
const NOTE_MAX: u64 = 1 << 20;

/// What herd knows of an item's acceptance criteria when a verdict comes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Criteria {
    /// The item has no note.
    NoNote,
    /// The bullets under the note's "Done when" (none when it has no such heading).
    Read(Vec<String>),
    /// herd could not read the note: why.
    Unreadable(String),
}

/// Reads the criteria of a note at `path` (None: the item has no note).
pub(crate) async fn criteria(path: Option<String>) -> Criteria {
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return Criteria::NoNote;
    };
    let read = tokio::task::spawn_blocking(move || {
        let p = PathBuf::from(&path);
        let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len();
        if len > NOTE_MAX {
            return Err(format!("it is larger than {NOTE_MAX} bytes"));
        }
        let bytes = std::fs::read(&p).map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await;
    match read {
        Ok(Ok(text)) => Criteria::Read(crate::notes::done_when(&text)),
        Ok(Err(why)) => Criteria::Unreadable(why),
        Err(e) => Criteria::Unreadable(e.to_string()),
    }
}

/// Why a reviewer's `merge` counts as `fix`, or None when its evidence holds: a row for every
/// criterion and no row that fails. Without criteria (no note, or a note without "Done when")
/// the table still needs a row.
pub(crate) fn gap(criteria: &Criteria, rows: &[Evidence]) -> Option<String> {
    if let Criteria::Unreadable(why) = criteria {
        return Some(format!("herd could not read the item's note: {why}"));
    }
    if rows.is_empty() {
        return Some("no evidence table".into());
    }
    let mut why = Vec::new();
    if let Criteria::Read(list) = criteria {
        let missing: Vec<&str> = list
            .iter()
            .filter(|c| !rows.iter().any(|r| same(&r.criterion, c)))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            why.push(format!("no evidence for {}", quoted(&missing)));
        }
    }
    let failed: Vec<&str> = rows
        .iter()
        .filter(|r| r.result == EvidenceResult::Fail)
        .map(|r| r.criterion.as_str())
        .collect();
    if !failed.is_empty() {
        why.push(format!("the table fails {}", quoted(&failed)));
    }
    (!why.is_empty()).then(|| crate::notes::clip(&why.join("; "), 2000))
}

/// What a proof cites that herd checks at the verdict's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cite {
    /// A file, from the repository's root, and the last line the proof names, if it names one.
    File { path: String, line: Option<u32> },
    /// A test or a function, by its name.
    Name(String),
}

impl std::fmt::Display for Cite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Cite::File { path, line: None } => write!(f, "{path}"),
            Cite::File {
                path,
                line: Some(n),
            } => write!(f, "{path}:{n}"),
            Cite::Name(n) => write!(f, "`{n}`"),
        }
    }
}

/// The files and names a proof cites, in order, each once (agents.md, "Evidence for a
/// verdict"):
///
/// - a file: a word with a `/` whose last name has an extension, read from the repository's
///   root, such as `tests/cart.rs`, maybe with a line (`tests/cart.rs:40`, `:40-52`, `#L40`).
///   A word that starts with `/`, `~` or `$`, holds `..` or `://`, is a URL or a folder isn't
///   one;
/// - a name: a span in backticks that is one identifier with an `_` in it, or a path of them
///   joined by `::`, or a Go-style `TestName`, such as `total_from_api` or
///   `cart::tests::total`. herd looks for its last part.
///
/// Anything else, a command and its output above all, cites nothing.
pub(crate) fn cites(proof: &str) -> Vec<Cite> {
    let mut out: Vec<Cite> = Vec::new();
    let push = |c: Cite, out: &mut Vec<Cite>| {
        if !out.contains(&c) {
            out.push(c);
        }
    };
    for word in proof.split(|c: char| c.is_whitespace() || "`'\"()[]<>{},;|".contains(c)) {
        if let Some(c) = file_cite(word) {
            push(c, &mut out);
        }
    }
    for (i, span) in proof.split('`').enumerate() {
        if i % 2 == 1 {
            if let Some(n) = name_cite(span) {
                push(Cite::Name(n), &mut out);
            }
        }
    }
    out
}

fn file_cite(word: &str) -> Option<Cite> {
    let word = word.trim_end_matches(['.', ':', '!', '?']);
    if word.is_empty() || word.contains("://") || word.starts_with(['/', '~', '$', '-']) {
        return None;
    }
    let word = word.strip_prefix("./").unwrap_or(word);
    let (path, at) = match word.find([':', '#']) {
        Some(i) => (&word[..i], Some(&word[i..])),
        None => (word, None),
    };
    let line = match at {
        None => None,
        Some(at) => match at.strip_prefix("#L").or_else(|| at.strip_prefix(':')) {
            Some(range) => Some(last_line(range)?),
            // An anchor (`docs/a.md#evidence`) names the file.
            None if at.starts_with('#') => None,
            None => return None,
        },
    };
    if !path.contains('/') || path.chars().any(|c| c.is_control() || "*?\\".contains(c)) {
        return None;
    }
    let names: Vec<&str> = path.split('/').collect();
    if names
        .iter()
        .any(|n| n.is_empty() || *n == "." || *n == ".." || n.ends_with('.'))
    {
        return None;
    }
    let last = names.last()?;
    let (stem, ext) = last.rsplit_once('.')?;
    let ext_ok = ext.starts_with(|c: char| c.is_ascii_alphabetic())
        && ext.chars().all(|c| c.is_ascii_alphanumeric());
    if stem.is_empty() || !ext_ok {
        return None;
    }
    Some(Cite::File {
        path: path.to_string(),
        line,
    })
}

/// The last line of `40`, `40-52`, `40:7` (line and column) or `40-L52`.
fn last_line(range: &str) -> Option<u32> {
    let range = range.split(':').next()?;
    let last = match range.split_once('-') {
        Some((_, to)) => to.trim_start_matches('L'),
        None => range,
    };
    last.parse::<u32>().ok().filter(|n| *n > 0)
}

fn name_cite(span: &str) -> Option<String> {
    let span = span.trim().trim_end_matches("()");
    let ident = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let parts: Vec<&str> = span.split("::").collect();
    if span.is_empty() || !parts.iter().all(|p| ident(p)) {
        return None;
    }
    let last = parts.last()?;
    let go_test = last.len() > 4
        && last.starts_with("Test")
        && last[4..].starts_with(|c: char| c.is_ascii_uppercase());
    (parts.len() > 1 || last.contains('_') || go_test).then(|| last.to_string())
}

/// The longest herd spends checking one table.
const CHECK_TIME: Duration = Duration::from_secs(30);

/// Checks at commit `sha` what the passing rows of `rows` cite ([`cites`]), in the first of
/// `dirs` (the item's worktrees, then its repository's clone) that is the top of a checkout
/// and has that commit. Why the
/// table doesn't hold, or None: nothing cited, or everything cited is in the tree there. A
/// row that cites what isn't there, or a table herd can't check (no folder has the commit,
/// git fails or takes too long), doesn't hold.
pub(crate) async fn check_cited(
    dirs: Vec<PathBuf>,
    sha: String,
    rows: Vec<Evidence>,
) -> Option<String> {
    let cited: Vec<(String, Vec<Cite>)> = rows
        .iter()
        .filter(|r| r.result == EvidenceResult::Pass)
        .map(|r| (r.criterion.clone(), cites(&r.proof)))
        .filter(|(_, c)| !c.is_empty())
        .collect();
    if cited.is_empty() {
        return None;
    }
    let short: String = sha.chars().take(7).collect();
    let job = tokio::task::spawn_blocking(move || {
        // Only the top of a checkout or worktree: git would look for a repository above any
        // other folder, and find one herd wasn't asked about.
        let tops = dirs.iter().filter(|d| d.join(".git").exists());
        let Some((dir, commit)) = tops.into_iter().find_map(|d| {
            let out = git(
                d,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{sha}^{{commit}}"),
                ],
            )
            .ok()?;
            let commit = String::from_utf8_lossy(&out.1).trim().to_string();
            (out.0 && !commit.is_empty()).then(|| (d.clone(), commit))
        }) else {
            return Some(format!(
                "herd could not find commit {short} in the item's repository to check what \
                 the table cites"
            ));
        };
        let mut why = Vec::new();
        for (criterion, list) in &cited {
            for c in list {
                match present(&dir, &commit, c) {
                    Ok(None) => {}
                    Ok(Some(miss)) => {
                        why.push(format!("the proof of {criterion:?} cites {c}, but {miss}"))
                    }
                    Err(e) => why.push(format!("herd could not check {c} at {short}: {e}")),
                }
            }
        }
        (!why.is_empty()).then(|| why.join("; "))
    });
    match tokio::time::timeout(CHECK_TIME, job).await {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => Some(format!("herd could not check what the table cites: {e}")),
        Err(_) => Some(format!(
            "herd could not check what the table cites in {} seconds",
            CHECK_TIME.as_secs()
        )),
    }
}

/// Whether `c` is in the tree of `commit`: None when it is, else what is missing.
fn present(dir: &Path, commit: &str, c: &Cite) -> Result<Option<String>, String> {
    let short = &commit[..7.min(commit.len())];
    match c {
        Cite::File { path, line } => {
            let (ok, kind) = git(dir, &["cat-file", "-t", &format!("{commit}:{path}")])?;
            if !ok || String::from_utf8_lossy(&kind).trim() != "blob" {
                return Ok(Some(format!("{path} is not a file at {short}")));
            }
            let Some(line) = line else { return Ok(None) };
            let (ok, body) = git(dir, &["cat-file", "blob", &format!("{commit}:{path}")])?;
            if !ok {
                return Err(format!("git could not read {path}"));
            }
            let lines = body.iter().filter(|b| **b == b'\n').count()
                + usize::from(body.last().is_some_and(|b| *b != b'\n'));
            Ok((lines < *line as usize).then(|| format!("{path} has {lines} lines at {short}")))
        }
        Cite::Name(name) => {
            let (found, _) = git(
                dir,
                &["grep", "-q", "-w", "-F", "-I", "-e", name, commit, "--"],
            )?;
            if found {
                return Ok(None);
            }
            // A test named after its file (a story test, a Go package) is in the tree too.
            let (ok, list) = git(dir, &["ls-tree", "-r", "--name-only", commit])?;
            if !ok {
                return Err("git could not list the tree".into());
            }
            let named = String::from_utf8_lossy(&list).lines().any(|p| {
                let file = p.rsplit('/').next().unwrap_or(p);
                file.split('.').next() == Some(name.as_str())
            });
            Ok((!named).then(|| format!("{name} is nowhere in the tree at {short}")))
        }
    }
}

/// Variables that would point git at another repository than the folder named.
const GIT_SCRUB: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_PARAMETERS",
];

/// Runs git in `dir`: whether it exited 0, and what it printed. Err when it exits with
/// another status than 0 or 1 (1 is "not found" for `grep`), or doesn't run at all. Reads
/// only objects: no index, no working tree, so a hook or fsmonitor the folder sets never runs.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<(bool, Vec<u8>), String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    for v in GIT_SCRUB {
        cmd.env_remove(v);
    }
    let out = cmd.output().map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok((true, out.stdout)),
        Some(1) => Ok((false, out.stdout)),
        _ if args.first() == Some(&"cat-file") || args.first() == Some(&"rev-parse") => {
            Ok((false, out.stdout))
        }
        _ => Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("git failed")
            .to_string()),
    }
}

/// A row names a criterion when both read the same once backticks, asterisks, a trailing
/// `.`, `:` or `;`, case and runs of white space are left aside.
fn same(a: &str, b: &str) -> bool {
    norm(a) == norm(b)
}

fn norm(s: &str) -> String {
    let kept: String = s.chars().filter(|c| !matches!(c, '`' | '*')).collect();
    kept.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', ':', ';'])
        .to_lowercase()
}

fn quoted(list: &[&str]) -> String {
    list.iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The reviewer session a caller is, if it is one: its reads leave out others' words.
pub(crate) fn blind(caller: &Caller) -> Option<&str> {
    (caller.role() == Some(Role::Reviewer))
        .then(|| caller.session_id())
        .flatten()
}

/// Leaves out of a read's result what others wrote, for the reviewer `me`: the reports of an
/// item, the text params and typed text of commands it did not submit, the texts of board
/// rows and notices, and other sessions' blocked text.
pub(crate) fn redact(method: &str, me: &str, v: &mut Value) {
    match method {
        methods::ITEMS_GET => {
            if let Some(r) = v.get_mut("reports") {
                *r = Value::Array(Vec::new());
            }
            for c in array(v, "commands") {
                command(me, c);
            }
            for s in array(v, "sessions") {
                session(me, s);
            }
        }
        methods::CMD_GET => {
            if let Some(c) = v.get_mut("command") {
                command(me, c);
            }
        }
        methods::CMD_LIST => {
            for c in array(v, "commands") {
                command(me, c);
            }
        }
        methods::BOARD_GET => {
            if let Some(Value::Object(sections)) = v.get_mut("sections") {
                for rows in sections.values_mut() {
                    for row in rows.as_array_mut().into_iter().flatten() {
                        if row.pointer("/session/id").and_then(Value::as_str) != Some(me) {
                            if let Some(o) = row.as_object_mut() {
                                o.remove("text");
                            }
                        }
                    }
                }
            }
        }
        methods::SESSIONS_LIST => {
            for s in array(v, "sessions") {
                session(me, s);
            }
        }
        _ => {}
    }
}

fn array<'a>(v: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    v.get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

/// Another session than `me`, without the question it is blocked on.
fn session(me: &str, s: &mut Value) {
    if s.get("id").and_then(Value::as_str) != Some(me) {
        if let Some(o) = s.as_object_mut() {
            o.remove("blocked_text");
        }
    }
}

/// A command `me` did not submit, without the words in it: `text`, `body` and `note` of its
/// params, and the text herd typed or would type.
fn command(me: &str, c: &mut Value) {
    let mine = c.pointer("/actor/kind").and_then(Value::as_str) == Some("session")
        && c.pointer("/actor/id").and_then(Value::as_str) == Some(me);
    if mine {
        return;
    }
    if let Some(Value::Object(p)) = c.get_mut("params") {
        for k in ["text", "body", "note"] {
            p.remove(k);
        }
    }
    if let Some(o) = c.as_object_mut() {
        o.remove("rendered");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOTE: &str = "---\nid: x3\n---\n\n# X3\n\n## Scope\n- not a criterion\n\n## Done when\n\
        - Tests: the reviewer prompt excludes the report; a verdict without evidence is\n  \
        downgraded.\n- Docs in `docs/guide/agents.md`.\n\n```\n- in a code block\n```\n\
        1. [x] `scripts/check.sh --quick` passes.\n\nSources: elsewhere.\n\n## Read first\n- no\n";

    fn row(c: &str, r: EvidenceResult) -> Evidence {
        Evidence {
            criterion: c.into(),
            proof: "a test".into(),
            result: r,
        }
    }

    #[test]
    fn the_criteria_are_the_bullets_under_done_when() {
        assert_eq!(
            crate::notes::done_when(NOTE),
            [
                "Tests: the reviewer prompt excludes the report; a verdict without evidence is downgraded.",
                "Docs in `docs/guide/agents.md`.",
                "`scripts/check.sh --quick` passes.",
            ]
        );
        assert!(crate::notes::done_when("## Done when:\n\n#tag\n").is_empty());
        assert_eq!(crate::notes::done_when("### done when:\n* one\n"), ["one"]);
        assert!(crate::notes::done_when("- a\n## Scope\n- b\n").is_empty());
    }

    #[test]
    fn a_merge_holds_with_a_passing_row_for_every_criterion() {
        let c = Criteria::Read(crate::notes::done_when(NOTE));
        let all = [
            row("Tests: the reviewer prompt excludes the report; a verdict without evidence is downgraded", EvidenceResult::Pass),
            // Backticks, case and the full stop don't matter.
            row("docs in docs/guide/agents.md", EvidenceResult::Pass),
            row("`scripts/check.sh   --quick` passes.", EvidenceResult::Pass),
        ];
        assert_eq!(gap(&c, &all), None);
        assert_eq!(
            gap(&c, &all[1..]),
            Some("no evidence for \"Tests: the reviewer prompt excludes the report; a verdict without evidence is downgraded.\"".into())
        );
        let mut failing = all.to_vec();
        failing[1].result = EvidenceResult::Fail;
        assert_eq!(
            gap(&c, &failing),
            Some("the table fails \"docs in docs/guide/agents.md\"".into())
        );
        assert_eq!(gap(&c, &[]), Some("no evidence table".into()));
        // Without criteria the table still needs a row.
        assert_eq!(
            gap(&Criteria::NoNote, &[]),
            Some("no evidence table".into())
        );
        assert_eq!(gap(&Criteria::NoNote, &all[..1]), None);
        assert!(gap(&Criteria::Unreadable("gone".into()), &all)
            .unwrap()
            .contains("could not read the item's note: gone"));
    }

    /// A proof cites a file by a path with a folder and an extension, and a test by a name
    /// in backticks. A command and its output, a URL, a PR and words like "pass/fail" cite
    /// nothing, or herd would count a true table as `fix`.
    #[test]
    fn a_proof_cites_files_and_names_not_commands() {
        let file = |p: &str, l: Option<u32>| Cite::File {
            path: p.into(),
            line: l,
        };
        for (proof, want) in [
            (
                "tests/cart.rs:40 `total_from_api`",
                vec![
                    file("tests/cart.rs", Some(40)),
                    Cite::Name("total_from_api".into()),
                ],
            ),
            ("`make test`: 112 passed", vec![]),
            (
                "`scripts/check.sh --quick` passes: All checks passed.",
                vec![file("scripts/check.sh", None)],
            ),
            (
                "see (src/a.rs#L10-L20), ./docs/guide/agents.md#evidence and src/b.rs:3:7.",
                vec![
                    file("src/a.rs", Some(20)),
                    file("docs/guide/agents.md", None),
                    file("src/b.rs", Some(3)),
                ],
            ),
            (
                "pass/fail and/or example-org/app#12 https://example.org/x.rs /abs/x.rs ~/x/y.rs \
                 ../x/y.rs a/../b.rs e.g./i.e. v1.2/v1.3 docs/ src/a.rs:x",
                vec![],
            ),
            (
                "`cart::tests::total` `TestCartTotal` `herd` `Testing` `a b_c` `x()`",
                vec![
                    Cite::Name("total".into()),
                    Cite::Name("TestCartTotal".into()),
                ],
            ),
            (
                "tests/cart.rs:40 and tests/cart.rs:40 again",
                vec![file("tests/cart.rs", Some(40))],
            ),
        ] {
            assert_eq!(cites(proof), want, "{proof}");
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=example",
                "-c",
                "user.email=example@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn pass(criterion: &str, proof: &str) -> Evidence {
        Evidence {
            criterion: criterion.into(),
            proof: proof.into(),
            result: EvidenceResult::Pass,
        }
    }

    /// herd reads what a table cites at the commit the verdict names, from git: a file the
    /// worker only has in its working tree, a line past the end of a file, or a test that
    /// isn't in the tree makes the table fail. Without the check a reviewer could cite
    /// anything.
    #[tokio::test]
    async fn what_a_table_cites_must_be_in_the_tree_at_its_head() {
        let tmp = herd_testkit::test_dir();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        git_in(&repo, &["init", "-q"]);
        let body: String = (1..=50)
            .map(|i| match i {
                12 => "fn total_from_api() {}\n".to_string(),
                _ => format!("// line {i}\n"),
            })
            .collect();
        std::fs::write(repo.join("tests/cart.rs"), body).unwrap();
        std::fs::write(repo.join("tests/a21_story.rs"), "// a story\n").unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "--no-verify", "-m", "one"]);
        let head = git_in(&repo, &["rev-parse", "HEAD"]);
        // Only in the working tree, and only in a later commit: neither is at `head`.
        std::fs::write(repo.join("tests/later.rs"), "fn only_later() {}\n").unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "--no-verify", "-m", "two"]);
        std::fs::write(repo.join("tests/loose.rs"), "fn only_loose() {}\n").unwrap();
        let short = &head[..7];
        let check = |rows: Vec<Evidence>, dirs: Vec<PathBuf>| {
            let head = head.clone();
            async move { check_cited(dirs, head, rows).await }
        };
        let here = || vec![tmp.path().join("gone"), repo.clone()];
        // Everything cited is there; a command cites nothing.
        let good = vec![
            pass(
                "The total comes from the API.",
                "tests/cart.rs:12 `total_from_api`",
            ),
            pass("The story runs.", "`a21_story` passes"),
            pass("`make test` passes.", "`make test`: 112 passed"),
        ];
        assert_eq!(check(good.clone(), here()).await, None);
        for (proof, why) in [
            (
                "tests/cart.rs:60",
                format!("tests/cart.rs has 50 lines at {short}"),
            ),
            (
                "tests/later.rs",
                format!("tests/later.rs is not a file at {short}"),
            ),
            (
                "tests/loose.rs:1",
                format!("tests/loose.rs is not a file at {short}"),
            ),
            ("tests", String::new()),
            (
                "`only_loose`",
                format!("only_loose is nowhere in the tree at {short}"),
            ),
        ] {
            let got = check(vec![pass("It works.", proof)], here()).await;
            match why.is_empty() {
                true => assert_eq!(got, None, "{proof}"),
                false => assert_eq!(
                    got.as_deref(),
                    Some(
                        format!(
                            "the proof of \"It works.\" cites {}, but {why}",
                            cites(proof)[0]
                        )
                        .as_str()
                    ),
                    "{proof}"
                ),
            }
        }
        // A failing row is not checked: it fails the table already.
        let mut fail = pass("It works.", "tests/nowhere.rs");
        fail.result = EvidenceResult::Fail;
        assert_eq!(check(vec![fail], here()).await, None);
        // No folder has the commit: herd can't check, so the table doesn't hold.
        assert_eq!(
            check(good.clone(), vec![tmp.path().join("gone")]).await,
            Some(format!(
                "herd could not find commit {short} in the item's repository to check what \
                 the table cites"
            ))
        );
        // Nothing to check needs no repository.
        assert_eq!(check(vec![good[2].clone()], vec![]).await, None);
    }

    #[test]
    fn a_reviewer_reads_no_words_of_others() {
        let mut v = json!({
            "item": {"id": "demo/3b"},
            "reports": [{"id": 1, "body": "all done, trust me"}],
            "commands": [
                {"kind": "item.milestone", "actor": {"kind": "session", "id": "s_w"},
                 "params": {"milestone": "ready", "text": "tests pass"}},
                {"kind": "pane.reply", "actor": {"kind": "owner", "id": ""},
                 "params": {"session": "s_w", "text": "use the cache"}, "rendered": "use the cache"},
                {"kind": "item.verdict", "actor": {"kind": "session", "id": "s_r"},
                 "params": {"verdict": "fix", "note": "mine"}},
            ],
            "sessions": [{"id": "s_w", "blocked_text": "may I skip the test?"},
                         {"id": "s_r", "blocked_text": "which head?"}]
        });
        redact(methods::ITEMS_GET, "s_r", &mut v);
        assert_eq!(v["reports"], json!([]));
        assert_eq!(v["commands"][0]["params"], json!({"milestone": "ready"}));
        assert_eq!(v["commands"][1]["params"], json!({"session": "s_w"}));
        assert!(v["commands"][1].get("rendered").is_none());
        assert_eq!(v["commands"][2]["params"]["note"], "mine");
        assert!(v["sessions"][0].get("blocked_text").is_none());
        assert_eq!(v["sessions"][1]["blocked_text"], "which head?");
        let mut b = json!({"sections": {"needs_you": [
            {"text": "ready: tests pass", "session": {"id": "s_w"}},
            {"text": "my question", "session": {"id": "s_r"}}]}});
        redact(methods::BOARD_GET, "s_r", &mut b);
        assert!(b["sections"]["needs_you"][0].get("text").is_none());
        assert_eq!(b["sections"]["needs_you"][1]["text"], "my question");
    }
}

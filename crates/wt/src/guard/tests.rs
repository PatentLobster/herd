//! The guard corpus: a table of shell commands with the folder they run in and the expected
//! decision. The repository world is an in-memory fake, so nothing here touches a real
//! repository. Rows marked "v1:" are cases the Python guard decides differently.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::config::{Config, Env};
use crate::git::fsprobe::{Found, Kind, RepoProbe};
use crate::guard::input::CommandInput;
use crate::guard::rules::{evaluate, Evaluation, DENY_ADD, DENY_SWITCH};
use crate::guard::{prefilter, render, Dialect, Verdict};
use crate::paths;

// A root that exists on no machine, so nothing resolves through a real folder.
const HOME: &str = "/vroot/home/user";
const APP: &str = "/vroot/home/user/src/app";
const LIB: &str = "/vroot/home/user/src/lib";
const WT: &str = "/vroot/home/user/src/worktrees/app/feature-x";
const OUT: &str = "/vroot/tmp/scratch";
const DEEP: &str = "/vroot/home/user/src/group/inner";
const TMP: &str = "/vroot/tmp";

struct FakeRepo {
    top: PathBuf,
    kind: Kind,
    git_dir: PathBuf,
    common: PathBuf,
    refs: Vec<&'static str>,
    remote_head: Option<&'static str>,
}

struct Fake {
    paths: HashSet<PathBuf>,
    repos: Vec<FakeRepo>,
}

fn main_repo(top: &str, refs: &[&'static str], remote_head: Option<&'static str>) -> FakeRepo {
    FakeRepo {
        top: PathBuf::from(top),
        kind: Kind::Main,
        git_dir: PathBuf::from(format!("{top}/.git")),
        common: PathBuf::from(format!("{top}/.git")),
        refs: refs.to_vec(),
        remote_head,
    }
}

fn world() -> Fake {
    let app_refs = [
        "refs/heads/main",
        "refs/heads/feature/x",
        "refs/heads/docs",
        "refs/heads/release/1.0",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        "refs/remotes/origin/feature/x",
        "refs/remotes/origin/only-remote",
        "refs/remotes/origin/release/1.0",
        "refs/tags/v1.0",
    ];
    let mut repos = vec![
        main_repo(APP, &app_refs, Some("main")),
        main_repo(LIB, &["refs/heads/master", "refs/heads/topic"], None),
        main_repo(OUT, &["refs/heads/main", "refs/heads/feature/x"], None),
        main_repo(DEEP, &["refs/heads/main", "refs/heads/feature/x"], None),
    ];
    repos.push(FakeRepo {
        top: PathBuf::from(WT),
        kind: Kind::Linked,
        git_dir: PathBuf::from(format!("{APP}/.git/worktrees/feature-x")),
        common: PathBuf::from(format!("{APP}/.git")),
        refs: app_refs.to_vec(),
        remote_head: Some("main"),
    });
    let mut paths: HashSet<PathBuf> = HashSet::new();
    for p in [
        HOME,
        APP,
        LIB,
        WT,
        OUT,
        DEEP,
        TMP,
        "/vroot/home/user/src",
        "/vroot/home/user/src/worktrees",
        "/vroot/home/user/src/worktrees/app",
        "/vroot/home/user/src/app/src",
        "/vroot/home/user/src/app/docs",
        "/vroot/home/user/src/app/README.md",
        "/vroot/home/user/src/app/dir with space",
    ] {
        paths.insert(PathBuf::from(p));
    }
    Fake { paths, repos }
}

impl Fake {
    fn found(r: &FakeRepo) -> Found {
        Found {
            top: Some(r.top.clone()),
            git_dir: r.git_dir.clone(),
            common_dir: r.common.clone(),
            kind: r.kind,
        }
    }

    fn by_common(&self, f: &Found) -> Option<&FakeRepo> {
        self.repos.iter().find(|r| r.common == f.common_dir)
    }
}

impl RepoProbe for Fake {
    fn exists(&self, p: &Path) -> bool {
        self.paths.contains(&paths::lexical(p))
    }

    fn canon(&self, p: &Path) -> PathBuf {
        paths::lexical(p)
    }

    fn discover(&self, dir: &Path) -> Option<Found> {
        let d = paths::lexical(dir);
        self.repos
            .iter()
            .filter(|r| d.starts_with(&r.top))
            .max_by_key(|r| r.top.components().count())
            .map(Fake::found)
    }

    fn describe_git_dir(&self, git_dir: &Path) -> Option<Found> {
        let g = paths::lexical(git_dir);
        self.repos.iter().find(|r| r.git_dir == g).map(Fake::found)
    }

    fn ref_exists(&self, f: &Found, full: &str) -> bool {
        self.by_common(f)
            .map(|r| r.refs.contains(&full))
            .unwrap_or(false)
    }

    fn remote_names(&self, f: &Found) -> Vec<String> {
        let has_origin = self
            .by_common(f)
            .map(|r| r.refs.iter().any(|x| x.starts_with("refs/remotes/origin/")))
            .unwrap_or(false);
        if has_origin {
            vec!["origin".to_string()]
        } else {
            Vec::new()
        }
    }

    fn remote_head(&self, f: &Found, remote: &str) -> Option<String> {
        if remote != "origin" {
            return None;
        }
        self.by_common(f)
            .and_then(|r| r.remote_head)
            .map(String::from)
    }

    fn pseudo_ref(&self, _f: &Found, name: &str) -> bool {
        name == "ORIG_HEAD"
    }
}

/// A config over the fake world. `extra` is appended TOML (written to a temporary file).
fn config(extra: &str) -> Config {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    m.insert("HOME".into(), HOME.into());
    m.insert("WT_STATE".into(), format!("{HOME}/.local/state/wt"));
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("config.toml");
    let text =
        format!("[roots]\nrepos = \"{HOME}/src\"\nworktrees = \"{HOME}/src/worktrees\"\n{extra}");
    std::fs::write(&file, text).unwrap();
    m.insert("WT_CONFIG".into(), file.display().to_string());
    Config::load(&Env::Map(m)).unwrap()
}

fn eval_with(cfg: &Config, cwd: Option<&str>, cmd: &str) -> Evaluation {
    evaluate(
        cfg,
        &world(),
        &CommandInput::Script(cmd.to_string()),
        cwd.map(Path::new),
    )
}

fn rule_of(e: &Evaluation) -> &'static str {
    e.deny.as_ref().map(|d| d.rule).unwrap_or("allow")
}

/// Run a table: (folder, command, expected rule or "allow").
fn table(cfg: &Config, rows: &[(Option<&str>, &str, &str)]) {
    let mut wrong = Vec::new();
    for (cwd, cmd, want) in rows {
        let got = rule_of(&eval_with(cfg, *cwd, cmd));
        if got != *want {
            wrong.push(format!("  in {cwd:?}: {cmd:?}\n    want {want}, got {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} rows wrong:\n{}",
        wrong.len(),
        rows.len(),
        wrong.join("\n")
    );
}

const SW: &str = "parent_switch";
const ADD: &str = "worktree_add";
const MOVE: &str = "worktree_move";
const GH: &str = "gh_pr_checkout";
const OK: &str = "allow";

#[test]
fn g22_g23_switching_a_parent_is_denied() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "git switch feature/x", SW),
            (a, "git checkout feature/x", SW),
            (a, "git checkout -b new", SW),
            (a, "git checkout -B main origin/main", SW),
            (a, "git switch -c new", SW),
            (a, "git switch -C new", SW),
            (a, "git switch --create new", SW),
            (a, "git switch --force-create new", SW),
            (a, "git switch --detach", SW),
            (a, "git switch --detach main", SW),
            (a, "git checkout --detach", SW),
            (a, "git checkout --orphan fresh", SW),
            (a, "git checkout -", SW),
            (a, "git switch -", SW),
            (a, "git checkout v1.0", SW),
            (a, "git checkout origin/feature/x", SW),
            (a, "git checkout only-remote", SW),
            (a, "git switch only-remote", SW),
            (a, "git checkout HEAD~1", SW),
            (a, "git checkout main~2", SW),
            (a, "git checkout feature/x^", SW),
            (a, "git checkout @{-1}", SW),
            (a, "git checkout 0123abc", SW),
            (
                a,
                "git checkout 0123456789abcdef0123456789abcdef01234567",
                SW,
            ),
            (a, "git checkout ORIG_HEAD", SW),
            (a, "git checkout refs/heads/feature/x", SW),
            (a, "git checkout heads/feature/x", SW),
            (a, "git checkout origin", SW),
            (a, "git checkout -f feature/x", SW),
            (a, "git checkout -q feature/x", SW),
            (a, "git checkout --force feature/x", SW),
            (a, "git switch --discard-changes feature/x", SW),
            (a, "git switch -f feature/x", SW),
            (a, "git checkout --conflict=diff3 feature/x", SW),
            (a, "git checkout --conflict diff3 feature/x", SW),
            (a, "git switch -- feature/x", SW),
            // from a subfolder of the parent
            (
                Some("/vroot/home/user/src/app/src"),
                "git switch feature/x",
                SW,
            ),
        ],
    );
}

/// Commands the Python guard lets through and this one denies. Each row was checked by reading
/// `guard_check` in bin/wt (lines 773 to 845); v1 itself was not run.
#[test]
fn v1_allows_these_and_this_guard_denies() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            // v1: `--` anywhere means "file checkout" (wt:824). This one switches the branch.
            (a, "git checkout feature/x --", SW),
            // v1: compares whole option words (wt:828), so a cluster of short options hides -b.
            (a, "git checkout -qb new", SW),
            (a, "git checkout -fB new", SW),
            (a, "git switch -qc new", SW),
            // v1: git accepts unique prefixes of long options; v1 knows the full spelling only.
            (a, "git switch --det", SW),
            (a, "git switch --cr new", SW),
            (a, "git checkout --orph fresh", SW),
            // v1: -d is not in its list, and `main` is the default branch, so it allows a detach.
            (a, "git switch -d main", SW),
            // v1: only a first word whose file name is git is looked at (wt:795).
            (a, "env git switch feature/x", SW),
            (a, "env -i PATH=/usr/bin git switch feature/x", SW),
            (a, "env FOO=1 git switch feature/x", SW),
            (a, "command git switch feature/x", SW),
            (a, "builtin command git switch feature/x", SW),
            (a, "exec git switch feature/x", SW),
            (a, "sudo git switch feature/x", SW),
            (a, "sudo -u someone -E git switch feature/x", SW),
            (a, "nohup git switch feature/x", SW),
            (a, "time git switch feature/x", SW),
            (a, "time -p git switch feature/x", SW),
            (a, "timeout 10 git switch feature/x", SW),
            (a, "timeout -k 5 10s git switch feature/x", SW),
            (a, "nice -n 5 git switch feature/x", SW),
            (a, "xargs git switch --detach", SW),
            (a, "bash -c \"git switch feature/x\"", SW),
            (a, "sh -c 'git checkout feature/x'", SW),
            (a, "zsh -c 'git checkout -b new'", SW),
            (a, "bash -euo pipefail -c 'git switch feature/x'", SW),
            (a, "/bin/bash -c 'git switch feature/x'", SW),
            (a, "bash -c \"bash -c 'git switch feature/x'\"", SW),
            (a, "bash -c \"bash -c \\\"bash -c 'git switch feature/x'\\\"\"", SW),
            // v1 splits this at && inside the quotes; the ref then carries a stray quote
            (a, "bash -lc 'cd . && git switch feature/x'", SW),
            (a, "eval \"git switch feature/x\"", SW),
            (a, "eval git switch feature/x", SW),
            (a, "(git switch feature/x)", SW),
            (a, "echo $(git switch feature/x)", SW),
            (a, "echo \"now on $(git switch feature/x && git branch --show-current)\"", SW),
            (a, "echo `git switch feature/x`", SW),
            (a, "X=$(git checkout feature/x)", SW),
            (a, "diff <(git switch feature/x) /dev/null", SW),
            // v1 does not split on a single & (wt:765)
            (a, "true & git switch feature/x", SW),
            (a, "sleep 1 & git switch feature/x", SW),
            // v1's first test looks for the bare word in the raw text (wt:775)
            (a, "g\"i\"t sw'itc'h feature/x", SW),
            // v1: --git-dir and --work-tree are skipped, not honoured (wt:802)
            (Some(TMP), "git --git-dir=/vroot/home/user/src/app/.git --work-tree=/vroot/home/user/src/app checkout feature/x", SW),
            (Some(TMP), "git --git-dir /vroot/home/user/src/app/.git checkout feature/x", SW),
            (Some(TMP), "GIT_DIR=/vroot/home/user/src/app/.git git checkout feature/x", SW),
            (Some(TMP), "GIT_DIR=/vroot/home/user/src/app/.git GIT_WORK_TREE=/vroot/home/user/src/app git switch feature/x", SW),
            (Some(TMP), "env GIT_DIR=/vroot/home/user/src/app/.git git switch feature/x", SW),
            (Some(TMP), "env -C /vroot/home/user/src/app git switch feature/x", SW),
            // v1: `pushd` is not followed (wt:787)
            (Some(TMP), "pushd /vroot/home/user/src/app && git switch feature/x", SW),
            // v1: variables are not expanded, so the folder does not exist for it
            (Some(TMP), "cd $HOME/src/app && git checkout feature/x", SW),
            (Some(TMP), "cd \"$HOME/src/app\"; git checkout feature/x", SW),
            (Some(TMP), "cd ${HOME}/src/app && git checkout feature/x", SW),
            (a, "cd $PWD && git switch feature/x", SW),
            (a, "git -C \"$PWD\" switch feature/x", SW),
            // v1 knows `gh pr checkout` only (wt:790); `co` is gh's built-in alias for it
            (a, "gh co 12", GH),
            // v1: takes --orphan to have a value (wt:811), so the destination is skipped
            (a, "git worktree add --orphan ../x", ADD),
        ],
    );
}

/// Other spellings. v1 reaches the same answer for these.
#[test]
fn wrappers_and_spellings_with_the_same_answer_as_v1() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "git checkout --detac feature/x", SW),
            (a, "git checkout -t origin/only-remote", SW),
            (a, "( cd . ; git switch feature/x )", SW),
            (a, "git switch feature/x &", SW),
            (a, "\\git switch feature/x", SW),
            (a, "\"git\" switch feature/x", SW),
            (a, "git \"switch\" 'feature/x'", SW),
            (a, "/usr/bin/git switch feature/x", SW),
            (a, "/opt/tools/bin/git checkout feature/x", SW),
            (a, "git worktree add --orphan -b new ../x", ADD),
        ],
    );
}

#[test]
fn compound_commands_and_folders() {
    let a = Some(APP);
    let t = Some(TMP);
    table(
        &config(""),
        &[
            (a, "git fetch && git switch feature/x", SW),
            (a, "git fetch; git switch feature/x", SW),
            (a, "git fetch || git switch feature/x", SW),
            (a, "git status | cat; git switch feature/x", SW),
            (a, "git fetch\ngit switch feature/x", SW),
            (a, "# first a comment\ngit switch feature/x # trailing", SW),
            (a, "git \\\n  switch \\\n  feature/x", SW),
            (a, "git switch feature/x 2>&1 | tail -1", SW),
            (a, "git switch feature/x > /dev/null 2>&1", SW),
            (a, "GIT_TRACE=1 git switch feature/x", SW),
            (a, "FOO=1 BAR='2 3' git switch feature/x", SW),
            (a, "git -c core.pager=cat switch feature/x", SW),
            (a, "git --no-pager switch feature/x", SW),
            (a, "git -C . switch feature/x", SW),
            (a, "git -C src switch feature/x", SW),
            (a, "git -C src -C .. switch feature/x", SW),
            (a, "if true; then git switch feature/x; fi", SW),
            (a, "if git switch feature/x; then echo ok; fi", SW),
            (a, "for b in a; do git switch feature/x; done", SW),
            (a, "while true; do git switch feature/x; break; done", SW),
            (a, "{ git switch feature/x; }", SW),
            (a, "! git switch feature/x", SW),
            (a, "true && { cd src; git switch feature/x; }", SW),
            (a, "case x in x) git switch feature/x ;; esac", SW),
            (a, "cat <<EOF\nsome text\nEOF\ngit switch feature/x", SW),
            (a, "cat <<EOF && git switch feature/x\nbody\nEOF", SW),
            // the folder follows cd, pushd, -C
            (t, "cd /vroot/home/user/src/app && git switch feature/x", SW),
            (t, "cd /vroot/home/user/src/app; git switch feature/x", SW),
            (t, "cd /vroot/home/user/src && cd app && git switch feature/x", SW),
            (t, "cd ~/src/app && git switch feature/x", SW),
            (t, "cd /vroot/home/user/src/app/src/.. && git switch feature/x", SW),
            (t, "cd '/vroot/home/user/src/app' && git switch feature/x", SW),
            (t, "cd -P /vroot/home/user/src/app && git switch feature/x", SW),
            (t, "git -C /vroot/home/user/src/app switch feature/x", SW),
            (t, "git -C /vroot/home/user/src -C app switch feature/x", SW),
            (t, "git -C ~/src/app switch feature/x", SW),
            (t, "(cd /vroot/home/user/src/app && git switch feature/x)", SW),
            (t, "bash -c 'cd /vroot/home/user/src/app && git switch feature/x'", SW),
            (t, "cd /vroot/home/user/src/app || exit 1; git switch feature/x", SW),
            (t, "cd /vroot/home/user/src/app && gh pr checkout 3", GH),
            (Some(WT), "cd ../../../app && git switch feature/x", SW),
            // no folder in the payload, but an absolute one in the command
            (None, "cd /vroot/home/user/src/app && git switch feature/x", SW),
            (None, "git -C /vroot/home/user/src/app switch feature/x", SW),
            // `cd` alone goes home; the parent is below it
            (t, "cd && cd src/app && git switch feature/x", SW),
            // leaving the parent: allowed
            (a, "cd /vroot/tmp && git switch feature/x", OK),
            (a, "cd ../worktrees/app/feature-x && git switch feature/x", OK),
            (a, "git -C ../worktrees/app/feature-x switch feature/x", OK),
            (a, "pushd /vroot/tmp; git switch feature/x", OK),
            (a, "cd /vroot/tmp || exit 1; git switch feature/x", OK),
            // a cd that does not carry over
            (Some(OUT), "(cd /vroot/home/user/src/app); git switch feature/x", OK),
            (Some(OUT), "cd /vroot/home/user/src/app | git switch feature/x", OK),
            (Some(OUT), "cd /vroot/home/user/src/app & git switch feature/x", OK),
            (Some(OUT), "cd /vroot/home/user/src/app || git switch feature/x", OK),
            (Some(OUT), "pushd /vroot/home/user/src/app; popd; git switch feature/x", OK),
            (Some(OUT), "bash -c 'cd /vroot/home/user/src/app'; git switch feature/x", OK),
            (Some(OUT), "echo $(cd /vroot/home/user/src/app); git switch feature/x", OK),
            // ... and one that does
            (Some(OUT), "pushd /vroot/tmp; pushd /vroot/home/user/src/app; popd; popd; cd /vroot/home/user/src/app; git switch feature/x", SW),
            (Some(OUT), "{ cd /vroot/home/user/src/app; }; git switch feature/x", SW),
        ],
    );
}

#[test]
fn g24_file_checkouts_and_harmless_commands_are_allowed() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "git status", OK),
            (a, "git checkout", OK),
            (a, "git checkout main", OK),
            (a, "git switch main", OK),
            (a, "git checkout origin/main", OK),
            (a, "git checkout -- README.md", OK),
            (a, "git checkout -- .", OK),
            (a, "git checkout .", OK),
            (a, "git checkout README.md", OK),
            (a, "git checkout src", OK),
            (a, "git checkout 'dir with space'", OK),
            (a, "git checkout HEAD -- README.md", OK),
            (a, "git checkout feature/x -- README.md", OK),
            (a, "git checkout feature/x -- missing.txt", OK),
            (a, "git checkout -p", OK),
            (a, "git checkout -p feature/x", OK),
            (a, "git checkout --patch feature/x -- src", OK),
            (a, "git checkout --ours README.md", OK),
            (a, "git checkout --theirs -- README.md", OK),
            (
                a,
                "git checkout --pathspec-from-file=list.txt feature/x",
                OK,
            ),
            (a, "git checkout not-a-ref-or-file", OK),
            (a, "git switch not-a-branch", OK),
            (a, "git checkout feature/x:README.md", OK),
            // a folder and a branch share the name `docs`: git treats it as ambiguous
            (a, "git checkout docs", OK),
            // other git commands that contain the words
            (a, "git worktree list", OK),
            (a, "git worktree prune", OK),
            (a, "git worktree remove ../worktrees/app/feature-x", OK),
            (a, "git worktree lock ../worktrees/app/feature-x", OK),
            (a, "git branch -d switch-thing", OK),
            (a, "git log --oneline -5 -- checkout.rs", OK),
            (a, "git help checkout", OK),
            (a, "git --help switch", OK),
            (a, "git --version checkout", OK),
            (a, "git stash && git stash pop", OK),
            (a, "gh pr view 12", OK),
            (a, "gh pr list --search checkout", OK),
            (a, "gh pr checks 12", OK),
            (a, "gh pr create --title 'switch things'", OK),
            (a, "gh repo clone example-org/example-repo", OK),
            (a, "command -v git switch", OK),
            (a, "which git checkout", OK),
            (a, "man git-switch", OK),
            (a, "npm run switch", OK),
        ],
    );
}

/// Commands the Python guard denies and this one allows. Each row was checked by reading
/// `guard_check` in bin/wt; v1 itself was not run.
#[test]
fn v1_denies_these_and_this_guard_allows() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            // v1 splits on separators before it looks at quotes
            (a, "echo \"x; git switch feature/x y\"", OK),
            (a, "echo \"a | git checkout -b new\"", OK),
            (a, "git commit -m \"wip; git switch feature/x later\"", OK),
            (a, "git commit -m 'notes\ngit switch feature/x\nmore'", OK),
            // v1 reads here-document bodies as commands
            (a, "cat <<EOF\ngit switch feature/x\nEOF", OK),
            (
                a,
                "cat > notes.md <<'EOF'\nRun:\ngit checkout -b new\nEOF",
                OK,
            ),
            (
                a,
                "cat <<-EOF\n\tgit switch feature/x\n\tEOF\necho done",
                OK,
            ),
            // With two or more arguments git never switches the branch
            (a, "git checkout feature/x README.md", OK),
            (a, "git checkout feature/x missing.txt", OK),
            (a, "git checkout feature/x src README.md", OK),
            (a, "git checkout HEAD~1 README.md", OK),
            // these stay on the current branch
            (a, "git checkout HEAD", OK),
            (a, "git checkout @", OK),
        ],
    );
}

#[test]
fn g29_g36_quoted_text_and_here_documents_are_not_commands() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            // v1 lets these through as well, but only because the ref ends up with a stray quote
            (a, "echo \"x; git switch feature/x\"", OK),
            (a, "echo 'a && git checkout feature/x'", OK),
            (a, "grep -rn \"git checkout feature/x\" .", OK),
            (a, "printf '%s\\n' 'git switch feature/x'", OK),
            (a, "echo git switch feature/x", OK),
            (
                a,
                "python3 - <<'PY'\nimport os\nos.system('git switch feature/x')\nPY",
                OK,
            ),
            // comments
            (a, "# git switch feature/x", OK),
            (a, "ls # git switch feature/x", OK),
            // a string that is not run by a shell here
            (a, "bash script-that-does-a-checkout.sh", OK),
            (a, "bash -c \"echo 'git switch feature/x'\"", OK),
            (a, "ssh host 'git switch feature/x'", OK),
            (a, "docker run img git switch feature/x", OK),
        ],
    );
}

#[test]
fn variables_set_in_the_same_command_are_followed() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            // v1 and the first cut of this guard allowed all of these
            (a, "BR=feature/x; git switch $BR", SW),
            (a, "BR=feature/x && git switch \"$BR\"", SW),
            (a, "BR=feature/x\ngit checkout ${BR}", SW),
            (a, "export BR=feature/x; git switch $BR", SW),
            (a, "local b=feature/x; git checkout \"$b\"", SW),
            (a, "B=x; git switch -c fix/$B", SW),
            (a, "PREFIX=feature; git switch $PREFIX/x", SW),
            (
                a,
                "R=/vroot/home/user/src/app; cd /vroot/tmp && git -C $R switch feature/x",
                SW,
            ),
            (
                a,
                "D=/vroot/tmp/scratch-wt; git worktree add $D -b new",
                ADD,
            ),
            (
                Some(TMP),
                "D=/vroot/home/user/src/app; cd $D && git switch feature/x",
                SW,
            ),
            (a, "N=12; gh pr checkout $N", GH),
            // inside a nested shell the variable is set there
            (a, "bash -c 'B=feature/x; git switch $B'", SW),
            // the value is what decides: the default branch stays allowed
            (a, "BR=main; git switch $BR", OK),
            (a, "BR=no-such-branch; git switch $BR", OK),
            (
                a,
                "D=/vroot/home/user/src/worktrees/app/new; git worktree add $D -b new",
                OK,
            ),
            // a prefix assignment is for that command's environment; the word was expanded
            // before it
            (a, "BR=feature/x git switch $BR", OK),
            // not known here: substitutions, the environment, input, loops
            (a, "BR=$(cat branch.txt); git switch $BR", OK),
            (a, "BR=`cat branch.txt`; git switch $BR", OK),
            (a, "BR=${1:-feature/x}; git switch $BR", OK),
            (a, "BR=$OTHER; git switch $BR", OK),
            (a, "BR=feature/x; read BR; git switch $BR", OK),
            (a, "BR=feature/x; unset BR; git switch $BR", OK),
            (a, "BR=feature/x; BR+=-2; git switch $BR", OK),
            (
                a,
                "BR=feature/x; for BR in a b; do git switch $BR; done",
                OK,
            ),
            (
                a,
                "BR=feature/x; printf -v BR '%s' other; git switch $BR",
                OK,
            ),
            // two different values (the branches of an `if`): not followed
            (
                a,
                "if true; then BR=feature/x; else BR=docs; fi; git switch $BR",
                OK,
            ),
            // a value that splits into words or globs is not one word any more
            (a, "BR='feature/x --detach'; git switch $BR", OK),
            (a, "BR='feat*'; git switch $BR", OK),
            // set in a subshell, a pipeline or the background: gone afterwards
            (a, "(BR=feature/x); git switch $BR", OK),
            (a, "BR=feature/x | cat; git switch $BR", OK),
            (a, "BR=feature/x & git switch $BR", OK),
            // an assignment to a variable does not hide a later literal command
            (a, "X=1; git switch feature/x", SW),
        ],
    );
}

#[test]
fn find_exec_watch_and_script_run_their_command() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "find . -maxdepth 0 -exec git switch feature/x \\;", SW),
            (a, "find . -name x -exec git switch feature/x ';'", SW),
            (a, "find . -exec git checkout -b new {} +", SW),
            (
                a,
                "find . -name a -exec echo {} \\; -exec git switch feature/x \\;",
                SW,
            ),
            (a, "find . -ok git switch feature/x \\;", SW),
            (a, "watch -n1 git switch feature/x", SW),
            (a, "watch -n 1 git switch feature/x", SW),
            (a, "watch -d -t git switch feature/x", SW),
            (a, "watch 'git switch feature/x'", SW),
            (
                a,
                "watch -n 2 'cd /vroot/tmp; git -C /vroot/home/user/src/app switch feature/x'",
                SW,
            ),
            (a, "script -q /dev/null git switch feature/x", SW),
            (a, "script -q -t 0 /dev/null git switch feature/x", SW),
            (a, "script -qc 'true' /dev/null", OK),
            (a, "script -q -c 'git switch feature/x' /dev/null", SW),
            // -execdir runs in the folder of each match: not known, so nothing is denied
            (a, "find . -execdir git switch feature/x \\;", OK),
            // harmless forms
            (a, "find . -name '*switch*' -print", OK),
            (a, "find . -exec grep -l 'git switch feature/x' {} +", OK),
            (a, "find . -exec git status \\;", OK),
            (a, "watch -n1 git status", OK),
            (a, "watch -n1 git switch main", OK),
            (a, "script -q typescript.log", OK),
            (a, "watch", OK),
            (a, "watch -n", OK),
            (a, "find", OK),
            (a, "script", OK),
            // from a linked worktree the same commands are fine
            (Some(WT), "find . -exec git switch feature/x \\;", OK),
            (Some(WT), "watch -n1 git switch feature/x", OK),
        ],
    );
}

#[test]
fn a_function_body_is_read_like_any_other_command() {
    // The body of a shell function is a command list between braces. It is denied where it is
    // written, whether or not the function is ever called: the guard does not follow calls.
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "f() { git switch feature/x; }; f", SW),
            (a, "f() { git switch feature/x; }", SW),
            (a, "function f { git switch feature/x; }; f", SW),
            // a call to a function that was defined elsewhere stays out of sight
            (a, "switch_to feature/x", OK),
        ],
    );
}

#[test]
fn g37_known_limits_stay_allowed() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            // aliases and functions the guard cannot see
            (a, "gco feature/x", OK),
            (a, "g switch feature/x", OK),
            (a, "git sw feature/x", OK),
            (a, "git co feature/x", OK),
            // variables that the command itself did not set to a literal
            (a, "$GIT switch feature/x", OK),
            (a, "git $SUBCOMMAND feature/x", OK),
            (a, "git switch $BRANCH", OK),
            (a, "git switch \"$b\"", OK),
            (a, "git checkout $(cat branch.txt)", OK),
            (a, "git switch $(echo feature/x)", OK),
            // a script fed to a shell on stdin
            (a, "bash <<'EOF'\ngit switch feature/x\nEOF", OK),
            (a, "echo 'git switch feature/x' | sh", OK),
            (a, "cd $SOMEWHERE && git switch feature/x", OK),
            (a, "cd \"$(git rev-parse --show-toplevel)\" && git switch feature/x", OK),
            (a, "cd - && git switch feature/x", OK),
            (a, "git -C $DIR switch feature/x", OK),
            (a, "git --git-dir=$GD checkout feature/x", OK),
            // scripts and other interpreters
            (a, "./switch.sh feature/x", OK),
            (a, "make checkout", OK),
            (a, "python3 -c \"import os; os.system('git switch feature/x')\"", OK),
            // a fourth nested shell is not followed
            (a, "bash -c \"bash -c \\\"bash -c \\\\\\\"bash -c 'git switch feature/x'\\\\\\\"\\\"\"", OK),
        ],
    );
}

#[test]
fn g17_g27_outside_a_parent_nothing_is_denied() {
    table(
        &config(""),
        &[
            // a linked worktree
            (Some(WT), "git switch feature/x", OK),
            (Some(WT), "git checkout -b new", OK),
            (Some(WT), "git switch --detach", OK),
            (Some(WT), "gh pr checkout 12", OK),
            // a repository outside the repos root
            (Some(OUT), "git switch feature/x", OK),
            (Some(OUT), "git checkout -b new", OK),
            (Some(OUT), "gh pr checkout 12", OK),
            // a repository too deep under the repos root (repos.max_depth = 1)
            (Some(DEEP), "git switch -c new", OK),
            // no repository at all
            (Some(TMP), "git switch feature/x", OK),
            // a folder that does not exist
            (Some("/vroot/home/user/src/app/gone"), "git switch feature/x", OK),
            (Some(TMP), "cd /vroot/nowhere && git switch feature/x", OK),
            // No folder in the payload and none in the command
            (None, "git switch feature/x", OK),
            (None, "git checkout -b new", OK),
            (None, "gh pr checkout 12", OK),
            (None, "cd app && git switch feature/x", OK),
            // --git-dir of something that is not a parent
            (Some(APP), "git --git-dir=/vroot/tmp/scratch/.git checkout feature/x", OK),
            (Some(APP), "git --git-dir=/vroot/home/user/src/app/.git/worktrees/feature-x checkout feature/x", OK),
        ],
    );
}

#[test]
fn g25_gh_pr_checkout() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "gh pr checkout 12", GH),
            (a, "gh pr checkout 12 --detach", GH),
            (
                a,
                "gh pr checkout https://git.example.test/example-org/example-repo/pull/12",
                GH,
            ),
            (a, "gh pr checkout", GH),
            (a, "env GH_PAGER= gh pr checkout 12", GH),
            (a, "gh pr view 12 && gh pr checkout 12", GH),
            (a, "bash -lc 'gh pr checkout 12'", GH),
            (a, "gh pr checkouts", OK),
            (a, "gh checkout", OK),
            // asking for the help checks nothing out
            (a, "gh pr checkout --help", OK),
            (a, "gh co --help", OK),
            (a, "gh pr checkout -h", OK),
            (a, "gh pr checkout 12 --help", OK),
            (a, "gh --help pr checkout", OK),
        ],
    );
}

#[test]
fn g20_g35_worktree_add_outside_the_root_is_denied() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (a, "git worktree add ../scratch -b feature/ACME-123", ADD),
            (a, "git worktree add /vroot/tmp/x", ADD),
            (a, "git worktree add .claude/worktrees/x", ADD),
            (a, "git worktree add -b new ../new main", ADD),
            (a, "git worktree add --detach ../x", ADD),
            (a, "git worktree add -f ../x feature/x", ADD),
            (a, "git worktree add --lock --reason \"because\" ../x", ADD),
            (a, "git worktree add --track -b new ../x origin/main", ADD),
            (a, "git worktree add -- ../x", ADD),
            (a, "git worktree add ~/elsewhere/x", ADD),
            (a, "git worktree add \"$HOME/elsewhere/x\"", ADD),
            (a, "git worktree add ../worktrees/../x", ADD),
            (a, "git worktree add ../worktrees", ADD),
            (a, "git worktree add x", ADD),
            (a, "git -C /vroot/home/user/src/app worktree add ../x", ADD),
            (a, "git -c core.x=1 worktree add ../x", ADD),
            (a, "cd src && git worktree add ../../x", ADD),
            (a, "bash -c 'git worktree add /vroot/tmp/x'", ADD),
            // from a linked worktree of a managed repo
            (Some(WT), "git worktree add ../../../scratch", ADD),
            (Some(WT), "git worktree add /vroot/tmp/x", ADD),
            (
                Some(TMP),
                "cd /vroot/home/user/src/app && git worktree add ../x",
                ADD,
            ),
            (
                None,
                "git -C /vroot/home/user/src/app worktree add /vroot/tmp/x",
                ADD,
            ),
            // allowed: under the worktrees root
            (a, "git worktree add ../worktrees/app/new -b new", OK),
            (a, "git worktree add ~/src/worktrees/app/new", OK),
            (
                a,
                "git worktree add /vroot/home/user/src/worktrees/app/x feature/x",
                OK,
            ),
            (a, "git worktree add \"$HOME/src/worktrees/app/x\" -b x", OK),
            (a, "git worktree add --orphan ../worktrees/app/fresh", OK),
            (a, "git -C src worktree add ../../worktrees/app/y", OK),
            (Some(WT), "git worktree add ../other -b other", OK),
            // allowed: nothing to judge
            (a, "git worktree add", OK),
            (a, "git worktree add $DEST", OK),
            (a, "git worktree add \"$TMPDIR/x\"", OK),
            (a, "git worktree add -b only-a-branch", OK),
            (None, "git worktree add ../x", OK),
            // allowed: repos the default scope does not cover (owner decision)
            (Some(OUT), "git worktree add ../x", OK),
            (Some(OUT), "git worktree add /vroot/tmp/y", OK),
            (Some(DEEP), "git worktree add ../x", OK),
            (None, "git worktree add /vroot/tmp/x", OK),
        ],
    );
}

#[test]
fn g28_worktree_move() {
    let a = Some(APP);
    table(
        &config(""),
        &[
            (
                a,
                "git worktree move ../worktrees/app/feature-x /vroot/tmp/moved",
                MOVE,
            ),
            (
                a,
                "git worktree move ../worktrees/app/feature-x ../moved",
                MOVE,
            ),
            (
                a,
                "git worktree move -f ../worktrees/app/feature-x ../moved",
                MOVE,
            ),
            (Some(WT), "git worktree move . /vroot/tmp/moved", MOVE),
            (
                a,
                "git worktree move ../worktrees/app/feature-x ../worktrees/app/renamed",
                OK,
            ),
            (a, "git worktree move ../stray ../worktrees/app/adopted", OK),
            (a, "git worktree move ../worktrees/app/feature-x", OK),
            (a, "git worktree move ../worktrees/app/feature-x $DEST", OK),
            (Some(OUT), "git worktree move a ../b", OK),
        ],
    );
}

#[test]
fn scope_everywhere_restores_the_v1_rule() {
    table(
        &config("[guard]\nscope = \"everywhere\"\n"),
        &[
            (Some(OUT), "git worktree add ../x", ADD),
            (Some(DEEP), "git worktree add ../x", ADD),
            (None, "git worktree add /vroot/tmp/x", ADD),
            (Some(TMP), "git worktree add /vroot/tmp/x", ADD),
            (
                Some(OUT),
                "git worktree add /vroot/home/user/src/worktrees/scratch/x",
                OK,
            ),
            (None, "git worktree add ../x", OK),
            // the switch rules still apply to parents only
            (Some(OUT), "git switch feature/x", OK),
        ],
    );
}

#[test]
fn per_repo_settings() {
    let a = Some(APP);
    // extra folders for one repo
    table(
        &config("[repo.app]\nextra_worktree_dirs = [\".claude/worktrees\"]\n"),
        &[
            (a, "git worktree add .claude/worktrees/x", OK),
            (a, "git worktree add .claude/worktrees", ADD),
            (a, "git worktree add .claude/other/x", ADD),
            (Some(LIB), "git worktree add .claude/worktrees/x", ADD),
        ],
    );
    // guard off for one repo
    table(
        &config("[repo.app]\nguard = false\n"),
        &[
            (a, "git switch feature/x", OK),
            (a, "git worktree add /vroot/tmp/x", OK),
            (a, "gh pr checkout 1", OK),
            (Some(LIB), "git switch topic", SW),
        ],
    );
    // a default-branch override
    table(
        &config("[repo.app]\ndefault_branch = \"feature/x\"\n"),
        &[
            (a, "git switch feature/x", OK),
            (a, "git checkout origin/feature/x", OK),
            (a, "git switch main", SW),
        ],
    );
    // an excluded folder is never a parent
    table(
        &config("[repos]\nexclude = [\"app\"]\n"),
        &[
            (a, "git switch feature/x", OK),
            (Some(LIB), "git switch topic", SW),
        ],
    );
    // deeper parents
    table(
        &config("[repos]\nmax_depth = 2\n"),
        &[(Some(DEEP), "git switch feature/x", SW)],
    );
}

#[test]
fn protected_branches_may_be_checked_out_in_a_parent() {
    let a = Some(APP);
    table(
        &config("[branch]\nprotected = [\"release/*\"]\n"),
        &[
            (a, "git switch release/1.0", OK),
            (a, "git checkout origin/release/1.0", OK),
            (a, "git switch feature/x", SW),
            // creating is still denied, whatever the name
            (a, "git switch -c release/2.0", SW),
        ],
    );
}

#[test]
fn rules_can_be_switched_off_one_by_one() {
    let a = Some(APP);
    table(
        &config("[guard]\nblock_parent_switch = false\n"),
        &[
            (a, "git switch feature/x", OK),
            (a, "gh pr checkout 1", GH),
            (a, "git worktree add ../x", ADD),
        ],
    );
    table(
        &config("[guard]\nblock_gh_pr_checkout = false\n"),
        &[(a, "gh pr checkout 1", OK), (a, "git switch feature/x", SW)],
    );
    table(
        &config("[guard]\nblock_worktree_add = false\n"),
        &[
            (a, "git worktree add ../x", OK),
            (a, "git worktree move ../a ../b", MOVE),
        ],
    );
    table(
        &config("[guard]\nblock_worktree_move = false\n"),
        &[
            (a, "git worktree move ../a ../b", OK),
            (a, "git worktree add ../x", ADD),
        ],
    );
}

#[test]
fn the_default_branch_follows_the_configured_order() {
    // LIB has no remote and no `main`: `local:master` is next in the order.
    let e = eval_with(&config(""), Some(LIB), "git switch topic");
    let d = e.deny.unwrap();
    assert!(d.message.contains("stays on master"), "{}", d.message);
    table(
        &config(""),
        &[
            (Some(LIB), "git switch master", OK),
            (Some(LIB), "git switch main", OK),
        ],
    );
}

#[test]
fn g21_g26_deny_texts() {
    let cfg = config("");
    let d = eval_with(&cfg, Some(APP), "git worktree add ../x")
        .deny
        .unwrap();
    assert_eq!(
        d.message,
        "Worktrees go in ~/src/worktrees/<repo>/<slug>. Create one with `wt new <repo> <branch>` (prints the path), \
         or pass a path under ~/src/worktrees/ to git worktree add."
    );
    assert_eq!(d.message, DENY_ADD.replace("{root}", "~/src/worktrees"));
    assert_eq!(d.repo, "app");

    let d = eval_with(&cfg, Some(APP), "git switch feature/x")
        .deny
        .unwrap();
    assert_eq!(
        d.message,
        "~/src/app is a parent checkout and stays on main. Work on branches in a worktree: `wt new app <branch>`. \
         If the user asked to have the branch in the parent folder (to apply or run it locally), run \
         `wt promote app <branch>`; `wt demote app` undoes it."
    );
    assert_eq!(
        d.message,
        DENY_SWITCH
            .replace("{repo}", "~/src/app")
            .replace("{main}", "main")
            .replace("{name}", "app")
    );

    let d = eval_with(&cfg, Some(APP), "gh pr checkout 1").deny.unwrap();
    assert!(d.message.starts_with("~/src/app is a parent checkout"));
    assert_eq!(d.rule, "gh_pr_checkout");
}

#[test]
fn deny_texts_are_configurable() {
    let cfg = config("[guard.messages]\nworktree_add = \"Use {root}.\"\nparent_switch = \"{name} stays on {main} ({repo}).\"\n");
    assert_eq!(
        eval_with(&cfg, Some(APP), "git worktree add ../x")
            .deny
            .unwrap()
            .message,
        "Use ~/src/worktrees."
    );
    assert_eq!(
        eval_with(&cfg, Some(APP), "git switch feature/x")
            .deny
            .unwrap()
            .message,
        "app stays on main (~/src/app)."
    );
}

#[test]
fn g30_a_command_that_cannot_be_read_is_allowed_with_a_note() {
    let cfg = config("");
    for cmd in [
        "git switch \"feature/x",
        "git switch 'feature/x",
        "(git switch feature/x",
        "echo $(git switch feature/x",
    ] {
        let e = eval_with(&cfg, Some(APP), cmd);
        assert!(e.deny.is_none(), "{cmd}");
        assert_eq!(e.notes.len(), 1, "{cmd}");
        assert!(
            e.notes[0].starts_with("cannot read the command"),
            "{}",
            e.notes[0]
        );
    }
    // inside a nested shell string
    let e = eval_with(&cfg, Some(APP), "bash -c 'git switch \"feature/x'");
    assert!(e.deny.is_none());
    assert!(e.notes[0].starts_with("cannot read a nested command"));
    // a readable command leaves no note
    assert!(eval_with(&cfg, Some(APP), "git switch feature/x")
        .notes
        .is_empty());
}

#[test]
fn g6_argument_lists_run_without_a_shell() {
    let cfg = config("");
    let run = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        rule_of(&evaluate(
            &cfg,
            &world(),
            &CommandInput::Argv(argv),
            Some(Path::new(APP)),
        ))
    };
    assert_eq!(run(&["git", "switch", "feature/x"]), SW);
    assert_eq!(run(&["bash", "-lc", "git switch feature/x"]), SW);
    assert_eq!(
        run(&["bash", "-c", "cd /vroot/tmp && git switch feature/x"]),
        OK
    );
    assert_eq!(run(&["zsh", "-lc", "gh pr checkout 1"]), GH);
    assert_eq!(run(&["sh", "-c", "git worktree add ../x"]), ADD);
    assert_eq!(run(&["env", "git", "checkout", "-b", "new"]), SW);
    // no shell: separators inside one argument are plain text
    assert_eq!(run(&["echo", "x; git switch feature/x"]), OK);
    assert_eq!(run(&["git", "commit", "-m", "git switch feature/x"]), OK);
    assert_eq!(run(&["bash", "-lc", "echo 'git switch feature/x'"]), OK);
    assert_eq!(run(&[]), OK);
}

#[test]
fn the_first_deny_wins() {
    let cfg = config("");
    assert_eq!(
        rule_of(&eval_with(
            &cfg,
            Some(APP),
            "git worktree add ../x && git switch feature/x"
        )),
        ADD
    );
    assert_eq!(
        rule_of(&eval_with(
            &cfg,
            Some(APP),
            "git switch feature/x; git worktree add ../x"
        )),
        SW
    );
}

#[test]
fn g43_prefilter() {
    let s = |c: &str| prefilter(&CommandInput::Script(c.to_string()));
    assert!(!s("ls -la"));
    assert!(!s("git status && git diff"));
    assert!(!s("cargo test --all"));
    assert!(!s("echo \"plain 'quotes' only\""));
    assert!(s("git switch x"));
    assert!(s("git checkout x"));
    assert!(s("git worktree list"));
    assert!(s("gh pr checkout 1"));
    assert!(s("git 'sw'itch x"));
    assert!(s("git \"check\"\"out\" x"));
    assert!(s("git che\\ckout x"));
    assert!(s("git chec\\\nkout x"));
    assert!(s("gh co 12"));
    assert!(s("cd app && gh co 12"));
    assert!(!s("gh pr view 12"));
    assert!(!s("echo cocoa gh"));
    assert!(prefilter(&CommandInput::Argv(vec![
        "gh".into(),
        "co".into(),
        "12".into()
    ])));
    assert!(prefilter(&CommandInput::Argv(vec![
        "git".into(),
        "switch".into()
    ])));
    assert!(!prefilter(&CommandInput::Argv(vec![
        "git".into(),
        "status".into()
    ])));
    // v1 uses word boundaries; a substring match only sends more commands down the slow path
    assert!(s("ls switchboard/"));
    assert_eq!(
        rule_of(&eval_with(&config(""), Some(APP), "ls switchboard/")),
        OK
    );
}

#[test]
fn answers_in_both_dialects_byte_for_byte() {
    let deny = Verdict::Deny(crate::guard::rules::Deny {
        rule: "parent_switch",
        message: "No \"quotes\" lost.".to_string(),
        repo: "app".to_string(),
    });
    assert_eq!(
        render(Dialect::Hook, &Verdict::Allow),
        (String::new(), String::new(), 0)
    );
    assert_eq!(
        render(Dialect::Hook, &deny),
        (String::new(), "No \"quotes\" lost.\n".to_string(), 2)
    );
    assert_eq!(
        render(Dialect::Cursor, &Verdict::Allow),
        (
            "{\"permission\": \"allow\"}\n".to_string(),
            String::new(),
            0
        )
    );
    assert_eq!(
        render(Dialect::Cursor, &deny),
        (
            "{\"permission\": \"deny\", \"user_message\": \"No \\\"quotes\\\" lost.\", \"agent_message\": \"No \\\"quotes\\\" lost.\"}\n"
                .to_string(),
            String::new(),
            0
        )
    );
}

#[test]
fn random_commands_never_panic_the_rules() {
    let cfg = config("");
    let w = world();
    let pieces = [
        "git",
        "switch",
        "checkout",
        "worktree",
        "add",
        "move",
        "-b",
        "-C",
        "--",
        "-",
        "feature/x",
        "main",
        "..",
        "../x",
        "cd",
        "&&",
        "||",
        ";",
        "|",
        "&",
        "(",
        ")",
        "$(",
        "`",
        "\"",
        "'",
        "\\",
        "$HOME",
        "~",
        "bash",
        "-c",
        "env",
        "sudo",
        "eval",
        "gh",
        "pr",
        "<<EOF",
        "\n",
        "EOF",
        ">",
        "2>&1",
        "{",
        "}",
        "if",
        "then",
        "fi",
        "--git-dir=",
        "GIT_DIR=x",
        "timeout",
        "5",
        "xargs",
        "pushd",
        "popd",
        "/vroot/home/user/src/app",
        "#",
    ];
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..3000 {
        let n = (next() % 14) as usize + 1;
        let cmd: Vec<&str> = (0..n)
            .map(|_| pieces[(next() % pieces.len() as u64) as usize])
            .collect();
        let cmd = cmd.join(" ");
        let _ = evaluate(&cfg, &w, &CommandInput::Script(cmd), Some(Path::new(APP)));
    }
}

//! herd's `wt` seam (`herd_exec::WtCli`) against the real binary. herd runs `wt` as a program
//! and reads its JSON, so nothing but this test notices when herd's arguments and `wt`'s
//! parser, or herd's reading and `wt`'s answer, stop agreeing.
//!
//! `WtCli` gives its child this process's environment, so the test puts the test world's
//! environment on the process first: one test in this file, and nothing else runs beside it.

mod common;

use common::{World, BIN};
use herd_exec::{Worktrees, WtCli};

/// The mistake this catches: a flag where `wt` does not take it. herd ran `wt --json ls` and
/// `wt --json new NAME BRANCH`; `wt` reads its first argument as the command and answered
/// "unknown command --json" (exit 2), so herd never learned whether a worktree existed and
/// could make none. A fake `wt` that echoes its arguments cannot see that.
#[test]
fn herd_asks_wt_for_worktrees_in_words_wt_understands() {
    let w = World::new();
    // Nothing of the caller's own setup reaches `wt`, and with `WT_SANDBOX` set `wt` refuses
    // any root outside the test world.
    for (k, _) in std::env::vars_os() {
        let name = k.to_string_lossy().into_owned();
        if name.starts_with("WT_") || name.starts_with("XDG_") || name.starts_with("GIT_") {
            std::env::remove_var(&k);
        }
    }
    for (k, v) in w.env() {
        std::env::set_var(k, v);
    }
    let app = w.repo("app");
    w.repo("lib");
    let wt = WtCli {
        bin: BIN.into(),
        repos_root: w.repos.clone(),
        worktrees_root: w.worktrees.clone(),
    };

    // No worktree yet, and herd can tell: `wt ls` answered.
    assert_eq!(wt.exists("example-org/app", "feature/x"), Ok(false));

    // `wt new`: the branch is made and herd reads the path from the answer.
    let made = wt.create("example-org/app", "feature/x", false).unwrap();
    assert_eq!(made, w.worktrees.join("app/feature-x"));
    assert_eq!(w.git(&made, &["branch", "--show-current"]), "feature/x");
    assert_eq!(wt.exists("example-org/app", "feature/x"), Ok(true));
    // The name alone names the repository too, and a worktree is one branch of one
    // repository.
    assert_eq!(wt.exists("app", "feature/x"), Ok(true));
    assert_eq!(wt.exists("example-org/app", "feature/y"), Ok(false));
    assert_eq!(wt.exists("example-org/lib", "feature/x"), Ok(false));

    // `wt open`: a branch that exists gets its worktree, and the one there is used again.
    w.git(&app, &["branch", "fix/y"]);
    let opened = wt.create("example-org/app", "fix/y", true).unwrap();
    assert_eq!(opened, w.worktrees.join("app/fix-y"));
    assert_eq!(wt.create("example-org/app", "fix/y", true), Ok(opened));
    assert_eq!(
        wt.create("example-org/app", "feature/x", false),
        Ok(made.clone())
    );

    // `wt`'s refusals come back as its error code and message.
    let err = wt.create("example-org/app", "no/such", true).unwrap_err();
    assert!(err.starts_with("not_found: "), "{err}");
    let err = wt
        .create("example-org/nowhere", "feature/x", false)
        .unwrap_err();
    assert!(err.starts_with("not_found: "), "{err}");
    assert!(!w.worktrees.join("app/no-such").exists());

    // `worktree.remove`: herd reads the worktree's row, and `wt rm` keeps unsaved work.
    let row = wt
        .row("example-org/app", made.to_str().unwrap())
        .unwrap()
        .expect("wt lists the worktree");
    assert_eq!(row["branch"], "feature/x");
    assert_eq!(
        (row["tracked"].as_u64(), row["untracked"].as_u64()),
        (Some(0), Some(0))
    );
    std::fs::write(made.join("notes.txt"), "draft").unwrap();
    let row = wt.row("app", made.to_str().unwrap()).unwrap().unwrap();
    assert_eq!(row["untracked"], 1);
    let err = wt.remove(made.to_str().unwrap()).unwrap_err();
    assert!(err.starts_with("unsaved: "), "{err}");
    assert!(made.join("notes.txt").exists());
    std::fs::remove_file(made.join("notes.txt")).unwrap();
    let gone = wt.remove(made.to_str().unwrap()).unwrap();
    assert_eq!(gone["branch"], "feature/x");
    assert!(!made.exists());
    assert_eq!(
        w.git(&app, &["branch", "--list", "feature/x"])
            .trim_start_matches(['*', '+', ' ']),
        "feature/x",
        "the branch is kept"
    );
    assert_eq!(wt.row("example-org/app", made.to_str().unwrap()), Ok(None));

    // What herd's rescue doesn't copy is what `wt` reads as made again by a build, its own
    // list or the owner's.
    let rebuilt = wt.rebuilt();
    for name in ["node_modules", "target"] {
        assert!(rebuilt.names.iter().any(|n| n == name), "{rebuilt:?}");
    }
    assert!(rebuilt.suffixes.iter().any(|s| s == ".pyc"), "{rebuilt:?}");
    let mut w = w;
    w.set("clean", "regenerable_names = [\"out\"]");
    assert_eq!(wt.rebuilt().names, ["out"]);
}

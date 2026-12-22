//! The real binary against temporary git repositories: `new`, `open`, `path`, `main`, the
//! command line, the config and the root gate.

mod common;

use common::World;
use std::path::Path;

fn err_code(run: &common::Run) -> String {
    run.json()["error"]["code"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

// ── command line ─────────────────────────────────────────────────────────────────

#[test]
fn a1_help_and_a8_version() {
    let w = World::new();
    for args in [&[][..], &["--help"], &["-h"], &["help"]] {
        let r = w.wt(args);
        r.ok();
        assert!(
            r.stdout.starts_with("wt: git worktrees live in"),
            "{}",
            r.stdout
        );
        assert!(r.stdout.contains("--no-fetch"), "--no-fetch is documented");
    }
    let r = w.wt(&["--version"]);
    assert_eq!(r.ok().stdout, format!("wt {}\n", env!("CARGO_PKG_VERSION")));
    let v = w.wt(&["--version", "--json"]).json();
    assert_eq!(v["name"], "wt");
    assert_eq!(v["schema"], 1);
}

#[test]
fn a3_unknown_flags_and_a5_unknown_commands_exit_2() {
    let w = World::new();
    w.repo("app");
    let r = w.wt(&["new", "app", "x", "--forse"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("unknown flag --forse"), "{}", r.stderr);
    assert!(!w.worktrees.join("app").exists(), "nothing was created");
    assert_eq!(w.wt(&["main", "--aply"]).code, 2);
    assert_eq!(
        w.wt(&["new", "app", "-f", "x"]).code,
        2,
        "a single-dash flag is not a positional"
    );
    let r = w.wt(&["frobnicate"]);
    assert_eq!(r.code, 2);
    assert_eq!(r.stderr, "wt: unknown command frobnicate; see wt --help\n");
    // usage errors
    for args in [
        &["new", "app"][..],
        &["new", "a", "b", "c"],
        &["open"],
        &["path", "app"],
        &["config"],
        &["config", "nope"],
    ] {
        let r = w.wt(args);
        assert_eq!(r.code, 2, "{args:?}: {}", r.stderr);
    }
    assert_eq!(
        w.wt(&["new", "app"]).stderr,
        "wt: usage: wt new REPO BRANCH [--base REF] [--no-fetch] [--warm]\n"
    );
    // with --json the error is one JSON document on stdout
    let r = w.wt(&["new", "app", "--json"]);
    assert_eq!(r.code, 2);
    assert_eq!(err_code(&r), "usage");
    assert_eq!(r.json()["error"]["exit"], 2);
}

#[test]
fn a3_a6_usage_errors_of_the_destructive_commands_change_nothing() {
    let w = World::new();
    w.repo("app");
    let made = w.wt(&["new", "app", "feature/x"]).path();
    for args in [
        &["rm"][..],
        &["rm", "a", "b", "c"],
        &["rm", "app", "feature/x", "--forse"],
        &["rm", "app", "feature/x", "-f"],
        // A forced removal needs a reason
        &["rm", "app", "feature/x", "--force"],
        &["rm", "app", "feature/x", "--force", "--reason", " "],
        &["rm", "app", "feature/x", "--reason", "only with force"],
        &["clean", "--aply"],
        &["clean", "app"],
        &["promote"],
        &["promote", "app", "feature/x", "--cary"],
        &["demote", "a", "b"],
        &["hook"],
        &["hook", "frobnicate"],
        &["hook", "create", "--json"],
        &["doctor", "now"],
        &["integration", "show"],
        &["integration", "show", "nope"],
        &["integration", "install", "claude"],
    ] {
        let r = w.wt(args);
        assert_eq!(r.code, 2, "{args:?}: {}", r.stderr);
    }
    assert!(made.is_dir(), "the worktree is still there");
    assert!(w.log_lines().iter().all(|l| l["event"] == "new"));
}

// ── new / open ───────────────────────────────────────────────────────────────────

#[test]
fn n5_n9_n11_n12_new_creates_a_worktree_and_prints_only_its_path() {
    let w = World::new();
    let app = w.repo("app");
    let r = w.wt(&["new", "app", "feature/ACME-123"]);
    r.ok();
    let dest = w.worktrees.join("app/feature-ACME-123");
    assert_eq!(
        r.stdout,
        format!("{}\n", dest.display()),
        "stdout is the path and nothing else"
    );
    assert!(dest.join("README.md").is_file());
    assert_eq!(
        w.git(&dest, &["branch", "--show-current"]),
        "feature/ACME-123"
    );
    // No remote, so the base is the local default branch, and nothing is tracked
    assert_eq!(
        w.git(&dest, &["rev-parse", "HEAD"]),
        w.git(&app, &["rev-parse", "main"])
    );
    assert!(!w.try_git(&dest, &["rev-parse", "--abbrev-ref", "@{u}"]).0);
    let log = w.log_lines();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["event"], "new");
    assert_eq!(log[0]["repo"], "app");
    assert_eq!(log[0]["path"], dest.to_str().unwrap());
    assert_eq!(log[0]["branch"], "feature/ACME-123");
    assert_eq!(log[0]["actor"], "cli");
    let at = log[0]["at"].as_str().unwrap();
    assert!(at.ends_with("+00:00"), "the time carries its zone: {at}");
}

#[test]
fn n3_an_existing_worktree_is_reused() {
    let w = World::new();
    w.repo("app");
    let first = w.wt(&["new", "app", "feature/x"]).path();
    let again = w.wt(&["new", "app", "feature/x", "--json"]);
    again.ok();
    let v = again.json();
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "new");
    assert_eq!(v["result"]["path"], first.to_str().unwrap());
    assert_eq!(v["result"]["created"], false);
    assert_eq!(w.log_lines().len(), 1, "nothing new was logged");
    // `open` finds it too, and REPO may be "." from inside the worktree
    assert_eq!(w.wt_in(&first, &["open", ".", "feature/x"]).path(), first);
}

#[test]
fn n3_a_registration_whose_folder_is_gone_is_pruned_and_recreated() {
    let w = World::new();
    let app = w.repo("app");
    let first = w.wt(&["new", "app", "feature/x"]).path();
    std::fs::rename(&first, w.root.join("moved-away")).unwrap();
    let r = w.wt(&["new", "app", "feature/x"]);
    r.ok();
    assert_eq!(
        r.path(),
        first,
        "v1 printed the dead path; this recreates it"
    );
    assert!(first.join("README.md").is_file());
    assert!(r.stderr.contains("registration was pruned"), "{}", r.stderr);
    let events: Vec<String> = w
        .log_lines()
        .iter()
        .map(|l| l["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events, ["new", "prune", "new"]);
    assert_eq!(
        w.git(&app, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        2
    );
}

#[test]
fn n4_a_branch_checked_out_in_the_parent_is_refused() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    let r = w.wt(&["new", "app", "feature/x", "--json"]);
    assert_eq!(r.code, 7);
    assert_eq!(err_code(&r), "conflict");
    assert!(
        r.stderr.contains("wt demote app") && r.stderr.contains("wt main app --apply"),
        "{}",
        r.stderr
    );
}

#[test]
fn n5_a_taken_folder_gets_a_number() {
    let w = World::new();
    w.repo("app");
    std::fs::create_dir_all(w.worktrees.join("app/feature-x")).unwrap();
    assert_eq!(
        w.wt(&["new", "app", "feature/x"]).path(),
        w.worktrees.join("app/feature-x-2")
    );
    // two branches with the same slug
    assert_eq!(
        w.wt(&["new", "app", "feature-x"]).path(),
        w.worktrees.join("app/feature-x-3")
    );
}

#[test]
fn n6_n10_an_existing_local_branch_is_checked_out_and_base_is_reported_as_ignored() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["branch", "topic"]);
    w.commit(&app, "more.txt", "x\n");
    let r = w.wt(&["new", "app", "topic", "--base", "main", "--json"]);
    r.ok();
    assert!(r.stderr.contains("--base is ignored"), "{}", r.stderr);
    let v = r.json();
    assert_eq!(v["result"]["branch_created"], false);
    assert_eq!(v["result"]["created"], true);
    assert_eq!(v["warnings"][0]["code"], "base_ignored");
    let dest = w.worktrees.join("app/topic");
    assert!(
        !dest.join("more.txt").exists(),
        "the branch was not moved to the base"
    );
}

#[test]
fn n9_base_ref_is_used_for_a_new_branch() {
    let w = World::new();
    let app = w.repo("app");
    let first = w.git(&app, &["rev-parse", "HEAD"]);
    w.commit(&app, "more.txt", "x\n");
    w.git(&app, &["tag", "v1", &first]);
    let r = w.wt(&["new", "app", "from-tag", "--base=v1", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["base"], "v1");
    assert_eq!(
        w.git(&w.worktrees.join("app/from-tag"), &["rev-parse", "HEAD"]),
        first
    );
}

#[test]
fn n7_n8_a_remote_branch_is_fetched_and_tracked() {
    let w = World::new();
    let (origin, _app) = w.cloned_repo("app", "main");
    let head = w.push_to_origin(&origin, "feature/remote", "r.txt");
    let r = w.wt(&["new", "app", "feature/remote", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["result"]["fetched"], true);
    assert_eq!(v["result"]["branch_created"], true);
    let dest = w.worktrees.join("app/feature-remote");
    assert_eq!(w.git(&dest, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        w.git(&dest, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/feature/remote"
    );
}

#[test]
fn n9_a_new_branch_starts_at_the_remote_default_branch() {
    let w = World::new();
    let (origin, app) = w.cloned_repo("app", "trunk");
    let head = w.push_to_origin(&origin, "trunk", "newer.txt");
    assert_ne!(
        w.git(&app, &["rev-parse", "trunk"]),
        head,
        "the local default branch is behind"
    );
    let r = w.wt(&["new", "app", "feature/y", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["base"], "origin/trunk");
    assert_eq!(
        w.git(&w.worktrees.join("app/feature-y"), &["rev-parse", "HEAD"]),
        head,
        "based on the fetched remote"
    );
}

#[test]
fn n7_no_fetch_and_offline_skip_the_fetch_and_a_failed_fetch_warns() {
    let w = World::new();
    let (origin, _app) = w.cloned_repo("app", "main");
    w.push_to_origin(&origin, "feature/remote", "r.txt");
    // not fetched: the branch is not known, so `open` cannot find it
    for flag in ["--no-fetch", "--offline"] {
        let r = w.wt(&["open", "app", "feature/remote", flag, "--json"]);
        assert_eq!(r.code, 6, "{flag}");
        assert_eq!(err_code(&r), "not_found");
    }
    let r = w.wt_env(
        &w.root,
        &["open", "app", "feature/remote", "--json"],
        &[("WT_OFFLINE", "1")],
        None,
    );
    assert_eq!(r.code, 6, "WT_OFFLINE is the same as --offline");
    // a remote that cannot be reached: a warning, and the branch is made from the stale base
    std::fs::rename(&origin, w.root.join("origin-gone")).unwrap();
    let r = w.wt(&["new", "app", "feature/z", "--json"]);
    r.ok();
    assert!(
        r.stderr.contains("fetch from origin failed") && r.stderr.contains("stale"),
        "{}",
        r.stderr
    );
    assert_eq!(r.json()["result"]["fetched"], false);
}

#[test]
fn n13_open_does_not_create_a_branch_that_exists_nowhere() {
    let w = World::new();
    let app = w.repo("app");
    let r = w.wt(&["open", "app", "no/such-branch", "--json"]);
    assert_eq!(r.code, 6);
    assert_eq!(err_code(&r), "not_found");
    assert!(
        !w.try_git(
            &app,
            &["rev-parse", "--verify", "-q", "refs/heads/no/such-branch"]
        )
        .0
    );
    assert!(!w.worktrees.join("app").join("no-such-branch").exists());
    // a local branch opens
    w.git(&app, &["branch", "topic"]);
    assert_eq!(
        w.wt(&["open", "app", "topic"]).path(),
        w.worktrees.join("app/topic")
    );
}

#[test]
fn n14_branch_name_patterns_and_protected_branches() {
    let mut w = World::new();
    let app = w.repo("app");
    w.set(
        "branch",
        "new_patterns = [\"^(feature|fix)/[A-Z]+-[0-9]+\"]\nprotected = [\"release/*\"]",
    );
    let r = w.wt(&["new", "app", "random-name", "--json"]);
    assert_eq!(r.code, 7);
    assert_eq!(err_code(&r), "name_not_allowed");
    w.wt(&["new", "app", "feature/ACME-123"]).ok();
    // existing branches are not checked against the patterns
    w.git(&app, &["branch", "legacy"]);
    w.wt(&["new", "app", "legacy"]).ok();
    // protected: the default branch and the configured globs get no worktree
    w.git(&app, &["branch", "release/1.0"]);
    for b in ["main", "release/1.0"] {
        let r = w.wt(&["new", "app", b, "--json"]);
        assert_eq!(r.code, 7, "{b}");
        assert_eq!(err_code(&r), "protected_branch");
    }
    // names git would refuse, or would read as options
    for b in ["bad..name", "with space", "x.lock"] {
        let r = w.wt(&["new", "app", b, "--json"]);
        assert_eq!(
            (r.code, err_code(&r).as_str()),
            (7, "name_not_allowed"),
            "{b}"
        );
    }
    let r = w.wt(&["new", "app", "--", "-b"]);
    assert_eq!(r.code, 7, "{}", r.stderr);
}

#[test]
fn h10_strip_prefixes_shape_the_folder_name() {
    let mut w = World::new();
    w.repo("app");
    w.set("branch", "strip_prefixes = [\"user/\"]");
    assert_eq!(
        w.wt(&["new", "app", "user/feature/x"]).path(),
        w.worktrees.join("app/feature-x")
    );
    // the v1 variable still works and wins over the file
    let r = w.wt_env(
        &w.root,
        &["new", "app", "team/y"],
        &[("WT_STRIP_PREFIX", "team/")],
        None,
    );
    assert_eq!(r.path(), w.worktrees.join("app/y"));
}

#[test]
fn h6_repo_argument_forms() {
    let w = World::new();
    let (_origin, app) = w.cloned_repo("AppFolder", "main");
    // rename the origin URL so the server-side name differs from the folder name
    w.git(
        &app,
        &[
            "remote",
            "set-url",
            "origin",
            "https://git.example.test/example-org/server-name.git",
        ],
    );
    let a = w.wt(&["new", "AppFolder", "b1", "--no-fetch"]).path();
    assert_eq!(a, w.worktrees.join("AppFolder/b1"));
    assert_eq!(
        w.wt(&["new", "appfolder", "b2", "--no-fetch"]).path(),
        w.worktrees.join("AppFolder/b2"),
        "without case"
    );
    assert_eq!(
        w.wt(&["new", "server-name", "b3", "--no-fetch"]).path(),
        w.worktrees.join("AppFolder/b3"),
        "name from the remote URL"
    );
    assert_eq!(
        w.wt(&["new", app.to_str().unwrap(), "b4", "--no-fetch"])
            .path(),
        w.worktrees.join("AppFolder/b4"),
        "a path"
    );
    assert_eq!(
        w.wt_in(&app, &["new", ".", "b5", "--no-fetch"]).path(),
        w.worktrees.join("AppFolder/b5"),
        "the current repo"
    );
    assert_eq!(
        w.wt_in(&a, &["new", ".", "b6", "--no-fetch"]).path(),
        w.worktrees.join("AppFolder/b6"),
        "from inside a worktree"
    );
    let r = w.wt(&["new", "nope", "b7", "--json"]);
    assert_eq!((r.code, err_code(&r).as_str()), (6, "not_found"));
}

#[test]
fn h7_a_repo_outside_the_repos_root_is_refused() {
    let w = World::new();
    let outside = w.repo_at(&w.root.join("elsewhere/app"));
    let r = w.wt(&["new", outside.to_str().unwrap(), "feature/x", "--json"]);
    assert_eq!(r.code, 5);
    assert_eq!(err_code(&r), "outside_roots");
    assert!(
        !w.try_git(
            &outside,
            &["rev-parse", "--verify", "-q", "refs/heads/feature/x"]
        )
        .0,
        "nothing was created"
    );
    let r = w.wt_in(&outside, &["new", ".", "feature/x"]);
    assert_eq!(r.code, 5);
    let r = w.wt(&["main", outside.to_str().unwrap(), "--apply", "--json"]);
    assert_eq!(r.code, 5);
    // a repo too deep under the repos root is not a parent either
    let deep = w.repo_at(&w.repos.join("group/inner"));
    assert_eq!(w.wt(&["new", deep.to_str().unwrap(), "x"]).code, 5);
}

#[test]
fn s4_5_a_second_wt_on_the_same_repo_gets_a_conflict() {
    let w = World::new();
    let app = w.repo("app");
    let state = wt::state::State::new(&w.state, "test");
    let held = state
        .lock_repo(
            &wt::repo::Repo::at(app.clone()),
            std::time::Duration::from_secs(1),
        )
        .unwrap();
    let r = w.wt_env(
        &w.root,
        &["new", "app", "feature/x", "--json"],
        &[("WT_LOCK_WAIT_MS", "100")],
        None,
    );
    assert_eq!(r.code, 7);
    assert_eq!(err_code(&r), "conflict");
    assert!(!w.worktrees.join("app/feature-x").exists());
    drop(held);
    w.wt(&["new", "app", "feature/x"]).ok();
}

// ── path ─────────────────────────────────────────────────────────────────────────

#[test]
fn t2_t3_path_by_branch_slug_folder_and_path() {
    let w = World::new();
    w.repo("app");
    let made = w.wt(&["new", "app", "feature/ACME-123"]).path();
    for key in [
        "feature/ACME-123",
        "feature-ACME-123",
        made.to_str().unwrap(),
    ] {
        let r = w.wt(&["path", "app", key]);
        assert_eq!(r.ok().stdout, format!("{}\n", made.display()), "{key}");
    }
    let v = w.wt(&["path", "app", "feature/ACME-123", "--json"]).json();
    assert_eq!(v["result"]["branch"], "feature/ACME-123");
    assert_eq!(v["result"]["path"], made.to_str().unwrap());
    let r = w.wt(&["path", "app", "missing", "--json"]);
    assert_eq!(r.code, 6);
    assert_eq!(r.stderr, "wt: no worktree for missing\n");
    assert_eq!(err_code(&r), "not_found");
}

#[test]
fn h12_h13_ambiguous_keys_are_errors_and_wt_does_not_match_detached_worktrees() {
    let w = World::new();
    let app = w.repo("app");
    // two branches whose slug would be the same
    w.git(&app, &["branch", "x/y"]);
    w.git(&app, &["branch", "x-y"]);
    w.wt(&["new", "app", "x/y"]).ok();
    w.wt(&["new", "app", "x-y"]).ok();
    // "x-y" is a branch name: the exact branch wins over the slug of x/y
    assert_eq!(
        w.wt(&["path", "app", "x-y"]).path(),
        w.worktrees.join("app/x-y-2")
    );
    // two branches with one slug: the slug alone is ambiguous
    w.wt(&["new", "app", "p/q"]).ok();
    w.wt(&["new", "app", "p#q"]).ok();
    let r = w.wt(&["path", "app", "p-q", "--json"]);
    assert_eq!(
        (r.code, err_code(&r).as_str()),
        (7, "ambiguous"),
        "{}",
        r.stderr
    );
    assert_eq!(
        w.wt(&["path", "app", "p#q"]).path(),
        w.worktrees.join("app/p-q-2")
    );
    // A detached worktree does not answer to the fallback slug
    let detached = w.worktrees.join("app/detached");
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            detached.to_str().unwrap(),
        ],
    );
    let r = w.wt(&["path", "app", "wt", "--json"]);
    assert_eq!(r.code, 6, "{}", r.stdout);
    assert_eq!(w.wt(&["path", "app", "detached"]).path(), detached);
}

// ── main ─────────────────────────────────────────────────────────────────────────

fn branch_of(w: &World, dir: &Path) -> String {
    w.git(dir, &["branch", "--show-current"])
}

#[test]
fn m2_m8_dry_run_then_apply_moves_the_branch_into_a_worktree() {
    let w = World::new();
    let app = w.repo("app");
    let other = w.repo("other"); // already on main: silent
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    w.commit(&app, "work.txt", "x\n");
    std::fs::write(app.join("scratch.tmp"), "untracked").unwrap();

    let r = w.wt(&["main"]);
    r.ok();
    assert_eq!(
        r.stdout,
        "  app                    on feature/x → would switch to main and open feature/x as a worktree; 1 untracked files stay in place\n"
    );
    assert_eq!(
        branch_of(&w, &app),
        "feature/x",
        "a dry run changes nothing"
    );
    assert!(w.log_lines().is_empty());

    let r = w.wt(&["main", "--apply", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["result"]["applied"], true);
    let rows = v["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "the repo that was on main is not listed");
    assert_eq!(rows[0]["repo"], "app");
    assert_eq!(rows[0]["was"], "feature/x");
    assert_eq!(rows[0]["now"], "main");
    assert_eq!(rows[0]["action"], "switched");
    let dest = w.worktrees.join("app/feature-x");
    assert_eq!(rows[0]["worktree"], dest.to_str().unwrap());
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &dest), "feature/x");
    assert!(dest.join("work.txt").is_file());
    assert!(
        app.join("scratch.tmp").is_file(),
        "untracked files stay in the parent"
    );
    assert_eq!(branch_of(&w, &other), "main");
    // The log records what the parent was on
    let log = w.log_lines();
    let main_event = log.iter().find(|l| l["event"] == "main").unwrap();
    assert_eq!(main_event["was"], "feature/x");
    assert!(log
        .iter()
        .any(|l| l["event"] == "new" && l["branch"] == "feature/x"));
}

#[test]
fn m8_a_branch_without_commits_of_its_own_gets_no_worktree() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "empty-branch"]);
    let r = w.wt(&["main", "app", "--apply"]);
    r.ok();
    assert_eq!(r.stdout, "  app                    empty-branch → main\n");
    assert_eq!(branch_of(&w, &app), "main");
    assert!(!w.worktrees.join("app").exists());
    assert!(
        w.try_git(
            &app,
            &["rev-parse", "--verify", "-q", "refs/heads/empty-branch"]
        )
        .0,
        "the branch is kept"
    );
}

#[test]
fn m6_tracked_changes_mean_hands_off() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    std::fs::write(app.join("README.md"), "changed\n").unwrap();
    let r = w.wt(&["main", "--apply", "--json"]);
    r.ok();
    let row = &r.json()["result"]["rows"][0];
    assert_eq!(row["action"], "left_alone");
    assert_eq!(row["why"], "1 uncommitted changes");
    assert_eq!(branch_of(&w, &app), "feature/x");
    let r = w.wt(&["main"]);
    assert_eq!(
        r.stdout,
        "  app                    on feature/x, 1 uncommitted changes → left alone\n"
    );
}

#[test]
fn m5_a_promoted_parent_is_reported_and_never_touched() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    // the marker `wt promote` (and v1) leaves behind
    std::fs::write(
        w.state.join("promoted-app.json"),
        r#"{"branch": "feature/x", "worktree": null, "main": "main", "at": "2026-01-01T00:00:00"}"#,
    )
    .unwrap();
    let r = w.wt(&["main", "--apply"]);
    r.ok();
    assert_eq!(
        r.stdout,
        "  app                    promoted feature/x  → wt demote app\n"
    );
    assert_eq!(branch_of(&w, &app), "feature/x");
}

#[test]
fn m9_a_worktree_that_holds_the_default_branch_is_detached_first() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    let holder = w.worktrees.join("app/holder");
    std::fs::create_dir_all(holder.parent().unwrap()).unwrap();
    w.git(
        &app,
        &["worktree", "add", "-q", holder.to_str().unwrap(), "main"],
    );
    let r = w.wt(&["main", "app", "--apply"]);
    r.ok();
    assert!(
        r.stdout
            .contains("; detached worktrees/app/holder, which had main checked out"),
        "{}",
        r.stdout
    );
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(
        branch_of(&w, &holder),
        "",
        "the holder is on a detached HEAD"
    );
    assert!(
        holder.join("README.md").is_file(),
        "its files stay as they are"
    );
}

#[test]
fn m9_a_failed_switch_puts_the_holder_back_and_exits_1() {
    let w = World::new();
    let app = w.repo("app");
    w.commit(&app, "conflict.txt", "tracked on main\n");
    // a side branch without that file, and an untracked file of the same name in the parent:
    // git refuses to switch back to main because it would overwrite the untracked file
    w.git(&app, &["switch", "-q", "-c", "side"]);
    w.git(&app, &["rm", "-q", "conflict.txt"]);
    w.git(&app, &["commit", "-q", "-m", "drop the file"]);
    std::fs::write(
        app.join("conflict.txt"),
        "untracked, would be overwritten\n",
    )
    .unwrap();
    let holder = w.worktrees.join("app/holder");
    std::fs::create_dir_all(holder.parent().unwrap()).unwrap();
    w.git(
        &app,
        &["worktree", "add", "-q", holder.to_str().unwrap(), "main"],
    );

    let r = w.wt(&["main", "app", "--apply", "--json"]);
    assert_eq!(
        r.code, 1,
        "a failed row is a failure of the command: {}",
        r.stdout
    );
    let v = r.json();
    assert_eq!(v["ok"], false);
    let row = &v["result"]["rows"][0];
    assert_eq!(row["action"], "failed");
    assert_eq!(row["now"], "side");
    assert_eq!(branch_of(&w, &app), "side", "the parent stays where it was");
    assert_eq!(
        branch_of(&w, &holder),
        "main",
        "the holder is back on the default branch"
    );
    assert_eq!(
        std::fs::read_to_string(app.join("conflict.txt")).unwrap(),
        "untracked, would be overwritten\n"
    );
    assert!(
        !w.log_lines().iter().any(|l| l["event"] == "main"),
        "nothing is logged for a switch that did not happen"
    );
    let human = w.wt(&["main", "app", "--apply"]);
    assert_eq!(human.code, 1);
    assert!(
        human
            .stdout
            .starts_with("  app                    could not switch to main: "),
        "{}",
        human.stdout
    );
}

#[test]
fn m10_a_detached_parent_with_commits_on_no_branch_is_left_alone() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "--detach"]);
    // detached at a commit that main contains: fine to switch
    let r = w.wt(&["main", "app"]);
    assert_eq!(
        r.stdout,
        "  app                    on detached HEAD → would switch to main\n"
    );
    // now a commit that is on no branch
    let lost = w.commit(&app, "orphan.txt", "x\n");
    let r = w.wt(&["main", "app", "--apply", "--json"]);
    r.ok();
    let row = &r.json()["result"]["rows"][0];
    assert_eq!(row["action"], "left_alone");
    assert!(
        row["why"].as_str().unwrap().contains("on no branch"),
        "{row}"
    );
    assert_eq!(
        w.git(&app, &["rev-parse", "HEAD"]),
        lost,
        "v1 would have switched and left this to the reflog"
    );
}

#[test]
fn m4_m12_pull_fast_forwards_and_a_dry_run_says_so() {
    let w = World::new();
    let (origin, app) = w.cloned_repo("app", "main");
    let newer = w.push_to_origin(&origin, "main", "newer.txt");
    let before = w.git(&app, &["rev-parse", "HEAD"]);
    // v1 did nothing for --pull without --apply
    let r = w.wt(&["main", "--pull"]);
    r.ok();
    assert_eq!(
        r.stdout,
        "  app                    on main → would fetch and fast-forward to origin/main\n"
    );
    assert_eq!(w.git(&app, &["rev-parse", "HEAD"]), before);
    // offline: no fetch
    let r = w.wt(&["main", "--pull", "--apply", "--offline"]);
    assert!(
        r.stdout.contains("not fast-forwarded (offline)"),
        "{}",
        r.stdout
    );
    assert_eq!(w.git(&app, &["rev-parse", "HEAD"]), before);
    // The remote is a local path, not a known host: it is still fast-forwarded
    let r = w.wt(&["main", "--pull", "--apply"]);
    r.ok();
    assert!(
        r.stdout.contains("on main; fast-forwarded "),
        "{}",
        r.stdout
    );
    assert_eq!(w.git(&app, &["rev-parse", "HEAD"]), newer);
    // nothing to do: silent
    assert_eq!(w.wt(&["main", "--pull", "--apply"]).stdout, "");
    // switch and pull in one go
    w.git(&app, &["switch", "-q", "-c", "side"]);
    let newest = w.push_to_origin(&origin, "main", "newest.txt");
    let r = w.wt(&["main", "app", "--pull", "--apply"]);
    assert!(
        r.stdout.contains("side → main; fast-forwarded "),
        "{}",
        r.stdout
    );
    assert_eq!(w.git(&app, &["rev-parse", "HEAD"]), newest);
}

#[test]
fn m14_pr_state_decides_whether_the_branch_gets_a_worktree() {
    let mut w = World::new();
    let app = w.repo("app");
    // a host that is never contacted: the fake gh answers, and git may only use file://
    w.git(
        &app,
        &[
            "remote",
            "add",
            "origin",
            "https://git.example.test/example-org/example-repo.git",
        ],
    );
    w.set("pr", "lookup = \"gh\"\nhosts = [\"git.example.test\"]");
    w.git(&app, &["switch", "-q", "-c", "feature/merged"]);
    w.commit(&app, "work.txt", "x\n");
    let calls = w.root.join("gh.calls");
    w.fake_program(
        "gh",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\necho '[{{\"number\": 12, \"state\": \"MERGED\", \"headRefName\": \"feature/merged\", \"headRefOid\": \"abc\"}}]'\n",
            calls.display()
        ),
    );
    // a merged PR: the branch has commits main lacks, but it is not "open", so no worktree
    let r = w.wt(&["main", "app"]);
    assert_eq!(
        r.stdout,
        "  app                    on feature/merged (PR #12 merged) → would switch to main\n"
    );
    let called = std::fs::read_to_string(&calls).unwrap();
    assert!(called.contains("pr list -R git.example.test/example-org/example-repo --author @me --state all --limit 600 --json number,state,headRefName,headRefOid"), "{called}");
    // cached: a second run inside the time-to-live does not call gh again
    w.wt(&["main", "app"]).ok();
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    assert!(w
        .state
        .join("prs/git.example.test__example-org__example-repo.json")
        .is_file());
    // With the lookup off, only the commit rule applies
    w.set("pr", "lookup = \"off\"");
    let r = w.wt(&["main", "app"]);
    assert_eq!(r.stdout, "  app                    on feature/merged → would switch to main and open feature/merged as a worktree\n");
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "gh was not called"
    );
}

#[test]
fn h8_default_branch_detection_order_and_override() {
    let mut w = World::new();
    // remote HEAD wins
    let (_o, trunk) = w.cloned_repo("trunky", "trunk");
    w.git(&trunk, &["switch", "-q", "-c", "side"]);
    // no remote: local main, then local master, then the fallback
    let master = w.repos.join("mastery");
    std::fs::create_dir_all(&master).unwrap();
    w.git(&master, &["init", "-q", "-b", "master", "."]);
    w.commit(&master, "a", "a");
    w.git(&master, &["switch", "-q", "-c", "side"]);
    let r = w.wt(&["main"]);
    r.ok();
    assert_eq!(
        r.stdout,
        "  mastery                on side → would switch to master\n  trunky                 on side → would switch to trunk\n"
    );
    // a per-repo override
    w.git(&master, &["branch", "develop"]);
    w.set("repo.mastery", "default_branch = \"develop\"");
    assert!(w
        .wt(&["main", "mastery"])
        .stdout
        .contains("would switch to develop"));
    // the configured order
    w.set("repo.mastery", "guard = true");
    w.set(
        "default_branch",
        "order = [\"local:develop\", \"remote-head\"]\nfallback = \"nothing\"",
    );
    let out = w.wt(&["main"]).stdout;
    assert!(
        out.contains("mastery                on side → would switch to develop"),
        "{out}"
    );
    assert!(
        out.contains("trunky                 on side → would switch to trunk"),
        "{out}"
    );
}

#[test]
fn h4_parents_are_found_by_depth_sorted_without_case_and_excludes_are_skipped() {
    let mut w = World::new();
    for (path, _) in [("beta", 0), ("Alpha", 0), ("group/inner", 0), ("skipme", 0)] {
        let r = w.repo_at(&w.repos.join(path));
        w.git(&r, &["switch", "-q", "-c", "side"]);
    }
    // a folder that is not a repository, and one below the worktrees root, are not parents
    std::fs::create_dir_all(w.repos.join("not-a-repo/sub")).unwrap();
    let out = w.wt(&["main"]).ok().stdout.clone();
    let names: Vec<&str> = out
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(
        names,
        ["Alpha", "beta", "skipme"],
        "depth 1 by default, sorted without case"
    );
    w.set("repos", "max_depth = 2\nexclude = [\"skipme\"]");
    let out = w.wt(&["main"]).ok().stdout.clone();
    let names: Vec<&str> = out
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(names, ["Alpha", "beta", "inner"]);
    // an excluded folder is not a parent for mutating commands either
    assert_eq!(
        w.wt(&["new", w.repos.join("skipme").to_str().unwrap(), "x"])
            .code,
        5
    );
}

#[test]
fn h4_a_missing_repos_root_is_an_error_not_a_crash() {
    let w = World::new();
    let gone = w.root.join("no-such-folder/repos");
    let r = w.wt_env(
        &w.root,
        &["ls", "--json"],
        &[
            ("WT_REPOS_DIR", gone.to_str().unwrap()),
            (
                "WT_ROOT",
                w.root.join("no-such-folder/wt").to_str().unwrap(),
            ),
        ],
        None,
    );
    assert_eq!(r.code, 6, "{}", r.stderr);
    assert_eq!(err_code(&r), "not_found");
    assert!(r.stderr.contains("does not exist"), "{}", r.stderr);
}

// ── config ───────────────────────────────────────────────────────────────────────

#[test]
fn e8_config_missing_roots_exit_8_with_a_hint() {
    let w = World::new();
    std::fs::write(&w.config_file, "[pr]\nlookup = \"off\"\n").unwrap();
    for args in [
        &["ls"][..],
        &["new", "app", "x"],
        &["main"],
        &["path", "app", "x"],
    ] {
        let r = w.wt_env(
            &w.root,
            args,
            &[("WT_STATE", w.state.to_str().unwrap())],
            None,
        );
        assert_eq!(r.code, 8, "{args:?}: {}", r.stderr);
        assert!(r.stderr.contains("wt config init"), "{}", r.stderr);
    }
    // the v1 variables are enough
    w.repo("app");
    let r = w.wt_env(
        &w.root,
        &["new", "app", "x"],
        &[
            ("WT_STATE", w.state.to_str().unwrap()),
            ("WT_REPOS_DIR", w.repos.to_str().unwrap()),
            ("WT_ROOT", w.worktrees.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(r.ok().path(), w.worktrees.join("app/x"));
}

#[test]
fn config_errors_exit_8() {
    let mut w = World::new();
    w.repo("app");
    w.set("guard", "enabeld = true");
    let r = w.wt(&["ls", "--json"]);
    assert_eq!(r.code, 8);
    assert_eq!(err_code(&r), "config");
    assert!(r.stderr.contains("enabeld"), "{}", r.stderr);
    w.set("guard", "enabled = true");
    w.wt(&["ls"]).ok();
    // A non-numeric WT_RECENT_HOURS crashed v1 at import
    let r = w.wt_env(&w.root, &["ls"], &[("WT_RECENT_HOURS", "soon")], None);
    assert_eq!(r.code, 8);
}

#[test]
fn s4_6_the_sandbox_interlock_refuses_roots_outside_it() {
    let w = World::new();
    let other = tempfile::tempdir().unwrap();
    let o = std::fs::canonicalize(other.path()).unwrap();
    let r = w.wt_env(
        &w.root,
        &["ls"],
        &[("WT_REPOS_DIR", o.to_str().unwrap())],
        None,
    );
    assert_eq!(r.code, 8);
    assert!(
        r.stderr.contains("WT_SANDBOX") && r.stderr.contains("roots.repos"),
        "{}",
        r.stderr
    );
    let r = w.wt_env(
        &w.root,
        &["new", "app", "x"],
        &[("HOME", o.to_str().unwrap())],
        None,
    );
    assert_eq!(r.code, 8);
    assert!(r.stderr.contains("HOME"), "{}", r.stderr);
}

#[test]
fn config_subcommands() {
    let w = World::new();
    let r = w.wt(&["config", "path"]);
    assert_eq!(r.ok().stdout, format!("{}\n", w.config_file.display()));
    let r = w.wt(&["config", "check"]);
    assert!(r.ok().stdout.starts_with("ok: repos "), "{}", r.stdout);
    let r = w.wt_env(
        &w.root,
        &["config", "show", "--json"],
        &[("WT_REMOTE", "upstream")],
        None,
    );
    let v = r.ok().json();
    let values = &v["result"]["values"];
    assert_eq!(values["roots.repos"]["value"], w.repos.to_str().unwrap());
    assert_eq!(values["roots.repos"]["source"], "file");
    assert_eq!(values["default_branch.remote"]["value"], "upstream");
    assert_eq!(values["default_branch.remote"]["source"], "env:WT_REMOTE");
    assert_eq!(values["clean.recent_hours"]["source"], "default");
    assert_eq!(values["pr.lookup"]["value"], "off");
    let text = w.wt(&["config", "show"]).stdout;
    assert!(text.contains("guard.deadline_ms = 50  (default)"), "{text}");
    // init never overwrites
    let r = w.wt(&["config", "init", "--json"]);
    assert_eq!(r.code, 7);
    // init writes the example where there is no file; the example itself has placeholder roots
    let fresh = w.root.join("fresh/config.toml");
    let r = w.wt_env(
        &w.root,
        &["config", "init"],
        &[("WT_CONFIG", fresh.to_str().unwrap())],
        None,
    );
    assert_eq!(r.ok().stdout, format!("{}\n", fresh.display()));
    let written = std::fs::read_to_string(&fresh).unwrap();
    assert!(written.contains("repos     = \"~/src\""));
    assert!(
        !written.contains("/Users/"),
        "nothing personal in the example"
    );
    std::fs::create_dir_all(w.home.join("src/worktrees")).unwrap();
    let r = w.wt_env(
        &w.root,
        &["config", "check"],
        &[
            ("WT_CONFIG", fresh.to_str().unwrap()),
            ("WT_STATE", w.state.to_str().unwrap()),
        ],
        None,
    );
    assert!(r.ok().stdout.contains("home/src"), "{}", r.stdout);
}

// ── safety ───────────────────────────────────────────────────────────────────────

fn source_files() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().map(|x| x == "rs").unwrap_or(false) {
                out.push((
                    p.display().to_string(),
                    std::fs::read_to_string(&p).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out
}

#[test]
fn the_source_has_no_recursive_delete() {
    // wt never deletes a folder tree itself. The only deletion of content is
    // `git worktree remove`. The needles are split so this file would not match itself.
    let mut hits = Vec::new();
    for (file, text) in source_files() {
        for needle in [concat!("remove_dir", "_all"), concat!("rm", " -rf")] {
            if text.contains(needle) {
                hits.push(format!("{file}: {needle}"));
            }
        }
        // A single file is deleted in one place only: wt's own files in its state folder.
        if text.contains(concat!("remove", "_file")) && !file.ends_with("src/state.rs") {
            hits.push(format!("{file}: deletes a file"));
        }
        // An empty folder is removed in one place only: the tidy step of `clean`.
        if text.contains(concat!("remove", "_dir(")) && !file.ends_with("src/ops/clean.rs") {
            hits.push(format!("{file}: removes a folder"));
        }
    }
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn only_one_function_removes_a_worktree() {
    // `git worktree remove` is run from git/worktree.rs and nowhere else. That
    // function takes a `RemovalTicket`, whose fields are private to safety.rs, so the compiler
    // keeps every other module from building one. No code passes the double force that would
    // remove a locked worktree.
    let mut callers = Vec::new();
    for (file, text) in source_files() {
        let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.contains(concat!(
            "OsStr::new(\"worktree\"), OsStr::new(\"rem",
            "ove\")"
        )) || flat.contains(concat!("\"worktree\", \"rem", "ove\""))
        {
            callers.push(file.clone());
        }
        assert!(
            !flat.contains(concat!("\"-f\", \"", "-f\""))
                && !flat.contains(concat!("\"--force\", \"--", "force\"")),
            "{file}: double force"
        );
    }
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert!(callers[0].ends_with("src/git/worktree.rs"), "{callers:?}");
}

#[test]
fn git_environment_of_the_caller_cannot_redirect_wt() {
    // Started from a git hook, GIT_DIR points at some other repository. wt must still act on
    // the repo it was asked about.
    let w = World::new();
    let app = w.repo("app");
    let other = w.repo("other");
    let r = w.wt_env(
        &w.root,
        &["new", "app", "feature/x"],
        &[
            ("GIT_DIR", other.join(".git").to_str().unwrap()),
            ("GIT_WORK_TREE", other.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(r.ok().path(), w.worktrees.join("app/feature-x"));
    assert!(
        w.try_git(
            &app,
            &["rev-parse", "--verify", "-q", "refs/heads/feature/x"]
        )
        .0
    );
    assert!(
        !w.try_git(
            &other,
            &["rev-parse", "--verify", "-q", "refs/heads/feature/x"]
        )
        .0
    );
}

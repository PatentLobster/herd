//! `wt rm` against temporary repositories. The v1 defect was that `rm` checked
//! nothing about use; every test here that expects a refusal also checks that the worktree is
//! still there afterwards.

mod common;

use common::World;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A world where nothing counts as "recent", so soft signals stay out of the way.
fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn new(w: &World, repo: &str, branch: &str) -> PathBuf {
    w.wt(&["new", repo, branch]).ok().path()
}

fn err(run: &common::Run) -> Value {
    run.json()["error"].clone()
}

fn branch_exists(w: &World, repo: &Path, branch: &str) -> bool {
    w.try_git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ],
    )
    .0
}

fn registered(w: &World, repo: &Path, path: &Path) -> bool {
    w.git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .any(|l| l == format!("worktree {}", path.display()))
}

#[test]
fn r1_r9_r10_r11_a_clean_worktree_is_removed_and_its_branch_kept() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/ACME-123");
    let head = w.commit(&made, "work.txt", "done\n");
    let r = w.wt(&["rm", "app", "feature/ACME-123"]);
    r.ok();
    assert_eq!(r.stdout, "", "nothing on stdout");
    assert_eq!(
        r.stderr,
        format!(
            "removed {} (branch feature/ACME-123 kept)\n",
            made.display()
        )
    );
    assert!(!made.exists());
    assert!(!registered(&w, &app, &made));
    assert!(
        branch_exists(&w, &app, "feature/ACME-123"),
        "the branch is kept"
    );
    assert_eq!(w.git(&app, &["rev-parse", "feature/ACME-123"]), head);
    let log = w.log_lines();
    let ev = log.last().unwrap();
    assert_eq!(ev["event"], "remove");
    assert_eq!(ev["repo"], "app");
    assert_eq!(ev["path"], made.to_str().unwrap());
    assert_eq!(ev["branch"], "feature/ACME-123");
    assert_eq!(ev["head"], head.as_str());
    assert_eq!(ev["forced"], false);
    assert!(ev.get("reason").is_none());

    // by path, by slug, and with --json
    let by_path = new(&w, "app", "feature/by-path");
    w.wt(&["rm", by_path.to_str().unwrap()]).ok();
    assert!(!by_path.exists());
    let by_slug = new(&w, "app", "feature/by-slug");
    let r = w.wt(&["rm", "app", "feature-by-slug", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "rm");
    let res = &v["result"];
    assert_eq!(res["path"], by_slug.to_str().unwrap());
    assert_eq!(res["branch"], "feature/by-slug");
    assert_eq!(res["branch_kept"], true);
    assert_eq!(res["forced"], false);
    assert_eq!(res["rescue_ref"], Value::Null);
    assert_eq!(res["removed"], true);
    assert!(!by_slug.exists());
    // No match
    let r = w.wt(&["rm", "app", "nope", "--json"]);
    assert_eq!(r.code, 6);
    assert_eq!(err(&r)["code"], "not_found");
    assert_eq!(r.stderr, "wt: no such worktree\n");
}

#[test]
fn r2_a_process_running_inside_the_worktree_blocks_rm() {
    // The v1 defect: `rm` passed an empty holder list and removed a worktree in use.
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/in-use");
    std::fs::create_dir_all(made.join("sub")).unwrap();
    w.git(&made, &["add", "-A"]);
    let mut helper = w.sleeper(&made.join("sub"));
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = w.wt(&["rm", "app", "feature/in-use", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    let e = err(&r);
    assert_eq!(e["code"], "in_use");
    assert_eq!(e["exit"], 4);
    assert_eq!(e["holders"][0]["kind"], "cwd");
    assert_eq!(e["holders"][0]["strength"], "hard");
    assert_eq!(e["holders"][0]["pid"], helper.pid());
    assert!(
        r.stderr
            .contains(&format!("is in use by sleep:{}", helper.pid())),
        "{}",
        r.stderr
    );
    assert!(made.is_dir(), "the worktree is still there");
    assert!(registered(&w, &app, &made));
    assert!(w.log_lines().iter().all(|l| l["event"] != "remove"));
    // the same through the path form and through a dry run
    assert_eq!(w.wt(&["rm", made.to_str().unwrap()]).code, 4);
    assert_eq!(w.wt(&["rm", "app", "feature/in-use", "--dry-run"]).code, 4);
    assert!(made.is_dir());

    helper.stop();
    w.wt(&["rm", "app", "feature/in-use"]).ok();
    assert!(!made.exists());
}

#[test]
fn r2_a_command_line_a_session_and_a_config_file_also_hold_a_worktree() {
    let mut w = old_world();
    w.repo("app");
    // a process whose command line names a file inside the worktree
    let named = new(&w, "app", "feature/named-on-a-command-line");
    let mut tail = common::Helper(
        std::process::Command::new("/usr/bin/tail")
            .args(["-f", named.join("README.md").to_str().unwrap()])
            .current_dir(&w.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = w.wt(&["rm", "app", "feature/named-on-a-command-line", "--json"]);
    assert_eq!(r.code, 4);
    assert_eq!(err(&r)["holders"][0]["kind"], "process");
    assert!(named.is_dir());
    tail.stop();

    // a live harness session whose recorded folder is the worktree
    let sess = new(&w, "app", "feature/session-inside");
    let live = w.sleeper(&w.root);
    let dir = w.home.join(".claude/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("s1.json"),
        json!({"pid": live.pid(), "sessionId": "0f0f0f0f-aaaa", "cwd": sess, "name": "planner"})
            .to_string(),
    )
    .unwrap();
    let r = w.wt(&["rm", "app", "feature/session-inside", "--json"]);
    assert_eq!(r.code, 4);
    let e = err(&r);
    assert_eq!(e["holders"][0]["kind"], "session");
    assert_eq!(e["holders"][0]["label"], "claude:planner");
    assert!(sess.is_dir());
    drop(live);

    // a shell startup file that runs something from the worktree
    let conf = new(&w, "app", "feature/named-in-a-config");
    std::fs::write(
        w.home.join(".zshrc"),
        format!("alias serve='cd {} && make serve'\n", conf.display()),
    )
    .unwrap();
    let r = w.wt(&["rm", "app", "feature/named-in-a-config", "--json"]);
    assert_eq!(r.code, 4);
    assert_eq!(err(&r)["holders"][0]["kind"], "config");
    assert!(conf.is_dir());
    // the checks can be switched off one by one; then the same worktree goes
    std::fs::write(w.home.join(".zshrc"), "").unwrap();
    w.set("in_use", "crontab = false");
    w.wt(&["rm", "app", "feature/named-in-a-config"]).ok();
    assert!(!conf.exists());
}

#[test]
fn r3_soft_signals_warn_by_default_and_block_when_asked() {
    let mut w = World::new(); // recent_hours = 24: a fresh worktree counts as recently touched
    w.repo("app");
    let a = new(&w, "app", "soft/strict");
    let r = w.wt(&["rm", "app", "soft/strict", "--strict", "--json"]);
    assert_eq!(r.code, 4);
    assert_eq!(err(&r)["code"], "in_use");
    assert!(r.stderr.contains("touched 0.0h ago"), "{}", r.stderr);
    assert!(a.is_dir());
    // the config switch does the same as --strict
    w.set("rm", "soft_signals = \"block\"");
    assert_eq!(w.wt(&["rm", "app", "soft/strict"]).code, 4);
    assert!(a.is_dir());
    // default: a warning, and the worktree goes
    w.set("rm", "soft_signals = \"warn\"");
    let r = w.wt(&["rm", "app", "soft/strict", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["warnings"][0]["code"], "recent");
    assert!(v["warnings"][0]["message"]
        .as_str()
        .unwrap()
        .contains("touched 0.0h ago"));
    assert!(!a.exists());
}

#[test]
fn r4_a_dirty_worktree_is_not_removed_without_force() {
    let w = old_world();
    let app = w.repo("app");
    std::fs::write(app.join(".gitignore"), ".env\nnode_modules/\n").unwrap();
    w.git(&app, &["add", ".gitignore"]);
    w.git(&app, &["commit", "-q", "-m", "ignore"]);

    let tracked = new(&w, "app", "dirty/tracked");
    std::fs::write(tracked.join("README.md"), "changed\n").unwrap();
    let untracked = new(&w, "app", "dirty/untracked");
    std::fs::write(untracked.join("notes.md"), "notes\n").unwrap();
    let ignored = new(&w, "app", "dirty/ignored");
    std::fs::write(ignored.join(".env"), "SECRET=1\n").unwrap();
    let detached = new(&w, "app", "dirty/detached");
    w.git(&detached, &["switch", "-q", "--detach"]);
    w.commit(&detached, "lost.txt", "on no branch\n");
    // regenerable ignored files alone do not count as unsaved
    let regen = new(&w, "app", "clean/regenerable");
    std::fs::create_dir_all(regen.join("node_modules/x")).unwrap();
    std::fs::write(regen.join("node_modules/x/index.js"), "x\n").unwrap();

    for (key, path, text) in [
        ("dirty/tracked", &tracked, "1 changed"),
        ("dirty/untracked", &untracked, "1 untracked"),
        ("dirty/ignored", &ignored, "ignored: .env"),
        ("dirty-detached", &detached, "detached commits on no branch"),
    ] {
        let r = w.wt(&["rm", "app", key, "--json"]);
        assert_eq!(r.code, 3, "{key}: {}", r.stderr);
        let e = err(&r);
        assert_eq!(e["code"], "unsaved", "{key}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains(&format!("has unsaved work ({text})")),
            "{key}: {e}"
        );
        assert!(e["hint"].as_str().unwrap().contains("--force --reason"));
        assert!(path.is_dir(), "{key} is still there");
    }
    assert_eq!(
        std::fs::read_to_string(ignored.join(".env")).unwrap(),
        "SECRET=1\n"
    );
    w.wt(&["rm", "app", "clean/regenerable"]).ok();
    assert!(!regen.exists());
    assert!(
        w.log_lines()
            .iter()
            .filter(|l| l["event"] == "remove")
            .count()
            == 1
    );
}

#[test]
fn r6_force_needs_a_reason_takes_a_snapshot_and_logs_both() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/half-done");
    w.commit(&made, "committed.txt", "kept by the branch\n");
    std::fs::write(made.join("README.md"), "an uncommitted change\n").unwrap();
    std::fs::write(made.join("draft.md"), "an untracked draft\n").unwrap();

    // --force alone is a usage error and removes nothing
    let r = w.wt(&["rm", "app", "feature/half-done", "--force"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("--force needs --reason"), "{}", r.stderr);
    assert!(made.join("draft.md").is_file());

    let r = w.wt(&[
        "rm",
        "app",
        "feature/half-done",
        "--force",
        "--reason",
        "superseded by another branch",
        "--json",
    ]);
    r.ok();
    assert!(!made.exists());
    let v = r.json();
    let res = &v["result"];
    assert_eq!(res["forced"], true);
    assert_eq!(res["reason"], "superseded by another branch");
    assert_eq!(res["overrode"], json!(["unsaved"]));
    let rescue = res["rescue_ref"].as_str().unwrap().to_string();
    assert!(
        rescue.starts_with("refs/wt/rescue/") && rescue.ends_with("-feature-half-done"),
        "{rescue}"
    );
    // The rescue ref holds the uncommitted change and the untracked file, on top of HEAD.
    assert_eq!(
        w.git(&app, &["show", &format!("{rescue}:README.md")]),
        "an uncommitted change"
    );
    assert_eq!(
        w.git(&app, &["show", &format!("{rescue}:draft.md")]),
        "an untracked draft"
    );
    assert_eq!(
        w.git(&app, &["rev-parse", &format!("{rescue}^")]),
        w.git(&app, &["rev-parse", "feature/half-done"])
    );
    // the shared stash list was not touched
    assert_eq!(w.git(&app, &["stash", "list"]), "");
    assert!(branch_exists(&w, &app, "feature/half-done"));
    let log = w.log_lines();
    let rm = log.iter().find(|l| l["event"] == "remove").unwrap();
    assert_eq!(rm["forced"], true);
    assert_eq!(rm["reason"], "superseded by another branch");
    assert_eq!(rm["overrode"], json!(["unsaved"]));
    assert_eq!(rm["rescue_ref"], rescue.as_str());
    let rescue_ev = log.iter().find(|l| l["event"] == "rescue").unwrap();
    assert_eq!(rescue_ev["ref"], rescue.as_str());
    // no scratch index is left behind
    let tmp = w.state.join("tmp");
    assert!(!tmp.exists() || std::fs::read_dir(&tmp).unwrap().next().is_none());
}

#[test]
fn r6_forced_removal_keeps_commits_that_were_on_no_branch_and_names_lost_ignored_files() {
    let w = old_world();
    let app = w.repo("app");
    std::fs::write(app.join(".gitignore"), ".env\n").unwrap();
    w.git(&app, &["add", ".gitignore"]);
    w.git(&app, &["commit", "-q", "-m", "ignore"]);
    let made = new(&w, "app", "feature/detached");
    w.git(&made, &["switch", "-q", "--detach"]);
    let lost = w.commit(&made, "lost.txt", "on no branch\n");
    std::fs::write(made.join(".env"), "SECRET=1\n").unwrap();
    let r = w.wt(&[
        "rm",
        made.to_str().unwrap(),
        "--force",
        "--reason",
        "experiment is over",
        "--json",
    ]);
    r.ok();
    assert!(!made.exists());
    let v = r.json();
    assert_eq!(v["result"]["overrode"], json!(["ignored", "unreachable"]));
    let rescue = v["result"]["rescue_ref"].as_str().unwrap();
    assert_eq!(w.git(&app, &["rev-parse", rescue]), lost);
    assert!(
        r.stderr.contains("ignored files deleted with it: .env"),
        "{}",
        r.stderr
    );
    let rm = w
        .log_lines()
        .into_iter()
        .find(|l| l["event"] == "remove")
        .unwrap();
    assert_eq!(rm["ignored_lost"], json!([".env"]));
}

#[test]
fn r6_force_overrides_a_holder_but_never_the_root_gate_a_lock_or_an_unknown() {
    let w = old_world();
    let app = w.repo("app");
    let forced = ["--force", "--reason", "test"];

    // in use: overridden
    let used = new(&w, "app", "feature/used");
    let helper = w.sleeper(&used);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(w.wt(&["rm", "app", "feature/used"]).code, 4);
    let r = w.wt(&[&["rm", "app", "feature/used", "--json"], &forced[..]].concat());
    r.ok();
    assert_eq!(r.json()["result"]["overrode"], json!(["in_use"]));
    assert!(!used.exists());
    drop(helper);

    // a live lock: never
    let locked = new(&w, "app", "feature/locked");
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            "kept on purpose",
            locked.to_str().unwrap(),
        ],
    );
    for args in [
        vec!["rm", "app", "feature/locked", "--json"],
        [&["rm", "app", "feature/locked", "--json"], &forced[..]].concat(),
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 4, "{args:?}");
        let e = err(&r);
        assert_eq!(e["code"], "locked", "its own code");
        assert!(e["message"]
            .as_str()
            .unwrap()
            .contains("is locked: kept on purpose"));
        assert!(e["hint"].as_str().unwrap().contains("worktree unlock"));
        assert!(locked.is_dir());
    }

    // a fact that cannot be read: never. A git that fails for `status`.
    let unknown = new(&w, "app", "feature/unknown");
    w.spy_git("status");
    for args in [
        vec!["rm", "app", "feature/unknown", "--json"],
        [&["rm", "app", "feature/unknown", "--json"], &forced[..]].concat(),
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 9, "{args:?}: {}", r.stderr);
        let e = err(&r);
        assert_eq!(e["code"], "unverified");
        assert_eq!(e["unknown"], json!(["status"]));
        assert!(unknown.is_dir());
    }
}

#[test]
fn r7_c11_a_stale_lock_is_released_and_logged() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/stale-lock");
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            "agent session (pid 99999999)",
            made.to_str().unwrap(),
        ],
    );
    let r = w.wt(&["rm", "app", "feature/stale-lock", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["unlocked"], true);
    assert!(!made.exists());
    let log = w.log_lines();
    let unlock = log.iter().find(|l| l["event"] == "unlock").unwrap();
    assert_eq!(unlock["path"], made.to_str().unwrap());
}

#[test]
fn k10_a_hand_written_lock_reason_is_never_read_as_a_dead_process() {
    // v1's rule searched any reason for "pid" or "process" followed by a number. A note such
    // as "long process 3 of 5, keep" then names process 3, which is not running, and the lock
    // the owner set on purpose would be released. Only a reason in the configured form
    // (by default: ends in "(pid N)") can be stale.
    let w = old_world();
    let app = w.repo("app");
    for (i, reason) in [
        "long process 3 of 5, keep",
        "process: 99999999",
        "pid 99999999",
        "PID=99999999",
        "keep (pid 99999999) until the release is out",
    ]
    .iter()
    .enumerate()
    {
        let branch = format!("feature/noted-{i}");
        let made = new(&w, "app", &branch);
        w.git(
            &app,
            &[
                "worktree",
                "lock",
                "--reason",
                reason,
                made.to_str().unwrap(),
            ],
        );
        let forced = [
            "rm", "app", &branch, "--json", "--force", "--reason", "test",
        ];
        for args in [&["rm", "app", branch.as_str(), "--json"][..], &forced[..]] {
            let r = w.wt(args);
            assert_eq!(r.code, 4, "{reason:?}: {}", r.stderr);
            let e = err(&r);
            assert_eq!(e["code"], "locked", "{reason:?}");
            assert!(
                e["message"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("is locked: {reason}")),
                "{e}"
            );
        }
        // clean keeps it, and says why
        let r = w.wt(&["clean", "--apply", "--json"]);
        r.ok();
        let v = r.json();
        let row = v["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == made.to_str().unwrap())
            .unwrap();
        assert_eq!(row["action"], "keep", "{reason:?}");
        assert_eq!(row["why"], format!("locked: {reason}"));
        assert_eq!(row["lock_stale"], false);
        assert!(made.is_dir(), "{reason:?}: still there");
        assert!(
            w.git(&app, &["worktree", "list", "--porcelain"])
                .contains(&format!("locked {reason}")),
            "{reason:?}: still locked"
        );
    }
    assert!(w.log_lines().iter().all(|l| l["event"] != "unlock"));
}

#[test]
fn stale_lock_patterns_are_a_config_key() {
    let mut w = old_world();
    let app = w.repo("app");
    let lock = |path: &Path, reason: &str| {
        w.git(
            &app,
            &[
                "worktree",
                "lock",
                "--reason",
                reason,
                path.to_str().unwrap(),
            ],
        );
    };
    let harness = new(&w, "app", "feature/harness-form");
    let runner = new(&w, "app", "feature/runner-form");
    lock(&harness, "agent session (pid 99999999)");
    lock(&runner, "runner-7 job 99999999");
    // this profile's own form replaces the default one
    w.set(
        "clean",
        "recent_hours = 0\nstale_lock_patterns = ['runner-\\d+ job (\\d+)']",
    );
    let r = w.wt(&["rm", "app", "feature/harness-form", "--json"]);
    assert_eq!(
        r.code, 4,
        "the default form is no longer stale: {}",
        r.stderr
    );
    let r = w.wt(&["rm", "app", "feature/runner-form", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["unlocked"], true);
    assert!(!runner.exists() && harness.is_dir());
    // no pattern at all: no lock is ever stale
    w.set("clean", "recent_hours = 0\nstale_lock_patterns = []");
    let r = w.wt(&["rm", "app", "feature/harness-form", "--json"]);
    assert_eq!(r.code, 4);
    assert_eq!(err(&r)["code"], "locked");
    // a pattern without a group for the process id is a config error
    w.set(
        "clean",
        "recent_hours = 0\nstale_lock_patterns = ['agent \\d+']",
    );
    let r = w.wt(&["rm", "app", "feature/harness-form", "--json"]);
    assert_eq!(r.code, 8, "{}", r.stderr);
    assert!(
        r.stderr.contains("clean.stale_lock_patterns"),
        "{}",
        r.stderr
    );
    assert!(harness.is_dir());
}

#[test]
fn rm_refuses_everything_outside_the_configured_roots_and_never_a_parent() {
    let w = old_world();
    let app = w.repo("app");
    let forced = ["--force", "--reason", "test"];

    // 1. a worktree of a managed repo that sits outside every root
    let outside = w.root.join("elsewhere/scratch");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "outside",
            outside.to_str().unwrap(),
        ],
    );
    for args in [
        vec!["rm", outside.to_str().unwrap(), "--json"],
        vec!["rm", "app", "outside", "--json"],
        [&["rm", "app", "outside", "--json"], &forced[..]].concat(),
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 5, "{args:?}: {}", r.stderr);
        assert_eq!(err(&r)["code"], "outside_roots");
        assert!(outside.join("README.md").is_file(), "{args:?}");
        assert!(registered(&w, &app, &outside));
    }

    // 2. the parent checkout itself, by path, plain and forced
    for args in [
        vec!["rm", app.to_str().unwrap(), "--json"],
        [&["rm", app.to_str().unwrap(), "--json"], &forced[..]].concat(),
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 5, "{args:?}: {}", r.stderr);
        assert_eq!(err(&r)["code"], "outside_roots");
        assert!(err(&r)["message"]
            .as_str()
            .unwrap()
            .contains("parent checkout"));
        assert!(app.join("README.md").is_file() && app.join(".git").is_dir());
    }
    // ... and a folder inside a worktree is not a worktree
    let made = new(&w, "app", "feature/x");
    std::fs::create_dir_all(made.join("sub")).unwrap();
    let r = w.wt(&["rm", made.join("sub").to_str().unwrap(), "--json"]);
    assert_eq!(r.code, 6);
    assert!(made.is_dir());

    // 3. a repository that is not under the repos root at all, with its own worktree
    let foreign = w.repo_at(&w.root.join("elsewhere/foreign"));
    let foreign_wt = w.root.join("elsewhere/foreign-wt");
    w.git(
        &foreign,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "x",
            foreign_wt.to_str().unwrap(),
        ],
    );
    for args in [
        vec!["rm", foreign_wt.to_str().unwrap(), "--json"],
        vec!["rm", foreign.to_str().unwrap(), "x", "--json"],
        [&["rm", foreign_wt.to_str().unwrap(), "--json"], &forced[..]].concat(),
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 5, "{args:?}: {}", r.stderr);
        assert!(foreign_wt.join("README.md").is_file());
    }
    assert!(w.log_lines().iter().all(|l| l["event"] != "remove"));
}

#[test]
fn rm_gate_details_nested_worktrees_strays_and_extra_roots() {
    let mut w = old_world();
    let app = w.repo("app");
    // a stray next to the parents is inside the repos root: wt may remove it
    let stray = w.repos.join(".strays/s1");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "stray",
            stray.to_str().unwrap(),
        ],
    );
    w.wt(&["rm", "app", "stray"]).ok();
    assert!(!stray.exists());

    // a worktree that contains another registered worktree is refused
    let outer = new(&w, "app", "outer");
    let inner = outer.join("nested");
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inner",
            inner.to_str().unwrap(),
        ],
    );
    let r = w.wt(&["rm", "app", "outer", "--force", "--reason", "x", "--json"]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(err(&r)["message"]
        .as_str()
        .unwrap()
        .contains("contains another worktree"));
    assert!(inner.join("README.md").is_file());

    // a folder listed in roots.extra becomes removable
    let extra = w.root.join("elsewhere/extra");
    std::fs::create_dir_all(&extra).unwrap();
    let in_extra = extra.join("e1");
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "e1",
            in_extra.to_str().unwrap(),
        ],
    );
    assert_eq!(w.wt(&["rm", "app", "e1"]).code, 5);
    let roots = format!(
        "repos = \"{}\"\nworktrees = \"{}\"\nstate = \"{}\"\nextra = [\"{}\"]",
        w.repos.display(),
        w.worktrees.display(),
        w.state.display(),
        extra.display()
    );
    w.set("roots", &roots);
    w.wt(&["rm", "app", "e1"]).ok();
    assert!(!in_extra.exists());
}

#[test]
fn r8_rm_uses_no_network_and_dry_run_changes_nothing() {
    let mut w = old_world();
    let (_origin, app) = w.cloned_repo("app", "main");
    // a gh that would record any call
    let calls = w.root.join("gh-calls");
    w.fake_program(
        "gh",
        &format!("#!/bin/sh\necho call >> '{}'\necho '[]'\n", calls.display()),
    );
    w.set("pr", "lookup = \"gh\"\nhosts = [\"\"]");
    let made = new(&w, "app", "feature/x");
    let before = w.fingerprint();
    let r = w.wt(&["rm", "app", "feature/x", "--dry-run", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["result"]["would_remove"], true);
    assert_eq!(v["result"]["removed"], false);
    assert!(r.stderr.contains("would remove"), "{}", r.stderr);
    assert_eq!(w.fingerprint(), before, "a dry run changes nothing");
    assert!(made.is_dir());
    let git_calls = w.spy_git("");
    w.wt(&["rm", "app", "feature/x"]).ok();
    assert!(!made.exists());
    assert!(!calls.exists(), "rm never asks for PRs");
    let seen = std::fs::read_to_string(git_calls).unwrap();
    assert!(
        !seen.contains("fetch") && !seen.contains("ls-remote") && !seen.contains("push"),
        "{seen}"
    );
    // A plain removal, no --force
    let removal = seen
        .lines()
        .find(|l| l.contains("worktree remove"))
        .unwrap();
    assert!(!removal.contains("--force"), "{removal}");
    assert!(app.is_dir());
}

#[test]
fn unpushed_commits_are_reported_and_the_branch_keeps_them() {
    let w = old_world();
    let (origin, app) = w.cloned_repo("app", "main");
    let made = new(&w, "app", "feature/unpushed");
    w.commit(&made, "a.txt", "one\n");
    let tip = w.commit(&made, "b.txt", "two\n");
    // `ls` shows the count
    let rows = w.wt(&["ls", "--json", "--offline"]).json();
    assert_eq!(rows["result"]["rows"][0]["unpushed"], 2);
    let r = w.wt(&["rm", "app", "feature/unpushed", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["result"]["unpushed"], 2);
    let warning = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "unpushed")
        .unwrap_or_else(|| panic!("no unpushed warning: {v}"));
    assert_eq!(
        warning["message"],
        "feature/unpushed has 2 commits that are not on origin; the branch is kept"
    );
    assert!(
        r.stderr.contains("2 commits that are not on origin"),
        "{}",
        r.stderr
    );
    assert!(!made.exists());
    assert_eq!(w.git(&app, &["rev-parse", "feature/unpushed"]), tip);

    // pushed work is not reported
    let pushed = new(&w, "app", "feature/pushed");
    w.commit(&pushed, "c.txt", "three\n");
    w.git(&pushed, &["push", "-q", "origin", "feature/pushed"]);
    let r = w.wt(&["rm", "app", "feature/pushed", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["unpushed"], 0);
    assert!(!r.stderr.contains("not on origin"), "{}", r.stderr);
    assert!(origin.is_dir());
}

#[test]
fn rm_of_a_registration_whose_folder_is_gone_drops_only_the_registration() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/gone");
    std::fs::remove_dir_all(&made).unwrap();
    assert!(registered(&w, &app, &made));
    let r = w.wt(&["rm", "app", "feature/gone", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["registration_only"], true);
    assert!(!registered(&w, &app, &made));
    assert!(branch_exists(&w, &app, "feature/gone"));
    assert_eq!(w.log_lines().last().unwrap()["event"], "prune");
    // by its path, which no longer exists
    let again = new(&w, "app", "feature/gone-2");
    std::fs::remove_dir_all(&again).unwrap();
    w.wt(&["rm", again.to_str().unwrap()]).ok();
    assert!(!registered(&w, &app, &again));
}

#[test]
fn k14_r5_submodules_are_refused_until_forced() {
    let w = old_world();
    w.repo("app");
    let made = new(&w, "app", "with-submodules");
    std::fs::write(
        made.join(".gitmodules"),
        "[submodule \"x\"]\n\tpath = x\n\turl = ../x\n",
    )
    .unwrap();
    w.git(&made, &["add", ".gitmodules"]);
    w.git(&made, &["commit", "-q", "-m", "modules"]);
    let r = w.wt(&["rm", "app", "with-submodules", "--json"]);
    assert_eq!(r.code, 3);
    assert_eq!(err(&r)["code"], "submodules");
    assert!(made.is_dir());
    let r = w.wt(&[
        "rm",
        "app",
        "with-submodules",
        "--force",
        "--reason",
        "checked the submodule by hand",
        "--json",
    ]);
    r.ok();
    assert_eq!(r.json()["result"]["overrode"], json!(["submodules"]));
    assert!(!made.exists());
}

#[test]
fn u8_an_optional_pane_snapshot_command_adds_holders_and_is_never_required() {
    let mut w = old_world();
    w.repo("app");
    let made = new(&w, "app", "feature/in-a-pane");
    // a stand-in for a terminal multiplexer: prints the snapshot the test wrote
    let snapshot = w.root.join("panes.json");
    w.fake_program(
        "fake-mux",
        &format!("#!/bin/sh\ncat '{}'\n", snapshot.display()),
    );
    w.set(
        "in_use",
        "crontab = false\npane_snapshot = [\"fake-mux\", \"api\", \"snapshot\"]\npane_self_env = \"FAKE_MUX_PANE\"",
    );
    let panes = |cwd: &Path| {
        json!({"result": {"snapshot": {"panes": [
            {"pane_id": "w1:p1", "cwd": w.home, "foreground_cwd": cwd.join("src")},
            {"pane_id": "w1:p2", "cwd": w.root},
        ]}}})
        .to_string()
    };
    std::fs::write(&snapshot, panes(&made)).unwrap();
    let r = w.wt(&["rm", "app", "feature/in-a-pane", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    let e = err(&r);
    assert_eq!(e["holders"][0]["kind"], "pane");
    assert_eq!(e["holders"][0]["label"], "fake-mux:w1:p1");
    assert!(made.is_dir());
    // `ls` shows the same holder
    let rows = w.wt(&["ls", "--json"]).json();
    assert_eq!(rows["result"]["rows"][0]["why"], "in use by fake-mux:w1:p1");
    // the caller's own pane does not count
    let r = w.wt_env(
        &w.root,
        &["rm", "app", "feature/in-a-pane", "--dry-run"],
        &[("FAKE_MUX_PANE", "w1:p1")],
        None,
    );
    r.ok();
    // a source that fails is a warning; the other checks still decide
    std::fs::write(&snapshot, "this is not json").unwrap();
    let r = w.wt(&["rm", "app", "feature/in-a-pane", "--json"]);
    r.ok();
    let v = r.json();
    let warning = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "pane_snapshot")
        .unwrap_or_else(|| panic!("{v}"));
    assert!(warning["message"]
        .as_str()
        .unwrap()
        .contains("the pane snapshot is not available"));
    assert!(!made.exists());
    // a command that does not exist at all: the same
    let other = new(&w, "app", "feature/no-mux");
    w.set(
        "in_use",
        "crontab = false\npane_snapshot = [\"mux-that-is-not-installed\"]",
    );
    w.wt(&["rm", "app", "feature/no-mux"]).ok();
    assert!(!other.exists());
}

#[test]
fn x2_the_exit_code_tells_a_caller_why_rm_refused() {
    // `herd close` runs `wt rm <repo> <branch>` and checks the exit code.
    let w = old_world();
    w.repo("app");
    let a = new(&w, "app", "a");
    let b = new(&w, "app", "b");
    std::fs::write(b.join("x.txt"), "x").unwrap();
    let helper = w.sleeper(&a);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(w.wt(&["rm", "app", "a"]).code, 4, "in use");
    assert_eq!(w.wt(&["rm", "app", "b"]).code, 3, "unsaved");
    assert_eq!(w.wt(&["rm", "app", "c"]).code, 6, "not found");
    assert_eq!(w.wt(&["rm", "nope", "c"]).code, 6, "no such repo");
    drop(helper);
    // in use AND unsaved: in use is named first
    let both = w.sleeper(&b);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(w.wt(&["rm", "app", "b"]).code, 4);
    drop(both);
    assert!(a.is_dir() && b.is_dir());
}

// ---- Removals that failed or refused in normal use ------------------------------------------

/// A folder git cannot delete (a read-only folder, as a Go module cache leaves): git drops the
/// registration and stops halfway. v1 then said "no such worktree" to every later `wt rm` and
/// left the folder for good. Now wt makes such folders writable before git deletes them.
#[test]
fn rf1_a_removal_git_stops_halfway_is_finished() {
    use std::os::unix::fs::PermissionsExt;
    let w = old_world();
    let app = w.repo("app");
    w.commit(&app, ".gitignore", "target/\n");
    let made = new(&w, "app", "feature/read-only");
    let ro = made.join("target/mod/pkg@v1");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::write(ro.join("go.mod"), "module pkg\n").unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = w.wt(&["rm", "app", "feature/read-only", "--json"]);
    if made.exists() {
        // let the temporary folder go even when the assertion below fails
        let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755));
    }
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!made.exists(), "the folder is gone");
    assert!(!registered(&w, &app, &made));
    assert!(branch_exists(&w, &app, "feature/read-only"));
    // What such a removal used to leave: a folder no repository knows. `wt rm` says so, and
    // what to do, instead of "no such worktree".
    let left = w.worktrees.join("app/left-over");
    std::fs::create_dir_all(left.join("target")).unwrap();
    std::fs::write(
        left.join(".git"),
        "gitdir: /nonexistent/.git/worktrees/left-over\n",
    )
    .unwrap();
    let r = w.wt(&["rm", left.to_str().unwrap()]);
    assert_eq!(r.code, 6, "{}", r.stderr);
    assert!(
        r.stderr.contains("not a worktree git knows") && r.stderr.contains("rm -r"),
        "{}",
        r.stderr
    );
    assert!(left.is_dir(), "wt deletes nothing it can't check");
}

/// The folder is still there but its `.git` file is gone: what an interrupted removal (Ctrl-C,
/// a time limit) leaves. git calls the entry prunable; v1 read that as "folder is gone", so
/// `clean --apply` pruned the registration and left the folder, and `wt rm` refused it as "not
/// registered in both directions". Now `ls` says what happened, `clean` prunes nothing, and
/// `wt rm` (also by path, as herd asks) names the command that puts the file back. wt doesn't
/// write it itself: a registration may point at any folder.
#[test]
fn rf2_a_worktree_that_lost_its_git_file_is_explained_not_pruned() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/no-dot-git");
    std::fs::remove_file(made.join(".git")).unwrap();
    let rows = w.wt(&["ls", "--json"]).json();
    let row = &rows["result"]["rows"][0];
    assert_ne!(row["state"], "missing", "{row}");
    assert_eq!(row["action"], "keep", "{row}");
    assert!(
        row["why"]
            .as_str()
            .unwrap()
            .contains(".git file is missing"),
        "{row}"
    );
    let r = w.wt(&["clean", "--apply"]);
    assert!(made.is_dir());
    assert!(registered(&w, &app, &made), "{}", r.stdout);
    for args in [
        vec!["rm", made.to_str().unwrap(), "--json"],
        vec!["rm", "app", "feature/no-dot-git", "--json"],
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 9, "{args:?}: {}", r.stderr);
        assert!(r.stderr.contains(".git file is missing"), "{}", r.stderr);
        assert!(made.join("README.md").is_file());
    }
    // the hint is the command; after it, the usual checks decide
    let hint = err(&w.wt(&["rm", made.to_str().unwrap(), "--json"]))["hint"]
        .as_str()
        .unwrap()
        .to_string();
    let cmd = hint
        .split("with: ")
        .nth(1)
        .and_then(|c| c.split("; then").next())
        .unwrap_or_else(|| panic!("{hint}"));
    let ok = std::process::Command::new("/bin/sh")
        .args(["-c", cmd])
        .status()
        .unwrap();
    assert!(ok.success(), "{cmd}");
    std::fs::write(made.join("notes.txt"), "mine\n").unwrap();
    assert_eq!(w.wt(&["rm", made.to_str().unwrap()]).code, 3);
    std::fs::remove_file(made.join("notes.txt")).unwrap();
    w.wt(&["rm", made.to_str().unwrap()]).ok();
    assert!(!made.exists());
    assert!(!registered(&w, &app, &made));
}

/// A harness's session file outlives a crash, and its pid is given to another process later.
/// Its recorded start time is not that process's: the session is not live.
#[test]
fn rf3_a_session_file_whose_pid_was_reused_does_not_hold_the_worktree() {
    let w = old_world();
    w.repo("app");
    let made = new(&w, "app", "feature/stale-session");
    let other = w.sleeper(&w.root);
    let dir = w.home.join(".claude/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    // started long before the process that has the pid now
    std::fs::write(
        dir.join("s1.json"),
        json!({"pid": other.pid(), "sessionId": "0f0f0f0f-bbbb", "cwd": made,
               "name": "crashed", "startedAt": 1_000_000_000_000_i64,
               "procStart": "Sun Sep  9 01:46:40 2001"})
        .to_string(),
    )
    .unwrap();
    let r = w.wt(&["rm", "app", "feature/stale-session", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!made.exists());
    // the same file with the process's real start time is a live session
    let held = new(&w, "app", "feature/live-session");
    std::fs::write(
        dir.join("s1.json"),
        json!({"pid": other.pid(), "sessionId": "0f0f0f0f-bbbb", "cwd": held,
               "name": "live", "startedAt": now_ms()})
        .to_string(),
    )
    .unwrap();
    let r = w.wt(&["rm", "app", "feature/live-session", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    assert_eq!(err(&r)["holders"][0]["label"], "claude:live");
    assert!(held.is_dir());
    drop(other);
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn shell(dir: &Path, script: &str) -> common::Helper {
    shell_with(dir, &["-c", script])
}

/// `/bin/sh ARGS` in `dir`, with no terminal: its input is a pipe.
fn shell_with(dir: &Path, args: &[&str]) -> common::Helper {
    common::Helper(
        std::process::Command::new("/bin/sh")
            .args(args)
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// `/bin/sh ARGS` in `dir` on a terminal of its own, as a terminal tab or a pane runs a shell:
/// it starts a session and the terminal is its controlling one. A thread reads the terminal's
/// other end until the shell is gone: on macOS a process that exits waits for what it wrote
/// to the terminal to be read.
fn on_a_terminal(w: &World, dir: &Path, args: &[&str]) -> common::Helper {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    // libc names no TIOCSCTTY for macOS; it is _IO('t', 97) there, as on the other BSDs.
    #[cfg(target_os = "macos")]
    const TIOCSCTTY: libc::c_ulong = 0x2000_7461;
    #[cfg(not(target_os = "macos"))]
    const TIOCSCTTY: libc::Ioctl = libc::TIOCSCTTY;
    // SAFETY: libc calls on a descriptor this function opens and owns. `ptsname` returns a
    // static buffer; only this test calls it, and it copies the name out at once.
    let (pty, name) = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        assert_eq!(libc::grantpt(fd), 0);
        assert_eq!(libc::unlockpt(fd), 0);
        let name = std::ffi::CStr::from_ptr(libc::ptsname(fd))
            .to_string_lossy()
            .into_owned();
        (std::fs::File::from_raw_fd(fd), name)
    };
    let tty = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(&name)
            .unwrap()
    };
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", &w.home)
        .env("PATH", "/usr/bin:/bin")
        .env("PS1", "$ ")
        .stdin(tty())
        .stdout(tty())
        .stderr(tty());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || libc::ioctl(0, TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let shell = common::Helper(cmd.spawn().unwrap());
    drop(cmd);
    std::thread::spawn(move || {
        let mut pty = pty;
        let _ = std::io::copy(&mut pty, &mut std::io::sink());
    });
    shell
}

/// A shell that sits at its prompt in the worktree (a terminal tab, a pane whose agent has
/// exited) runs nothing there and holds no unsaved work: `rm` warns and removes. "At its
/// prompt" means an interactive shell with no child that leads its terminal. A shell that
/// runs a program, a script or a `-c` command, or that has no terminal (an agent's), still
/// holds it, also while it waits at `read` with no child: PR #71 read that as idle.
#[test]
fn rf4_an_idle_shell_warns_and_a_busy_one_blocks() {
    let w = old_world();
    w.repo("app");
    let idle = new(&w, "app", "feature/idle-shell");
    let mut sh = on_a_terminal(&w, &idle, &["-i"]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let r = w.wt(&["rm", "app", "feature/idle-shell", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!idle.exists());
    let v = r.json();
    let warning = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "idle_shell")
        .unwrap_or_else(|| panic!("{v}"));
    let text = warning["message"].as_str().unwrap();
    assert!(
        text.contains(&format!("pid {}", sh.pid())) && text.contains("cd out"),
        "{text}"
    );
    sh.stop();
    // `clean` keeps it, and says why
    let kept = new(&w, "app", "feature/idle-shell-clean");
    let mut sh = on_a_terminal(&w, &kept, &["-i"]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let rows = w.wt(&["ls", "--json"]).json();
    let why = rows["result"]["rows"][0]["why"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("idle shell"), "{why}");
    sh.stop();
    // Each waits with no child, and each holds the worktree: a script on a terminal, a `-c`
    // command, and an interactive shell with no terminal.
    let script = w.root.join("setup.sh");
    std::fs::write(&script, "read answer\n").unwrap();
    let held = new(&w, "app", "feature/held-by-a-shell");
    let script_arg = script.to_str().unwrap();
    for (name, on_tty, args) in [
        ("a script", true, vec![script_arg]),
        ("a -c command", false, vec!["-c", "read x"]),
        ("no terminal", false, vec!["-i"]),
    ] {
        let mut sh = if on_tty {
            on_a_terminal(&w, &held, &args)
        } else {
            shell_with(&held, &args)
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        let r = w.wt(&["rm", "app", "feature/held-by-a-shell", "--json"]);
        assert_eq!(r.code, 4, "{name}: {}", r.stderr);
        assert_eq!(err(&r)["holders"][0]["pid"], sh.pid(), "{name}");
        assert_eq!(err(&r)["holders"][0]["strength"], "hard", "{name}");
        assert!(held.is_dir(), "{name}");
        sh.stop();
    }
    // a shell whose child runs (elsewhere) is busy: a hard holder
    let busy = new(&w, "app", "feature/busy-shell");
    let mut sh = shell(&busy, "(cd / && exec sleep 300); :");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let r = w.wt(&["rm", "app", "feature/busy-shell", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    assert_eq!(err(&r)["holders"][0]["pid"], sh.pid());
    assert!(busy.is_dir());
    sh.stop();
}

/// An ignored file that is the same as the parent's file at the same place (an `.env` copied
/// in by `.worktreeinclude`) is kept there: it is not unsaved work. One that differs is.
#[test]
fn rf5_ignored_files_the_parent_has_too_are_not_unsaved() {
    let w = old_world();
    let app = w.repo("app");
    w.commit(&app, ".gitignore", ".env\n.idea/\n");
    std::fs::write(app.join(".env"), "TOKEN=abc\n").unwrap();
    std::fs::create_dir_all(app.join(".idea")).unwrap();
    std::fs::write(app.join(".idea/workspace.xml"), "<x/>\n").unwrap();
    let same = new(&w, "app", "feature/same-env");
    std::fs::write(same.join(".env"), "TOKEN=abc\n").unwrap();
    std::fs::create_dir_all(same.join(".idea")).unwrap();
    std::fs::write(same.join(".idea/workspace.xml"), "<x/>\n").unwrap();
    let r = w.wt(&["rm", "app", "feature/same-env"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!same.exists());
    let changed = new(&w, "app", "feature/changed-env");
    std::fs::write(changed.join(".env"), "TOKEN=mine\n").unwrap();
    let r = w.wt(&["rm", "app", "feature/changed-env", "--json"]);
    assert_eq!(r.code, 3, "{}", r.stderr);
    assert!(r.stderr.contains(".env"), "{}", r.stderr);
    assert!(changed.join(".env").is_file());
}

/// Every refusal is one line with what holds the worktree and what to do about it.
#[test]
fn rf6_an_in_use_refusal_names_the_process_and_the_next_step() {
    let w = old_world();
    w.repo("app");
    let made = new(&w, "app", "feature/held");
    let helper = w.sleeper(&made);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = w.wt(&["rm", "app", "feature/held"]);
    assert_eq!(r.code, 4);
    let first = r.stderr.lines().next().unwrap();
    assert!(
        first.contains(&format!("sleep (pid {})", helper.pid()))
            && first.contains("working folder")
            && first.contains("nothing was removed"),
        "{first}"
    );
    assert!(r.stderr.contains("--force --reason"), "{}", r.stderr);
    drop(helper);
}

/// `wt rm --explain` lists every check and its result, and changes nothing.
#[test]
fn rf7_explain_lists_every_check() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/explained");
    std::fs::write(made.join("draft.txt"), "x\n").unwrap();
    let before = w.fingerprint();
    let r = w.wt(&["rm", "app", "feature/explained", "--explain"]);
    assert_eq!(r.code, 3, "the code of the refusal: {}", r.stderr);
    for check in ["roots", "facts", "lock", "in use", "unsaved", "submodules"] {
        assert!(r.stdout.contains(check), "{check}: {}", r.stdout);
    }
    assert!(r.stdout.contains("1 untracked"), "{}", r.stdout);
    assert!(r.stdout.contains("refuses"), "{}", r.stdout);
    assert_eq!(w.fingerprint(), before, "nothing changed");
    let v = w
        .wt(&["rm", "app", "feature/explained", "--explain", "--json"])
        .json();
    let checks = v["result"]["checks"].as_array().unwrap();
    let unsaved = checks.iter().find(|c| c["check"] == "unsaved").unwrap();
    assert_eq!(unsaved["result"], "blocks");
    std::fs::remove_file(made.join("draft.txt")).unwrap();
    let r = w.wt(&["rm", "app", "feature/explained", "--explain"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    assert!(r.stdout.contains("would remove"), "{}", r.stdout);
    assert!(made.is_dir());
    assert!(registered(&w, &app, &made));
}

/// `wt new` and `wt open` (and the worktree hook, `demote` and `main`, which make worktrees the
/// same way) of a branch whose worktree lost its `.git` file refuse with the command that puts
/// the file back, as `rm` does. PR #71 left them pruning: `git worktree prune` dropped that
/// registration and every other half-removed one, said the folder "was gone", and the command
/// `rm` had printed no longer worked. A registration whose folder is really gone is dropped
/// alone.
#[test]
fn rf8_new_and_open_keep_a_half_removed_worktree() {
    let w = old_world();
    let app = w.repo("app");
    let half = new(&w, "app", "feature/half");
    let other = new(&w, "app", "feature/other-half");
    let gone = new(&w, "app", "feature/gone");
    std::fs::remove_file(half.join(".git")).unwrap();
    std::fs::remove_file(other.join(".git")).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();
    let hint = err(&w.wt(&["rm", half.to_str().unwrap(), "--json"]))["hint"]
        .as_str()
        .unwrap()
        .to_string();
    for verb in ["new", "open"] {
        let r = w.wt(&[verb, "app", "feature/half", "--json"]);
        assert_eq!(r.code, 9, "{verb}: {}", r.stderr);
        assert!(r.stderr.contains(".git file is missing"), "{}", r.stderr);
        assert!(!r.stderr.contains("was gone"), "{}", r.stderr);
        assert_eq!(err(&r)["hint"], hint.as_str(), "{verb}");
        assert!(half.join("README.md").is_file(), "{verb}");
        assert!(registered(&w, &app, &half), "{verb}");
        assert!(registered(&w, &app, &other), "{verb}");
    }
    // A folder that is really gone: its registration alone is dropped and the worktree made
    // again; the half-removed ones stay registered.
    let r = w.wt(&["new", "app", "feature/gone", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("was gone"), "{}", r.stderr);
    assert!(gone.join("README.md").is_file());
    assert!(registered(&w, &app, &half));
    assert!(registered(&w, &app, &other));
    // The command `rm` printed still works.
    let cmd = hint
        .split("with: ")
        .nth(1)
        .and_then(|c| c.split("; then").next())
        .unwrap_or_else(|| panic!("{hint}"));
    let ok = std::process::Command::new("/bin/sh")
        .args(["-c", cmd])
        .status()
        .unwrap();
    assert!(ok.success(), "{cmd}");
    w.wt(&["rm", half.to_str().unwrap()]).ok();
    assert!(!half.exists());
}

/// A folder wt can't look inside: `git status` only warns about it and reads it as empty, so
/// an ignored `.env` in an unreadable `config/` was deleted unseen after PR #71 made every
/// folder readable for git. Now `ls` names it, `rm` refuses before anything changes (also
/// forced), and a folder git never looks into (inside an ignored folder) is caught right
/// before git deletes anything. No mode stays changed.
#[test]
fn rf9_a_folder_wt_cant_look_inside_refuses_the_removal() {
    use std::os::unix::fs::PermissionsExt;
    let w = old_world();
    let app = w.repo("app");
    w.commit(&app, ".gitignore", ".env\ntarget/\n");
    let made = new(&w, "app", "feature/locked-config");
    let config = made.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join(".env"), "TOKEN=mine\n").unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let set = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    set(&config, 0o000).unwrap();
    let row = w.wt(&["ls", "--json"]).json()["result"]["rows"][0].clone();
    let rm = w.wt(&["rm", "app", "feature/locked-config", "--json"]);
    let forced = w.wt(&[
        "rm",
        "app",
        "feature/locked-config",
        "--force",
        "--reason",
        "test",
    ]);
    let after = mode(&config);
    set(&config, 0o755).unwrap();
    assert_eq!(row["unreadable"], json!(["config/"]), "{row}");
    assert!(
        row["why"]
            .as_str()
            .unwrap()
            .contains("can't look inside config/"),
        "{row}"
    );
    assert_eq!(rm.code, 9, "{}", rm.stderr);
    assert!(
        rm.stderr.contains("can't look inside config/") && rm.stderr.contains("chmod -R u+rwX"),
        "{}",
        rm.stderr
    );
    assert_eq!(forced.code, 9, "{}", forced.stderr);
    assert_eq!(after, 0o000, "no mode was changed");
    assert!(config.join(".env").is_file());
    std::fs::remove_dir_all(&config).unwrap();
    // Inside an ignored folder git doesn't look: refused right before git deletes anything.
    let deep = made.join("target/cache/locked");
    std::fs::create_dir_all(&deep).unwrap();
    let ro = made.join("target/cache/ro");
    std::fs::create_dir_all(&ro).unwrap();
    set(&ro, 0o555).unwrap();
    set(&deep, 0o000).unwrap();
    let rm = w.wt(&["rm", "app", "feature/locked-config", "--json"]);
    let (deep_after, ro_after) = (mode(&deep), mode(&ro));
    set(&deep, 0o755).unwrap();
    assert_eq!(rm.code, 9, "{}", rm.stderr);
    assert!(
        rm.stderr.contains("can't look inside target/cache/locked/"),
        "{}",
        rm.stderr
    );
    assert_eq!((deep_after, ro_after), (0o000, 0o555));
    assert!(registered(&w, &app, &made));
    // Once it can look inside, the read-only one is made writable and the worktree goes.
    w.wt(&["rm", "app", "feature/locked-config"]).ok();
    assert!(!made.exists());
}

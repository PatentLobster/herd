//! Local history in a temporary repository. A fake `git` first in `PATH`
//! records every argument list, so the test can hold "only five subcommands, never a remote".

mod common;
use artifacts::history;
use common::World;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Run the real git in the test's store, with the test's environment.
fn git(w: &World, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(&w.root).args(args).env_clear().envs(w.env_pairs()).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo(extra: &str) -> World {
    let w = World::with_config(extra);
    std::fs::create_dir_all(&w.root).unwrap();
    git(&w, &["init", "-q", "-b", "main"]);
    git(&w, &["commit", "-q", "--allow-empty", "-m", "start"]);
    w
}

fn commits(w: &World) -> usize {
    git(w, &["rev-list", "--count", "HEAD"]).parse().unwrap()
}

#[test]
fn g1_without_a_repository_nothing_is_committed_and_none_is_created() {
    let w = World::new();
    w.artifact("plans", "x", "<p>x</p>");
    let out = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], false);
    assert_eq!(out["warnings"].as_array().unwrap().iter().filter(|x| x["code"] == "git_failed").count(), 0);
    assert!(!w.root.join(".git").exists(), "artifacts never creates the repository");
}

#[test]
fn g4_t9_touch_commits_its_folder_only() {
    let w = repo("");
    w.artifact("plans", "x", "<p>x</p>");
    w.artifact("plans", "other", "<p>other</p>");
    std::fs::write(w.root.join("loose.txt"), "staged by someone else").unwrap();
    git(&w, &["add", "loose.txt"]);
    let before = commits(&w);
    let out = w
        .run_env(
            &["touch", "plans/x", "--json"],
            &[("ARTIFACTS_HARNESS", "claude"), ("ARTIFACTS_SESSION", "0b5c1a2f-9999-zzzz")],
        )
        .ok()
        .json();
    assert_eq!(out["result"]["committed"], true);
    assert_eq!(commits(&w), before + 1);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "plans/x: update (claude 0b5c1a2f)", "the commit message form");
    let files = git(&w, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["plans/x/index.html", "plans/x/meta.json"], "its folder only");
    let status = git(&w, &["status", "--porcelain", "--untracked-files=all"]);
    assert!(
        status.contains("A  loose.txt") && status.contains("?? plans/other/index.html"),
        "the rest is left as it was: {status}"
    );
    // Nothing changed: no commit.
    let same = w.run(&["url", "plans/x"]);
    same.ok();
    assert_eq!(commits(&w), before + 1);
    // Without a session the message has no tail.
    std::fs::write(w.root.join("plans/x/index.html"), "<p>changed</p>").unwrap();
    w.run(&["touch", "plans/x"]).ok();
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "plans/x: update");
    // add commits too.
    std::fs::write(w.base.join("r.html"), "<p>r</p>").unwrap();
    let added = w.run(&["add", "reviews", "r", "r.html", "--title", "R", "--json"]).ok().json();
    assert_eq!(added["result"]["committed"], true);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "reviews/r: update");
}

#[test]
fn g3_hooks_and_signing_are_off_for_these_commits() {
    let w = repo("");
    let marker = w.base.join("hook-ran");
    let hook = w.root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\nexit 1\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&w, &["config", "commit.gpgsign", "true"]);
    git(&w, &["config", "gpg.program", "/nonexistent/gpg"]);
    w.artifact("plans", "x", "<p>x</p>");
    let out = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], true, "{out}");
    assert!(!marker.exists(), "the repository's hook did not run");
}

#[test]
fn g2_variables_that_redirect_git_are_removed() {
    let w = repo("");
    w.artifact("plans", "x", "<p>x</p>");
    let elsewhere = w.base.join("elsewhere.git");
    let env = [
        ("GIT_DIR", elsewhere.to_str().unwrap()),
        ("GIT_WORK_TREE", w.base.to_str().unwrap()),
        ("GIT_INDEX_FILE", "/nonexistent/index"),
        ("GIT_OBJECT_DIRECTORY", "/nonexistent/objects"),
    ];
    let out = w.run_env(&["touch", "plans/x", "--json"], &env).ok().json();
    assert_eq!(out["result"]["committed"], true, "{out}");
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "plans/x: update");
    assert!(!elsewhere.exists());
}

#[test]
fn g5_the_catch_all_commits_what_is_left_once_it_is_still_and_never_the_trash() {
    let w = repo("[history]\nquiet_seconds = 2\nevery_seconds = 1\n");
    w.artifact("plans", "y", "<p>y</p>");
    w.artifact("reviews", "z", "<p>z</p>");
    w.artifact("plans", "gone", "<p>gone</p>");
    w.run(&["touch", "plans/gone"]).ok(); // committed
    w.run(&["rm", "plans/gone"]).ok(); // now in .trash
    std::fs::write(w.root.join("plans/y/extra.css"), "body{}").unwrap();
    let store = w.store();
    assert_eq!(
        history::changed_folders(&store).unwrap(),
        ["plans/y", "reviews/z"],
        "the trash is not a changed folder"
    );
    assert_eq!(history::catch_all(&store).unwrap(), None, "files changed a moment ago: wait");
    let before = commits(&w);
    std::thread::sleep(Duration::from_millis(2200));
    let message = history::catch_all(&store).unwrap();
    assert_eq!(message.as_deref(), Some("auto: plans/y, reviews/z"));
    assert_eq!(commits(&w), before + 1);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "auto: plans/y, reviews/z");
    let tracked = git(&w, &["ls-files"]);
    assert!(tracked.contains("plans/y/extra.css") && tracked.contains("reviews/z/meta.json"));
    assert!(!tracked.contains(".trash") && !tracked.contains("plans/gone"), "{tracked}");
    assert!(w.root.join(".trash").is_dir());
    assert_eq!(history::catch_all(&store).unwrap(), None, "nothing left");
    // The ignore files of the repository were not edited to get there.
    assert!(!w.root.join(".gitignore").exists());
    assert!(!std::fs::read_to_string(w.root.join(".git/info/exclude")).unwrap_or_default().contains("trash"));
}

#[test]
fn s4_the_serving_process_runs_the_catch_all_loop() {
    let w = repo("[history]\nquiet_seconds = 1\nevery_seconds = 1\n");
    w.artifact("plans", "y", "<p>y</p>");
    let store = w.store();
    let mut opts = artifacts::serve::Options::from_config(store.config());
    opts.port = Some(0);
    let before = commits(&w);
    let running = artifacts::serve::Server::bind(&store, opts).unwrap().spawn();
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && commits(&w) == before {
        std::thread::sleep(Duration::from_millis(200));
    }
    running.stop();
    assert_eq!(commits(&w), before + 1);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "auto: plans/y");
}

#[test]
fn rm_and_restore_are_committed_and_the_trash_stays_out() {
    let w = repo("");
    w.artifact("plans", "x", "<p>x</p>");
    w.run(&["touch", "plans/x"]).ok();
    let out = w.run(&["rm", "plans/x", "--session", "abcdef123456", "--harness", "pi", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], true);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "plans/x: rm (pi abcdef12)");
    assert_eq!(git(&w, &["ls-files"]), "", "the folder left the history's tip; the trash was not added");
    assert_eq!(git(&w, &["status", "--porcelain"]).lines().collect::<Vec<_>>(), ["?? .trash/"]);
    let back = w.run(&["restore", "plans/x", "--json"]).ok().json();
    assert_eq!(back["result"]["committed"], true);
    assert_eq!(git(&w, &["log", "-1", "--format=%s"]), "plans/x: restore");
    assert_eq!(git(&w, &["ls-files"]).lines().count(), 2);
}

#[test]
fn g6_a_git_failure_is_a_warning_and_history_off_means_off() {
    let w = repo("");
    w.artifact("plans", "x", "<p>x</p>");
    // Break the repository: the publish is still done, with a warning.
    std::fs::write(w.root.join(".git/HEAD"), "garbage").unwrap();
    let out = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], false);
    assert!(out["warnings"].as_array().unwrap().iter().any(|x| x["code"] == "git_failed"), "{out}");
    assert!(history::catch_all(&w.store()).is_err(), "the loop gets the failure as one line and goes on");

    let off = repo("[history]\nmode = \"off\"\n");
    off.artifact("plans", "x", "<p>x</p>");
    let before = commits(&off);
    let out = off.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], false);
    assert_eq!(commits(&off), before);
    assert_eq!(history::catch_all(&off.store()).unwrap(), None);
}

#[test]
fn g7_safety_7_8_git_is_asked_for_five_subcommands_and_never_for_a_remote() {
    let mut w = repo("[history]\nquiet_seconds = 0\n");
    // A fake git first in PATH: record the arguments, then run the real one.
    let real = String::from_utf8(Command::new("sh").args(["-c", "command -v git"]).output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = w.base.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = w.base.join("git-args.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\037' \"$@\" >> {log}\nprintf '\\n' >> {log}\nexec {real} \"$@\"\n",
        log = log.display()
    );
    std::fs::write(bin.join("git"), script).unwrap();
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    w.set_env("PATH", &path);

    w.artifact("plans", "x", "<p>x</p>");
    w.run(&["touch", "plans/x"]).ok();
    std::fs::write(w.base.join("r.html"), "<p>r</p>").unwrap();
    w.run(&["add", "reviews", "r", "r.html", "--title", "R"]).ok();
    w.run(&["rm", "plans/x"]).ok();
    w.run(&["restore", "plans/x"]).ok();
    w.run(&["doctor"]).ok();
    w.run(&["ls"]).ok();
    std::fs::write(w.root.join("reviews/r/more.txt"), "more").unwrap();
    assert!(history::catch_all(&w.store()).unwrap().is_some());

    let text = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<Vec<&str>> = text.lines().map(|l| l.split('\u{1f}').filter(|a| !a.is_empty()).collect()).collect();
    assert!(calls.len() >= 12, "git was really called through the fake: {}", calls.len());
    let mut seen = std::collections::BTreeSet::new();
    for call in &calls {
        assert_eq!(
            &call[..6],
            ["-C", w.root.to_str().unwrap(), "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false"],
            "{call:?}"
        );
        seen.insert(call[6]);
        for word in ["push", "fetch", "pull", "remote", "clone", "ls-remote", "submodule", "config", "init"] {
            assert!(!call.contains(&word), "{call:?}");
        }
        if matches!(call[6], "add" | "commit" | "diff" | "status") {
            assert!(call.contains(&"--"), "paths come after --: {call:?}");
        }
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), ["add", "commit", "diff", "rev-parse", "status"]);
    assert!(calls.iter().any(|c| c.contains(&":(exclude).trash")), "the trash is left out by pathspec");
    assert!(!Path::new(&w.root.join(".git/refs/remotes")).exists());
    // doctor warns when the repository has a remote: something else could push it.
    git(&w, &["remote", "add", "origin", "/nonexistent/remote.git"]);
    let doc = w.run(&["doctor", "--json"]).ok().json();
    let h = doc["result"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "history").unwrap().clone();
    assert_eq!(h["ok"], false);
    assert!(h["note"].as_str().unwrap().contains("remote"));
}

#[test]
fn temporary_files_are_never_committed_and_an_uncommitted_rm_is_no_failure() {
    let w = repo("");
    let dir = w.artifact("plans", "x", "<p>x</p>");
    // What a killed `add` or write leaves: `.<pid>.<rand>.tmp`, also in a subfolder.
    std::fs::create_dir_all(dir.join("img")).unwrap();
    std::fs::write(dir.join(".12345.0123456789ab.tmp"), "half a file").unwrap();
    std::fs::write(dir.join("img/.12345.ba9876543210.tmp"), "half a picture").unwrap();
    std::fs::write(dir.join(".meta.json.12345.0123456789ab.tmp"), "{").unwrap();
    std::fs::write(w.root.join(".99.0123456789ab.tmp"), "at the top").unwrap();
    std::fs::write(dir.join("img/a.png"), "png").unwrap();
    let out = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(out["result"]["committed"], true);
    let files = git(&w, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["plans/x/img/a.png", "plans/x/index.html", "plans/x/meta.json"]);
    // The catch-all leaves them out too.
    assert_eq!(history::changed_folders(&w.store()).unwrap(), Vec::<String>::new());
    assert!(!git(&w, &["ls-files"]).contains(".tmp"));

    // `rm` of an artifact that was never committed: nothing to commit, and no warning.
    w.run(&["new", "plans", "fresh", "--title", "Fresh"]).ok();
    let rm = w.run(&["rm", "plans/fresh", "--json"]).ok().json();
    assert_eq!(rm["result"]["committed"], false);
    assert_eq!(rm["warnings"], serde_json::json!([]), "{rm}");
    // `rm` of a committed one is committed.
    let rm = w.run(&["rm", "plans/x", "--json"]).ok().json();
    assert_eq!(rm["result"]["committed"], true);
    assert_eq!(rm["warnings"], serde_json::json!([]), "{rm}");
}

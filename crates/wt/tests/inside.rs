//! `wt` started from inside the worktree it works on.
//!
//! The probes (`ps`, `lsof`, `crontab`, the pane command) are children of `wt` and inherit its
//! working directory. Before the fix `lsof` reported itself as a process whose working directory
//! is inside the worktree, so every `rm`, `clean`, `promote` and `hook remove` that was started
//! there refused with `in use by lsof:<pid>`. Every other test file starts `wt` in the world
//! root or the home folder, which is why none of them saw it.
//!
//! The caller's own shell is never a holder, so removing the worktree one stands in
//! is allowed; `rm` then says that the folder is gone.

mod common;

use common::World;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn new(w: &World, repo: &str, branch: &str) -> PathBuf {
    w.wt(&["new", repo, branch]).ok().path()
}

/// A subfolder that git does not see (an empty folder is neither tracked nor untracked).
fn subfolder(worktree: &Path) -> PathBuf {
    let sub = worktree.join("sub/deeper");
    std::fs::create_dir_all(&sub).unwrap();
    sub
}

fn branch_of(w: &World, dir: &Path) -> String {
    w.git(dir, &["branch", "--show-current"])
}

fn row_of(v: &Value, path: &Path) -> Value {
    v["result"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["path"] == path.to_str().unwrap())
        .cloned()
        .unwrap_or_else(|| panic!("no row for {}: {v}", path.display()))
}

#[test]
fn rm_from_inside_the_worktree_and_from_a_subfolder_of_it() {
    let w = old_world();
    w.repo("app");
    let made = new(&w, "app", "self/one");
    let sub = subfolder(&made);

    // `wt rm .` from the top folder
    let r = w.wt_in(&made, &["rm", ".", "--dry-run", "--json"]);
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(r.json()["result"]["would_remove"], true);
    // `wt rm REPO BRANCH` from the top folder and from a subfolder
    for dir in [&made, &sub] {
        let r = w.wt_in(dir, &["rm", "app", "self/one", "--dry-run", "--json"]);
        assert_eq!(
            r.code,
            0,
            "in {}: {}\n{}",
            dir.display(),
            r.stdout,
            r.stderr
        );
        assert_eq!(r.json()["warnings"], json!([]));
    }
    // `.` has to be the worktree's own top folder; a subfolder is not one.
    let r = w.wt_in(&sub, &["rm", ".", "--json"]);
    assert_eq!(r.code, 6, "{}", r.stderr);
    assert!(made.is_dir());

    // for real, from the subfolder: the caller's folder goes away, and `rm` says so
    let r = w.wt_in(&sub, &["rm", "app", "self/one"]);
    r.ok();
    assert!(!made.exists());
    assert!(
        r.stderr.contains(&format!(
            "removed {} (branch self/one kept); you were inside it, so change folder: cd {}",
            made.display(),
            w.repos.join("app").display()
        )),
        "{}",
        r.stderr
    );

    // and `wt rm .` for real
    let again = new(&w, "app", "self/two");
    let r = w.wt_in(&again, &["rm", "."]);
    r.ok();
    assert!(!again.exists());
    assert!(r.stderr.contains("you were inside it"), "{}", r.stderr);
    // from somewhere else the sentence stays as it was
    let third = new(&w, "app", "self/three");
    let r = w.wt(&["rm", "app", "self/three"]);
    r.ok();
    assert_eq!(
        r.stderr,
        format!("removed {} (branch self/three kept)\n", third.display())
    );
}

#[test]
fn ls_and_clean_from_inside_show_no_holder_and_clean_removes() {
    let w = old_world();
    w.repo("app");
    let here = new(&w, "app", "self/here");
    let other = new(&w, "app", "self/other");
    let sub = subfolder(&here);
    for dir in [&here, &sub] {
        let r = w.wt_in(dir, &["ls", "--json"]);
        r.ok();
        let v = r.json();
        for path in [&here, &other] {
            let row = row_of(&v, path);
            assert_eq!(row["users"], json!([]), "in {}: {row}", dir.display());
            assert_eq!(row["holders"], json!([]));
            assert_eq!(row["action"], "remove");
        }
        let r = w.wt_in(dir, &["clean", "--json"]);
        r.ok();
        assert_eq!(r.json()["result"]["counts"]["remove"], 2);
    }
    // --apply reads the probes again before each row; the folder `wt` runs in is removed
    // on the way and the rest still works.
    let r = w.wt_in(&sub, &["clean", "--apply", "--json"]);
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(r.json()["result"]["done"]["removed"], 2, "{}", r.stdout);
    assert!(!here.exists() && !other.exists());
}

#[test]
fn hook_remove_with_the_session_folder_as_working_directory() {
    let w = old_world();
    w.repo("app");
    // what a harness does when it removes the worktree its session ran in
    for inside_sub in [false, true] {
        let made = new(&w, "app", "self/hooked");
        let dir = if inside_sub {
            subfolder(&made)
        } else {
            made.clone()
        };
        let payload = json!({"worktree_path": made}).to_string();
        let r = w.wt_stdin(&dir, &["hook", "remove"], &payload);
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert!(!made.exists(), "sub={inside_sub}: {}", r.stderr);
    }
    let removed: Vec<Value> = w
        .log_lines()
        .into_iter()
        .filter(|l| l["event"] == "remove")
        .collect();
    assert_eq!(removed.len(), 2);
    assert!(removed.iter().all(|l| l["via"] == "claude"));
}

#[test]
fn promote_from_inside_the_worktree() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "self/promoted");
    let sub = subfolder(&made);
    let r = w.wt_in(
        &sub,
        &["promote", "app", "self/promoted", "--dry-run", "--json"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let r = w.wt_in(&made, &["promote", ".", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(branch_of(&w, &app), "self/promoted");
    assert_eq!(branch_of(&w, &made), "", "detached until demote");
    w.wt_in(&sub, &["demote", "app"]).ok();
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &made), "self/promoted");
}

#[test]
fn somebody_else_inside_still_blocks_when_the_caller_is_inside_too() {
    let w = old_world();
    w.repo("app");
    let made = new(&w, "app", "self/shared");
    let sub = subfolder(&made);
    let mut helper = w.sleeper(&sub);
    std::thread::sleep(Duration::from_millis(150));
    let r = w.wt_in(&made, &["rm", ".", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    let holders = r.json()["error"]["holders"].clone();
    assert_eq!(holders.as_array().unwrap().len(), 1, "{holders}");
    assert_eq!(holders[0]["pid"], helper.pid());
    assert_eq!(holders[0]["label"], format!("sleep:{}", helper.pid()));
    let payload = json!({"worktree_path": made}).to_string();
    let r = w.wt_stdin(&made, &["hook", "remove"], &payload);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains(&format!("is in use by sleep:{}", helper.pid())),
        "{}",
        r.stderr
    );
    assert!(made.is_dir());
    helper.stop();
    w.wt_in(&made, &["rm", "."]).ok();
    assert!(!made.exists());
}

#[test]
fn every_probe_runs_outside_the_callers_folder() {
    let mut w = old_world();
    w.repo("app");
    let made = new(&w, "app", "self/probes");
    // A pane source and a crontab that report the folder they were started in. Started in the
    // worktree they would each make it look in use.
    w.fake_program(
        "fake-mux",
        "#!/bin/sh\nprintf '{\"panes\":[{\"pane_id\":\"p1\",\"cwd\":\"%s\"}]}\\n' \"$PWD\"\n",
    );
    w.fake_program(
        "crontab",
        "#!/bin/sh\nprintf '0 * * * * %s/job.sh\\n' \"$PWD\"\n",
    );
    w.set(
        "in_use",
        "crontab = true\nopen_files = true\npane_snapshot = [\"fake-mux\"]",
    );
    let r = w.wt_in(&made, &["ls", "--json"]);
    r.ok();
    let row = row_of(&r.json(), &made);
    assert_eq!(row["holders"], json!([]), "{row}");
    assert_eq!(row["unknown"], json!([]));
    assert_eq!(row["action"], "remove");
    assert_eq!(r.json()["warnings"], json!([]));
    w.wt_in(&made, &["rm", "."]).ok();
    assert!(!made.exists());
}

#[test]
fn main_does_not_detach_a_worktree_somebody_is_working_in() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["switch", "-q", "-c", "feature/x"]);
    let holder = w.worktrees.join("app/holder");
    std::fs::create_dir_all(holder.parent().unwrap()).unwrap();
    w.git(
        &app,
        &["worktree", "add", "-q", holder.to_str().unwrap(), "main"],
    );
    let mut helper = w.sleeper(&holder);
    std::thread::sleep(Duration::from_millis(150));
    let r = w.wt(&["main", "app", "--apply", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let row = &r.json()["result"]["rows"][0];
    assert_eq!(row["action"], "left_alone", "{row}");
    let why = row["why"].as_str().unwrap();
    assert!(
        why.contains(&format!("is in use by sleep:{}", helper.pid()))
            && why.contains("would leave that work on a detached HEAD"),
        "{why}"
    );
    assert_eq!(branch_of(&w, &holder), "main", "not detached");
    assert_eq!(
        branch_of(&w, &app),
        "feature/x",
        "the parent was left alone"
    );
    assert!(w.log_lines().iter().all(|l| l["event"] != "main"));

    helper.stop();
    // The caller standing in that worktree is not a holder.
    let r = w.wt_in(&holder, &["main", "app", "--apply", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.json()["result"]["rows"][0]["action"], "switched");
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &holder), "");
}

#[test]
fn a_terminated_wt_takes_its_running_child_with_it() {
    // Children run in their own process group, so the signal that ends `wt` does not reach
    // them by itself, and the time limit that would end them lives in `wt`.
    let mut w = old_world();
    w.repo("app");
    new(&w, "app", "self/signal");
    let pid_file = w.root.join("child.pid");
    w.fake_program(
        "slow-mux",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 300\n",
            pid_file.display()
        ),
    );
    w.set("in_use", "crontab = false\npane_snapshot = [\"slow-mux\"]");
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let _ = std::fs::remove_file(&pid_file);
        let mut wt = w.spawn_wt(&w.root, &["ls"]);
        let started = Instant::now();
        let child: i32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|t| t.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the pane command never started"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(wt::inuse::procs::alive(child));
        // SAFETY: a signal to the `wt` process this test started.
        unsafe {
            libc::kill(wt.id() as libc::pid_t, signal);
        }
        let status = wt.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(signal),
            "wt ends by the signal, as it would without the handler"
        );
        let started = Instant::now();
        while wt::inuse::procs::alive(child) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the child {child} outlived wt after signal {signal}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

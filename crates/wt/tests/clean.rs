//! `wt clean` against temporary repositories: a dry run changes nothing; `--apply`
//! prunes, removes through the checked path (never forced), moves strays and tidies.

mod common;

use common::World;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn new(w: &World, repo: &str, branch: &str) -> PathBuf {
    w.wt(&["new", repo, branch]).ok().path()
}

fn registered(w: &World, repo: &Path, path: &Path) -> bool {
    w.git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .any(|l| l == format!("worktree {}", path.display()))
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

struct Layout {
    app: PathBuf,
    finished: PathBuf,
    unfinished: PathBuf,
    dirty: PathBuf,
    stray: PathBuf,
    gone: PathBuf,
}

/// One repo with a row of every kind: remove, keep (unfinished), keep (dirty), move, prune.
/// Folder names are short on purpose: a name of ten or more characters also counts as "in use"
/// when any process on the machine names a folder called the same, and the tests of this
/// file run side by side.
fn layout(w: &World) -> Layout {
    let app = w.repo("app");
    let finished = new(w, "app", "f/done");
    let unfinished = new(w, "app", "f/open");
    w.commit(&unfinished, "work.txt", "not merged\n");
    let dirty = new(w, "app", "f/dirty");
    std::fs::write(dirty.join("notes.md"), "untracked\n").unwrap();
    let stray = w.repos.join(".strays/s1");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "f/stray",
            stray.to_str().unwrap(),
        ],
    );
    w.commit(&stray, "s.txt", "stray work\n");
    let gone = new(w, "app", "f/gone");
    std::fs::remove_dir_all(&gone).unwrap();
    Layout {
        app,
        finished,
        unfinished,
        dirty,
        stray,
        gone,
    }
}

#[test]
fn c1_clean_without_apply_changes_nothing() {
    let w = old_world();
    let l = layout(&w);
    let before = w.fingerprint();
    let worktrees_before = w.git(&l.app, &["worktree", "list", "--porcelain"]);
    let branches_before = w.git(&l.app, &["branch", "--list"]);

    let r = w.wt(&["clean"]);
    r.ok();
    assert!(
        r.stdout
            .contains("\n5 worktrees: 1 prune, 1 remove, 1 move, 2 keep\n"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains(
            "Dry run. `wt clean --apply` removes the REMOVE rows (branches are kept), moves the MOVE rows to worktrees/<repo>/<slug>, and prunes the missing ones. KEEP rows are not touched."
        ),
        "{}",
        r.stdout
    );
    for head in ["PRUNE · 1", "REMOVE · 1", "MOVE · 1", "KEEP · 2"] {
        assert!(r.stdout.contains(head), "{head}: {}", r.stdout);
    }
    // the JSON form and a named repo are dry runs too
    let v = w.wt(&["clean", "--json"]).json();
    assert_eq!(v["result"]["applied"], false);
    assert_eq!(
        v["result"]["counts"],
        json!({"prune": 1, "remove": 1, "move": 1, "keep": 2})
    );
    assert!(v["result"]["rows"][0].get("result").is_none());
    w.wt(&["clean", "--repo", "app"]).ok();
    w.wt(&["clean", "--repo", "app", "--offline", "--json"])
        .ok();

    assert_eq!(w.fingerprint(), before, "nothing on disk changed");
    assert_eq!(
        w.git(&l.app, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );
    assert_eq!(w.git(&l.app, &["branch", "--list"]), branches_before);
    for p in [&l.finished, &l.unfinished, &l.dirty, &l.stray] {
        assert!(p.is_dir(), "{}", p.display());
    }
    assert!(registered(&w, &l.app, &l.gone), "not even pruned");
    assert!(
        w.log_lines().iter().all(|e| e["event"] == "new"),
        "nothing was logged"
    );
}

#[test]
fn c6_c7_c8_c16_apply_prunes_removes_moves_and_keeps() {
    let w = old_world();
    let l = layout(&w);
    let parent_head = w.git(&l.app, &["rev-parse", "HEAD"]);
    let r = w.wt(&["clean", "--apply"]);
    r.ok();
    let moved_to = w.worktrees.join("app/f-stray");
    assert!(
        r.stdout.ends_with(&format!(
            "\n1 pruned, 1 removed, 1 moved, 0 failed. Log: {}\n",
            w.state.join("log.jsonl").display()
        )),
        "{}",
        r.stdout
    );
    // removed: the finished one. Its branch stays.
    assert!(!l.finished.exists());
    assert!(branch_exists(&w, &l.app, "f/done"));
    // pruned
    assert!(!registered(&w, &l.app, &l.gone));
    assert!(branch_exists(&w, &l.app, "f/gone"));
    // moved, with its work
    assert!(!l.stray.exists());
    assert!(moved_to.join("s.txt").is_file());
    assert!(registered(&w, &l.app, &moved_to));
    // kept: unfinished and dirty
    assert!(l.unfinished.join("work.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(l.dirty.join("notes.md")).unwrap(),
        "untracked\n"
    );
    // the parent was not touched
    assert_eq!(w.git(&l.app, &["rev-parse", "HEAD"]), parent_head);
    assert_eq!(w.git(&l.app, &["branch", "--show-current"]), "main");
    // the log has one event per action
    let events: Vec<String> = w
        .log_lines()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_string())
        .filter(|e| e != "new")
        .collect();
    // rows are acted on in listing order, after the prune
    assert_eq!(events[0], "prune");
    let mut rest = events[1..].to_vec();
    rest.sort();
    assert_eq!(rest, ["move", "remove"]);
    let mv = w
        .log_lines()
        .into_iter()
        .find(|e| e["event"] == "move")
        .unwrap();
    assert_eq!(mv["path"], l.stray.to_str().unwrap());
    assert_eq!(mv["to"], moved_to.to_str().unwrap());
    assert_eq!(mv["branch"], "f/stray");
    // the folder the stray sat in is not on the tidy list and stays
    assert!(w.repos.join(".strays").is_dir());
    // a second run has nothing left to do
    let r = w.wt(&["clean", "--apply"]);
    r.ok();
    assert!(
        r.stdout
            .contains("3 worktrees: 0 prune, 0 remove, 0 move, 3 keep"),
        "{}",
        r.stdout
    );
}

#[test]
fn c3_apply_with_json_applies_and_reports_per_row() {
    let w = old_world();
    let l = layout(&w);
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["result"]["applied"], true);
    assert_eq!(
        v["result"]["done"],
        json!({"pruned": 1, "removed": 1, "moved": 1, "failed": 0, "skipped": 0})
    );
    let rows = v["result"]["rows"].as_array().unwrap();
    let result_of = |p: &Path| -> &Value {
        rows.iter()
            .find(|r| r["path"] == p.to_str().unwrap())
            .unwrap_or_else(|| panic!("no row for {}", p.display()))
    };
    assert_eq!(result_of(&l.finished)["result"], "removed");
    assert_eq!(result_of(&l.gone)["result"], "pruned");
    assert_eq!(result_of(&l.stray)["result"], "moved");
    assert_eq!(
        result_of(&l.stray)["to"],
        w.worktrees.join("app/f-stray").to_str().unwrap()
    );
    assert_eq!(result_of(&l.dirty)["result"], "kept");
    assert_eq!(result_of(&l.unfinished)["result"], "kept");
    assert!(!l.finished.exists(), "v1 applied nothing with --json");
}

#[test]
fn k8_k18_a_worktree_with_a_process_inside_survives_clean_apply() {
    let w = old_world();
    let app = w.repo("app");
    let used = new(&w, "app", "feature/finished-but-in-use");
    let free = new(&w, "app", "feature/finished");
    let helper = w.sleeper(&used);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    let v = r.json();
    let row = v["result"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["path"] == used.to_str().unwrap())
        .unwrap();
    assert_eq!(row["action"], "keep");
    assert_eq!(row["why"], format!("in use by sleep:{}", helper.pid()));
    assert_eq!(row["result"], "kept");
    assert!(used.is_dir() && registered(&w, &app, &used));
    assert!(!free.exists());
    drop(helper);
}

#[test]
fn c10_rows_are_checked_again_right_before_each_removal() {
    // The pane snapshot command stands in for "the world changed after the listing": its first
    // call (the listing) reports nothing; its later calls (the re-check before each removal)
    // report a pane inside one worktree and drop a new file into another.
    let mut w = old_world();
    w.repo("app");
    let claimed = new(&w, "app", "a/claimed-after-the-listing");
    let edited = new(&w, "app", "b/edited-after-the-listing");
    let quiet = new(&w, "app", "c/quiet");
    let marker = w.root.join("first-call-done");
    w.fake_program(
        "late-mux",
        &format!(
            "#!/bin/sh\nif [ -e '{m}' ]; then echo late > '{e}/late.txt'; echo '{{\"panes\":[{{\"pane_id\":\"p9\",\"cwd\":\"{c}\"}}]}}'; else : > '{m}'; echo '{{\"panes\":[]}}'; fi\n",
            m = marker.display(),
            e = edited.display(),
            c = claimed.display()
        ),
    );
    w.set("in_use", "crontab = false\npane_snapshot = [\"late-mux\"]");
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    let v = r.json();
    let rows = v["result"]["rows"].as_array().unwrap();
    let row = |p: &Path| {
        rows.iter()
            .find(|r| r["path"] == p.to_str().unwrap())
            .unwrap()
    };
    // all three were REMOVE rows in the listing
    for p in [&claimed, &edited, &quiet] {
        assert_eq!(row(p)["action"], "remove");
    }
    assert_eq!(row(&claimed)["result"], "skipped");
    assert_eq!(
        row(&claimed)["error"],
        "changed since the listing: now keep (in use by late-mux:p9)"
    );
    assert_eq!(row(&edited)["result"], "skipped");
    assert_eq!(
        row(&edited)["error"],
        "changed since the listing: now keep (1 untracked)"
    );
    assert_eq!(row(&quiet)["result"], "removed");
    assert!(claimed.is_dir());
    assert_eq!(
        std::fs::read_to_string(edited.join("late.txt")).unwrap(),
        "late\n",
        "work that appeared after the listing is not deleted"
    );
    assert!(!quiet.exists());
    assert_eq!(v["result"]["done"]["skipped"], 2);
}

#[test]
fn c7_c12_c13_k14_a_refused_removal_is_reported_and_never_forced() {
    let w = old_world();
    let app = w.repo("app");
    let a = new(&w, "app", "feature/a");
    let b = new(&w, "app", "feature/b");
    // a git that refuses every `worktree remove`
    let calls = w.spy_git("worktree remove");
    let r = w.wt(&["clean", "--apply"]);
    assert_eq!(r.code, 1, "non-zero when a row failed\n{}", r.stdout);
    assert!(
        r.stdout
            .contains("  FAILED remove worktrees/app/feature-a: git worktree remove"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("boom from the fake git"), "{}", r.stdout);
    assert!(
        r.stdout.contains("0 pruned, 0 removed, 0 moved, 2 failed."),
        "{}",
        r.stdout
    );
    assert!(a.is_dir() && b.is_dir());
    assert!(registered(&w, &app, &a));
    // v1 repeated the removal with --force when its own check saw nothing unsaved.
    let seen = std::fs::read_to_string(calls).unwrap();
    let removals: Vec<&str> = seen
        .lines()
        .filter(|l| l.contains("worktree remove"))
        .collect();
    assert_eq!(removals.len(), 2, "one attempt per row: {removals:?}");
    assert!(
        removals.iter().all(|l| !l.contains("--force")),
        "{removals:?}"
    );
    let v = w.wt(&["clean", "--apply", "--json"]);
    assert_eq!(v.code, 1);
    assert_eq!(v.json()["ok"], false);
    assert_eq!(v.json()["result"]["done"]["failed"], 2);
}

#[test]
fn c11_k10_a_stale_lock_is_released_and_a_live_one_is_kept() {
    let w = old_world();
    let app = w.repo("app");
    let stale = new(&w, "app", "lock/stale");
    let live = new(&w, "app", "lock/live");
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            "agent session (pid 99999999)",
            stale.to_str().unwrap(),
        ],
    );
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            "kept on purpose",
            live.to_str().unwrap(),
        ],
    );
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    assert!(!stale.exists(), "v1 could never reach its stale-lock code");
    assert!(live.is_dir());
    let events: Vec<Value> = w
        .log_lines()
        .into_iter()
        .filter(|e| e["event"] == "unlock" || e["event"] == "remove")
        .collect();
    assert_eq!(events[0]["event"], "unlock");
    assert_eq!(events[1]["event"], "remove");
    let row = r.json()["result"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["path"] == live.to_str().unwrap())
        .cloned()
        .unwrap();
    assert_eq!(row["why"], "locked: kept on purpose");
}

#[test]
fn c15_k16_empty_container_folders_are_tidied_and_nothing_else() {
    let w = old_world();
    let app = w.repo("app");
    let other = w.repo("other");
    let only = new(&w, "app", "feature/only");
    let kept = new(&w, "other", "feature/kept");
    w.commit(&kept, "k.txt", "unfinished\n");
    // empty containers from the default list
    let legacy = w.repos.join(".worktrees");
    let harness_dir = app.join(".claude/worktrees");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::create_dir_all(&harness_dir).unwrap();
    // an empty folder that is not on the list, and a listed one that is not empty
    let unrelated = w.repos.join("empty-but-not-listed");
    std::fs::create_dir_all(&unrelated).unwrap();
    let busy = other.join(".claude/worktrees");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("note.txt"), "x").unwrap();
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    assert!(!only.exists());
    assert!(!w.worktrees.join("app").exists(), "the repo's empty folder");
    assert!(w.worktrees.join("other").is_dir());
    assert!(!legacy.exists() && !harness_dir.exists());
    assert!(app.join(".claude").is_dir(), "only the listed folder goes");
    assert!(unrelated.is_dir());
    assert!(busy.join("note.txt").is_file());
    assert!(w.worktrees.is_dir() && w.repos.is_dir());
    let tidied: Vec<String> = r.json()["result"]["tidied"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(tidied.contains(&w.worktrees.join("app").display().to_string()));
    assert_eq!(tidied.len(), 3, "{tidied:?}");
}

#[test]
fn c2_c17_repo_can_repeat_and_a_repo_outside_the_roots_is_refused() {
    let w = old_world();
    w.repo("app");
    w.repo("other");
    w.repo("third");
    let a = new(&w, "app", "x");
    let o = new(&w, "other", "x");
    let t = new(&w, "third", "x");
    let r = w.wt(&["clean", "--apply", "--repo", "app", "--repo=other"]);
    r.ok();
    assert!(!a.exists() && !o.exists());
    assert!(t.is_dir(), "a repo that was not named is not touched");
    // v1 raised a KeyError here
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
        vec!["clean", "--repo", foreign.to_str().unwrap(), "--json"],
        vec![
            "clean",
            "--apply",
            "--repo",
            foreign.to_str().unwrap(),
            "--json",
        ],
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 5, "{args:?}");
        assert_eq!(r.json()["error"]["code"], "outside_roots");
    }
    assert!(foreign_wt.is_dir());
    assert_eq!(w.wt(&["clean", "--repo", "nope"]).code, 6);
}

#[test]
fn k17_a_stray_outside_every_root_is_kept_and_never_moved() {
    let w = old_world();
    let app = w.repo("app");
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
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    let row = &r.json()["result"]["rows"][0];
    assert_eq!(row["action"], "keep");
    assert_eq!(row["why"], "outside the configured roots");
    assert!(outside.join("README.md").is_file());
    assert!(registered(&w, &app, &outside));
}

/// A stray worktree with one commit and a transcript folder under the fake home, as the harness
/// names it. Returns (stray, the transcript folder's name). `name` is short on purpose (see
/// `layout`).
fn stray_with_history(w: &World, app: &Path, name: &str) -> (PathBuf, String) {
    let stray = w.repos.join(".strays").join(name);
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    w.git(
        app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("h/{name}"),
            stray.to_str().unwrap(),
        ],
    );
    w.commit(&stray, "h.txt", "work\n");
    let old_dir = w.home.join(".claude/projects").join(encode(&stray));
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("s1.jsonl"), "{}\n").unwrap();
    (stray.clone(), encode(&stray))
}

fn encode(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[test]
fn c9_s4_a_moved_worktree_keeps_its_transcript_folder_reachable() {
    let mut w = old_world();
    let app = w.repo("app");
    let (_, old_name) = stray_with_history(&w, &app, "on");
    // The link is written into the harness's own folder, so it is opt-in.
    w.set("harness.claude", "resume_links = true");
    let r = w.wt(&["clean", "--apply"]);
    r.ok();
    let dest = w.worktrees.join("app/h-on");
    assert!(dest.is_dir(), "{}\n{}", r.stdout, r.stderr);
    assert!(dest.join("h.txt").is_file());
    let link = w.home.join(".claude/projects").join(encode(&dest));
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        PathBuf::from(old_name),
        "a relative link to the old folder's name"
    );
    assert!(link.join("s1.jsonl").is_file());
}

#[test]
fn c9_by_default_a_move_writes_nothing_into_the_harness_folder() {
    let w = old_world();
    let app = w.repo("app");
    let (_, old_name) = stray_with_history(&w, &app, "off");
    let listing = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let projects = w.home.join(".claude/projects");
    let home_before = w.fingerprint();
    let r = w.wt(&["clean", "--apply"]);
    r.ok();
    assert!(
        w.worktrees.join("app/h-off/h.txt").is_file(),
        "{}\n{}",
        r.stdout,
        r.stderr
    );
    assert_eq!(listing(&projects), vec![old_name], "no link was added");
    let home_only = |lines: Vec<String>| -> Vec<String> {
        let home = w.home.to_string_lossy().into_owned();
        lines.into_iter().filter(|l| l.contains(&home)).collect()
    };
    assert_eq!(
        home_only(w.fingerprint()),
        home_only(home_before),
        "nothing under the home folder changed"
    );
}

#[test]
fn a_folder_that_cannot_be_read_is_not_gone() {
    use std::os::unix::fs::PermissionsExt;
    // A worktree on a volume that is not mounted, or in a folder without permission, cannot
    // be looked at. git reads that as "does not exist" and `git worktree prune` would drop the
    // registration. Here it is an unknown fact: the row is kept and nothing in the repo is
    // pruned.
    let w = old_world();
    let app = w.repo("app");
    let hidden = new(&w, "app", "f/hidden");
    w.commit(&hidden, "work.txt", "not merged\n");
    let gone = new(&w, "app", "f/gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let container = w.worktrees.join("vault");
    std::fs::create_dir_all(&container).unwrap();
    // The hidden one lives in its own folder so that only it becomes unreadable.
    let moved = container.join("hidden");
    w.git(
        &app,
        &[
            "worktree",
            "move",
            hidden.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    let restore = |mode: u32| {
        std::fs::set_permissions(&container, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    restore(0o000);
    if std::fs::symlink_metadata(&moved).is_ok() {
        restore(0o755);
        eprintln!("note: running with rights that ignore folder permissions; nothing to test");
        return;
    }
    let dry = w.wt(&["clean", "--json"]);
    let applied = w.wt(&["clean", "--apply", "--json"]);
    let rm = w.wt(&[
        "rm", "app", "f/hidden", "--json", "--force", "--reason", "test",
    ]);
    let again = w.wt(&["new", "app", "f/hidden", "--no-fetch", "--json"]);
    restore(0o755);

    dry.ok();
    let v = dry.json();
    let row = |path: &Path| -> Value {
        v["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| {
                r["path"]
                    .as_str()
                    .unwrap()
                    .ends_with(path.file_name().unwrap().to_str().unwrap())
            })
            .cloned()
            .unwrap()
    };
    assert_eq!(row(&moved)["action"], "keep", "{}", row(&moved));
    assert_eq!(row(&moved)["why"], "unknown: [folder]");
    assert_eq!(row(&moved)["state"], "ok", "not reported as missing");
    assert_eq!(row(&gone)["action"], "prune");

    // --apply: nothing is pruned while a folder of the repo cannot be read
    applied.ok();
    let a = applied.json();
    assert_eq!(a["result"]["done"]["pruned"], 0, "{a}");
    assert_eq!(a["result"]["done"]["skipped"], 1);
    assert!(
        applied
            .stdout
            .contains("and pruning would drop its registration too"),
        "{}",
        applied.stdout
    );
    assert!(
        registered(&w, &app, &moved),
        "the registration is still there"
    );
    assert!(registered(&w, &app, &gone), "nothing was pruned");
    assert!(moved.join("README.md").is_file());
    // rm: a fact that could not be read; --force does not override it
    assert_eq!(rm.code, 9, "{}", rm.stderr);
    assert_eq!(rm.json()["error"]["unknown"], json!(["folder"]));
    // new: does not prune the registration to make room
    assert_eq!(again.code, 9, "{}", again.stderr);
    assert!(again.stderr.contains("cannot be read"), "{}", again.stderr);

    // readable again: the gone one is pruned, the other one is an ordinary row
    let r = w.wt(&["clean", "--apply", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["done"]["pruned"], 1);
    assert!(!registered(&w, &app, &gone));
    assert!(registered(&w, &app, &moved));
    assert!(moved.join("work.txt").is_file());
}

#[test]
fn c18_k19_clean_never_deletes_a_branch_a_tag_or_a_stash() {
    let w = old_world();
    let app = w.repo("app");
    let done = new(&w, "app", "feature/done");
    w.git(&app, &["tag", "v1"]);
    std::fs::write(app.join("README.md"), "stash me\n").unwrap();
    w.git(&app, &["stash", "push", "-q", "-m", "mine"]);
    let refs_before = w.git(&app, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    w.wt(&["clean", "--apply"]).ok();
    assert!(!done.exists());
    assert_eq!(
        w.git(&app, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        refs_before
    );
    assert!(w.git(&app, &["stash", "list"]).contains("mine"));
}

#[test]
fn c8_a_move_that_git_refuses_is_a_failed_row() {
    // A move across file systems fails in git; any failed move is reported the same way.
    let w = old_world();
    let app = w.repo("app");
    let stray = w.repos.join(".strays/s1");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "f/stray",
            stray.to_str().unwrap(),
        ],
    );
    w.commit(&stray, "s.txt", "stray work\n");
    w.spy_git("worktree move");
    let r = w.wt(&["clean", "--apply", "--json"]);
    assert_eq!(r.code, 1);
    let v = r.json();
    let row = &v["result"]["rows"][0];
    assert_eq!(row["action"], "move");
    assert_eq!(row["result"], "failed");
    assert!(row["error"]
        .as_str()
        .unwrap()
        .contains("boom from the fake git"));
    assert!(stray.join("s.txt").is_file(), "still where it was");
    assert!(registered(&w, &app, &stray));
    assert!(w.log_lines().iter().all(|e| e["event"] != "move"));
}

#[test]
fn k7_pruning_a_gone_worktree_keeps_commits_that_were_on_no_branch() {
    let w = old_world();
    let app = w.repo("app");
    let by_clean = new(&w, "app", "gone/one");
    let by_rm = new(&w, "app", "gone/two");
    let on_branch = new(&w, "app", "gone/three");
    let mut lost = Vec::new();
    for p in [&by_clean, &by_rm] {
        w.git(p, &["switch", "-q", "--detach"]);
        lost.push(w.commit(p, "only-here.txt", "x\n"));
    }
    for p in [&by_clean, &by_rm, &on_branch] {
        std::fs::remove_dir_all(p).unwrap();
    }
    let r = w.wt(&["rm", by_rm.to_str().unwrap(), "--json"]);
    r.ok();
    let rescue = r.json()["result"]["rescue_ref"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(w.git(&app, &["rev-parse", &rescue]), lost[1]);
    w.wt(&["clean", "--apply"]).ok();
    let refs = w.git(
        &app,
        &["for-each-ref", "--format=%(objectname)", "refs/wt/rescue"],
    );
    let kept: Vec<&str> = refs.lines().collect();
    assert_eq!(
        kept.len(),
        2,
        "one per detached worktree, none for the branch: {refs}"
    );
    assert!(kept.contains(&lost[0].as_str()) && kept.contains(&lost[1].as_str()));
    assert!(!registered(&w, &app, &by_clean) && !registered(&w, &app, &on_branch));
    assert_eq!(
        w.log_lines()
            .iter()
            .filter(|e| e["event"] == "rescue")
            .count(),
        2
    );
}

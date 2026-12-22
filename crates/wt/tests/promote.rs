//! `wt promote` and `wt demote` against temporary repositories.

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

fn branch_of(w: &World, dir: &Path) -> String {
    w.git(dir, &["branch", "--show-current"])
}

fn marker(w: &World, repo: &str) -> Option<Value> {
    let text = std::fs::read_to_string(w.state.join(format!("promoted-{repo}.json"))).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

fn code(run: &common::Run) -> String {
    run.json()["error"]["code"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn v1_v12_w1_w9_promote_and_demote_round_trip() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/ACME-123");
    let tip = w.commit(&made, "work.txt", "on the branch\n");

    let r = w.wt(&["promote", "app", "feature/ACME-123"]);
    r.ok();
    assert_eq!(r.stdout, "", "one sentence on stderr");
    assert_eq!(
        r.stderr,
        format!(
            "{} is now on feature/ACME-123. {} is detached until `wt demote app`.\n",
            app.display(),
            made.display()
        )
    );
    assert_eq!(branch_of(&w, &app), "feature/ACME-123");
    assert!(app.join("work.txt").is_file());
    assert_eq!(branch_of(&w, &made), "", "the worktree is detached");
    assert_eq!(w.git(&made, &["rev-parse", "HEAD"]), tip);
    // The marker has the v1 fields plus the repo path
    let m = marker(&w, "app").unwrap();
    assert_eq!(m["branch"], "feature/ACME-123");
    assert_eq!(m["worktree"], made.to_str().unwrap());
    assert_eq!(m["main"], "main");
    assert_eq!(m["repo_path"], app.to_str().unwrap());
    assert!(m["at"].is_string());
    let ev = w.log_lines().last().cloned().unwrap();
    assert_eq!(ev["event"], "promote");
    assert_eq!(ev["repo"], "app");
    assert_eq!(ev["branch"], "feature/ACME-123");
    assert_eq!(ev["worktree"], made.to_str().unwrap());
    // `wt main` leaves a promoted parent alone
    let r = w.wt(&["main", "app", "--apply"]);
    assert!(
        r.stdout.contains("promoted feature/ACME-123"),
        "{}",
        r.stdout
    );
    assert_eq!(branch_of(&w, &app), "feature/ACME-123");

    // work done in the parent while promoted
    let newer = w.commit(&app, "more.txt", "made in the parent\n");

    // REPO defaults to the repo of the current folder
    let r = w.wt_in(&app, &["demote"]);
    r.ok();
    assert_eq!(r.stdout, "", "one output contract, nothing on stdout");
    assert_eq!(
        r.stderr,
        format!(
            "{} is back on main; feature/ACME-123 is in {}.\n",
            app.display(),
            made.display()
        )
    );
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &made), "feature/ACME-123");
    assert_eq!(w.git(&made, &["rev-parse", "HEAD"]), newer);
    assert!(made.join("more.txt").is_file());
    assert!(marker(&w, "app").is_none(), "the marker is deleted");
    let ev = w.log_lines().last().cloned().unwrap();
    assert_eq!(ev["event"], "demote");
    assert_eq!(ev["worktree"], made.to_str().unwrap());
    let r = w.wt(&["demote", "app", "--json"]);
    assert_eq!(r.code, 7);
    assert!(r.stderr.contains("has nothing promoted"), "{}", r.stderr);
    assert!(r.stderr.contains("wt main app --apply"));
}

#[test]
fn v1_a_worktree_path_works_and_json_reports_the_result() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    let r = w.wt(&["promote", made.to_str().unwrap(), "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["command"], "promote");
    assert_eq!(
        v["result"],
        json!({"repo": "app", "branch": "feature/x", "worktree": made, "parent_branch": "feature/x", "carried": false})
    );
    let r = w.wt(&["demote", "app", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["parent_branch"], "main");
    assert_eq!(r.json()["result"]["worktree"], made.to_str().unwrap());
    // a folder inside the worktree is not its top folder
    std::fs::create_dir_all(made.join("sub")).unwrap();
    let r = w.wt(&["promote", made.join("sub").to_str().unwrap()]);
    assert_eq!(r.code, 6);
    // and a parent is not a worktree
    assert_eq!(w.wt(&["promote", app.to_str().unwrap()]).code, 5);
    assert_eq!(branch_of(&w, &app), "main");
}

#[test]
fn v3_v4_v5_v6_promote_refuses_when_a_precondition_does_not_hold() {
    let w = old_world();
    let app = w.repo("app");
    let a = new(&w, "app", "feature/a");
    let b = new(&w, "app", "feature/b");

    // Tracked changes in the parent; untracked files are fine
    std::fs::write(app.join("README.md"), "changed\n").unwrap();
    let r = w.wt(&["promote", "app", "feature/a", "--json"]);
    assert_eq!(r.code, 3);
    assert_eq!(code(&r), "unsaved");
    assert!(r.stderr.contains("1 uncommitted changes"), "{}", r.stderr);
    w.git(&app, &["checkout", "-q", "--", "README.md"]);
    std::fs::write(app.join("scratch.txt"), "untracked\n").unwrap();

    // A detached worktree has no branch to promote
    let det = new(&w, "app", "feature/detached");
    w.git(&det, &["switch", "-q", "--detach"]);
    let r = w.wt(&["promote", det.to_str().unwrap(), "--json"]);
    assert_eq!(r.code, 7);
    assert!(r.stderr.contains("has no branch"), "{}", r.stderr);

    // the default branch itself
    assert_eq!(w.wt(&["promote", "app", "main"]).code, 7);
    // a branch that exists nowhere
    assert_eq!(w.wt(&["promote", "app", "feature/nowhere"]).code, 6);

    // One promoted branch per repo
    w.wt(&["promote", "app", "feature/a"]).ok();
    let r = w.wt(&["promote", "app", "feature/b", "--json"]);
    assert_eq!(r.code, 7);
    assert_eq!(code(&r), "conflict");
    assert!(
        r.stderr
            .contains("app already has feature/a promoted. Run `wt demote app` first."),
        "{}",
        r.stderr
    );
    assert_eq!(branch_of(&w, &b), "feature/b");
    // As in v1, the untracked file that promote allowed now counts as work on the branch
    assert_eq!(w.wt(&["demote", "app"]).code, 3);
    std::fs::remove_file(app.join("scratch.txt")).unwrap();
    w.wt(&["demote", "app"]).ok();

    // The parent must be on its default branch
    w.git(&app, &["switch", "-q", "-c", "side"]);
    let r = w.wt(&["promote", "app", "feature/b", "--json"]);
    assert_eq!(r.code, 7);
    assert!(
        r.stderr
            .contains("is on side, not main. Run `wt main app --apply` first."),
        "{}",
        r.stderr
    );
    assert!(marker(&w, "app").is_none());
    assert_eq!(branch_of(&w, &a), "feature/a");
    assert_eq!(branch_of(&w, &b), "feature/b");
}

#[test]
fn v7_v10_w3_w8_carry_moves_uncommitted_work_and_only_that() {
    let w = old_world();
    let app = w.repo("app");
    // someone else's stash, in the list all worktrees share
    let other = new(&w, "app", "feature/other");
    std::fs::write(other.join("README.md"), "someone else's stash\n").unwrap();
    w.git(&other, &["stash", "push", "-q", "-m", "not ours"]);

    let made = new(&w, "app", "feature/wip");
    std::fs::write(made.join("README.md"), "half-done change\n").unwrap();
    std::fs::write(made.join("new-file.txt"), "untracked\n").unwrap();

    // Without --carry it refuses and changes nothing
    let r = w.wt(&["promote", "app", "feature/wip", "--json"]);
    assert_eq!(r.code, 3);
    assert!(r.stderr.contains("pass --carry"), "{}", r.stderr);
    assert_eq!(branch_of(&w, &made), "feature/wip");
    assert_eq!(branch_of(&w, &app), "main");

    let r = w.wt(&["promote", "app", "feature/wip", "--carry", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["carried"], true);
    assert_eq!(
        std::fs::read_to_string(app.join("README.md")).unwrap(),
        "half-done change\n"
    );
    assert_eq!(
        std::fs::read_to_string(app.join("new-file.txt")).unwrap(),
        "untracked\n"
    );
    assert_eq!(
        w.git(&made, &["status", "--porcelain"]),
        "",
        "moved, not copied"
    );
    // Exactly our stash was applied and dropped; the other entry is still there
    let stashes = w.git(&app, &["stash", "list"]);
    assert_eq!(stashes.lines().count(), 1, "{stashes}");
    assert!(stashes.contains("not ours"), "{stashes}");
    assert!(w
        .log_lines()
        .iter()
        .any(|e| e["event"] == "stash" && e["for"] == "promote"));

    // demote refuses uncommitted work in the parent without --carry
    let r = w.wt(&["demote", "app", "--json"]);
    assert_eq!(r.code, 3);
    assert!(r
        .stderr
        .contains("pass --carry to move it into the worktree"));
    assert_eq!(branch_of(&w, &app), "feature/wip");
    assert!(marker(&w, "app").is_some());

    // With --carry the work goes back into the worktree
    let r = w.wt(&["demote", "app", "--carry", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["carried"], true);
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &made), "feature/wip");
    assert_eq!(
        std::fs::read_to_string(made.join("README.md")).unwrap(),
        "half-done change\n"
    );
    assert!(made.join("new-file.txt").is_file());
    assert_eq!(w.git(&app, &["status", "--porcelain"]), "");
    let stashes = w.git(&app, &["stash", "list"]);
    assert_eq!(stashes.lines().count(), 1, "{stashes}");
    assert!(stashes.contains("not ours"));
}

#[test]
fn v8_promote_refuses_a_worktree_another_process_is_working_in() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/busy");
    let mut helper = w.sleeper(&made);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = w.wt(&["promote", "app", "feature/busy", "--json"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    assert_eq!(code(&r), "in_use");
    assert_eq!(r.json()["error"]["holders"][0]["pid"], helper.pid());
    assert!(
        r.stderr
            .contains("would leave that work on a detached HEAD"),
        "{}",
        r.stderr
    );
    assert_eq!(branch_of(&w, &made), "feature/busy", "not detached");
    assert_eq!(branch_of(&w, &app), "main");
    assert!(marker(&w, "app").is_none());
    helper.stop();
    w.wt(&["promote", "app", "feature/busy"]).ok();
}

#[test]
fn v2_w7_a_branch_without_a_worktree_gets_one_on_demote() {
    let w = old_world();
    let app = w.repo("app");
    w.git(&app, &["branch", "feature/no-worktree"]);
    let r = w.wt(&["promote", "app", "feature/no-worktree", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["worktree"], Value::Null);
    assert_eq!(branch_of(&w, &app), "feature/no-worktree");
    assert_eq!(marker(&w, "app").unwrap()["worktree"], Value::Null);
    let r = w.wt(&["demote", "app"]);
    r.ok();
    assert_eq!(r.stdout, "", "the new path is not printed on stdout");
    let made = w.worktrees.join("app/feature-no-worktree");
    assert_eq!(branch_of(&w, &made), "feature/no-worktree");
    assert_eq!(branch_of(&w, &app), "main");
    assert!(r.stderr.contains(made.to_str().unwrap()), "{}", r.stderr);
}

#[test]
fn w7_a_recorded_worktree_that_is_gone_is_replaced() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    w.wt(&["promote", "app", "feature/x"]).ok();
    w.git(
        &app,
        &["worktree", "remove", "--force", made.to_str().unwrap()],
    );
    w.wt(&["demote", "app"]).ok();
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(
        branch_of(&w, &made),
        "feature/x",
        "recreated at the same place"
    );
    assert!(marker(&w, "app").is_none());
}

#[test]
fn w4_q4_demote_checks_the_marker_against_the_parent() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    w.wt(&["promote", "app", "feature/x"]).ok();
    // someone switched the parent to a third branch by hand
    w.git(&app, &["switch", "-q", "-c", "side"]);
    let r = w.wt(&["demote", "app", "--json"]);
    assert_eq!(r.code, 7, "{}", r.stderr);
    assert_eq!(code(&r), "conflict");
    assert!(
        r.stderr
            .contains("is on side, but the marker says feature/x was promoted"),
        "{}",
        r.stderr
    );
    assert_eq!(branch_of(&w, &app), "side", "v1 would have switched it");
    assert_eq!(branch_of(&w, &made), "");
    assert!(marker(&w, "app").is_some());
    // ... or back to the default branch: demote finishes from there
    w.git(&app, &["switch", "-q", "main"]);
    w.wt(&["demote", "app"]).ok();
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &made), "feature/x");
    assert!(marker(&w, "app").is_none());
}

#[test]
fn w6_the_marker_stays_when_the_worktree_cannot_be_reattached() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    w.wt(&["promote", "app", "feature/x"]).ok();
    // the branch moves on in the parent, and the detached worktree gets a conflicting edit
    w.commit(&app, "README.md", "changed on the branch\n");
    std::fs::write(made.join("README.md"), "conflicting local edit\n").unwrap();
    let r = w.wt(&["demote", "app", "--json"]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(code(&r), "git_failed");
    assert!(
        r.stderr.contains("could not re-attach feature/x"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("the marker is kept"), "{}", r.stderr);
    assert_eq!(branch_of(&w, &app), "main");
    assert!(marker(&w, "app").is_some(), "v1 deleted the marker anyway");
    assert_eq!(
        std::fs::read_to_string(made.join("README.md")).unwrap(),
        "conflicting local edit\n"
    );
    // fix the cause, run it again
    w.git(&made, &["checkout", "-q", "--", "README.md"]);
    w.wt(&["demote", "app"]).ok();
    assert_eq!(branch_of(&w, &made), "feature/x");
    assert!(marker(&w, "app").is_none());
}

#[test]
fn dry_runs_change_nothing_and_repos_outside_the_roots_are_refused() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    let before = w.fingerprint();
    let r = w.wt(&["promote", "app", "feature/x", "--dry-run", "--json"]);
    r.ok();
    assert_eq!(r.json()["result"]["dry_run"], true);
    assert_eq!(w.fingerprint(), before);
    assert_eq!(branch_of(&w, &app), "main");
    w.wt(&["promote", "app", "feature/x"]).ok();
    let promoted = w.fingerprint();
    let r = w.wt(&["demote", "app", "--dry-run", "--json"]);
    r.ok();
    assert_eq!(w.fingerprint(), promoted);
    assert_eq!(branch_of(&w, &app), "feature/x");
    assert_eq!(branch_of(&w, &made), "");
    w.wt(&["demote", "app"]).ok();

    // A repo that is not under the repos root
    let foreign = w.repo_at(&w.root.join("elsewhere/foreign"));
    w.git(&foreign, &["branch", "x"]);
    let r = w.wt(&["promote", foreign.to_str().unwrap(), "x", "--json"]);
    assert_eq!(r.code, 5);
    assert_eq!(branch_of(&w, &foreign), "main");
    assert_eq!(w.wt_in(&foreign, &["demote"]).code, 5);
}

#[test]
fn v11_a_marker_of_another_repo_with_the_same_folder_name_is_not_overwritten() {
    let w = old_world();
    let app = w.repo("app");
    new(&w, "app", "feature/x");
    std::fs::write(
        w.state.join("promoted-app.json"),
        json!({"branch": "other", "worktree": null, "main": "main", "repo_path": w.root.join("elsewhere/app")})
            .to_string(),
    )
    .unwrap();
    let r = w.wt(&["promote", "app", "feature/x", "--json"]);
    assert_eq!(r.code, 7, "{}", r.stderr);
    assert!(r.stderr.contains("belongs to another repo"), "{}", r.stderr);
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(marker(&w, "app").unwrap()["branch"], "other");
    assert_eq!(w.wt(&["demote", "app"]).code, 7);
}

#[test]
fn v9_a_failed_switch_in_the_parent_puts_the_worktree_and_its_work_back() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    std::fs::write(made.join("README.md"), "uncommitted\n").unwrap();
    std::fs::write(made.join("draft.txt"), "untracked\n").unwrap();
    // a git that refuses to switch branches in the parent only
    w.spy_git(&format!("switch {}", app.display()));
    let r = w.wt(&["promote", "app", "feature/x", "--carry", "--json"]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(code(&r), "git_failed");
    assert!(
        r.stderr.contains("could not check out feature/x"),
        "{}",
        r.stderr
    );
    assert_eq!(branch_of(&w, &app), "main");
    assert_eq!(branch_of(&w, &made), "feature/x", "re-attached");
    assert_eq!(
        std::fs::read_to_string(made.join("README.md")).unwrap(),
        "uncommitted\n"
    );
    assert!(made.join("draft.txt").is_file());
    assert_eq!(
        w.git(&app, &["stash", "list"]),
        "",
        "the stash was put back and dropped"
    );
    assert!(marker(&w, "app").is_none());
}

#[test]
fn w5_a_failed_switch_on_demote_does_not_leave_the_stash_behind() {
    let w = old_world();
    let app = w.repo("app");
    let made = new(&w, "app", "feature/x");
    w.wt(&["promote", "app", "feature/x"]).ok();
    std::fs::write(app.join("README.md"), "work done in the parent\n").unwrap();
    w.spy_git(&format!("switch main {}", app.display()));
    let r = w.wt(&["demote", "app", "--carry", "--json"]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains("the uncommitted work was put back"),
        "v1 ended here with the stash pushed and no word about it: {}",
        r.stderr
    );
    assert_eq!(branch_of(&w, &app), "feature/x");
    assert_eq!(
        std::fs::read_to_string(app.join("README.md")).unwrap(),
        "work done in the parent\n"
    );
    assert_eq!(w.git(&app, &["stash", "list"]), "");
    assert!(marker(&w, "app").is_some());
    assert_eq!(branch_of(&w, &made), "", "still detached");
}

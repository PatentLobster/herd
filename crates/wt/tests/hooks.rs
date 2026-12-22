//! The Claude Code worktree hooks (`wt hook create`, `wt hook remove`), `wt doctor` and
//! `wt integration show`, against a temporary home.

mod common;

use common::World;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn create(w: &World, payload: Value) -> common::Run {
    w.wt_stdin(&w.home, &["hook", "create"], &payload.to_string())
}

fn remove(w: &World, path: &Path) -> common::Run {
    w.wt_stdin(
        &w.home,
        &["hook", "remove"],
        &json!({"session_id": "s-1", "transcript_path": null, "cwd": w.home,
                "hook_event_name": "WorktreeRemove", "worktree_path": path})
        .to_string(),
    )
}

fn branch_of(w: &World, dir: &Path) -> String {
    w.git(dir, &["branch", "--show-current"])
}

// ── hook create ──────────────────────────────────────────────────────────────────

#[test]
fn y1_y4_hook_create_makes_a_worktree_and_prints_its_path_last() {
    let w = old_world();
    let app = w.repo("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    let r = create(
        &w,
        json!({"session_id": "s-1", "transcript_path": "/home/user/.claude/projects/p/s-1.jsonl",
               "cwd": app.join("src"), "hook_event_name": "WorktreeCreate", "name": "feature-auth"}),
    );
    r.ok();
    let want = w.worktrees.join("app/worktree-feature-auth");
    assert_eq!(r.stdout, format!("{}\n", want.display()), "only the path");
    assert_eq!(r.path(), want);
    assert_eq!(branch_of(&w, &want), "worktree-feature-auth");
    let ev = w.log_lines().last().cloned().unwrap();
    assert_eq!(ev["event"], "new");
    assert_eq!(ev["branch"], "worktree-feature-auth");
    // the same name again reuses the worktree
    let again = create(&w, json!({"cwd": app, "name": "feature-auth"}));
    assert_eq!(again.ok().path(), want);
}

#[test]
fn y2_y3_names_become_branches_by_the_configured_rules() {
    let mut w = old_world();
    let app = w.repo("app");
    // No name
    let r = create(&w, json!({"cwd": app}));
    let p = r.ok().path();
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("worktree-wt-")
            && name["worktree-wt-".len()..]
                .chars()
                .all(|c| c.is_ascii_digit()),
        "{name}"
    );
    // A name with a slash is the branch itself
    let p = create(&w, json!({"cwd": app, "name": "feature/login"}))
        .ok()
        .path();
    assert_eq!(branch_of(&w, &p), "feature/login");
    // ... and so is the name of an existing local branch
    w.git(&app, &["branch", "existing-branch"]);
    let p = create(&w, json!({"cwd": app, "name": "existing-branch"}))
        .ok()
        .path();
    assert_eq!(branch_of(&w, &p), "existing-branch");
    // ... and a name that matches a configured pattern (v1 had a ticket prefix compiled in)
    w.set(
        "branch",
        "hook_passthrough = [\"^ACME-[0-9]+\"]\nhook_prefix = \"agent/\"",
    );
    let p = create(&w, json!({"cwd": app, "name": "ACME-123-fix-login"}))
        .ok()
        .path();
    assert_eq!(branch_of(&w, &p), "ACME-123-fix-login");
    // everything else gets the configured prefix
    let p = create(&w, json!({"cwd": app, "name": "tidy-up"}))
        .ok()
        .path();
    assert_eq!(branch_of(&w, &p), "agent/tidy-up");
    assert_eq!(p, w.worktrees.join("app/agent-tidy-up"));
}

#[test]
fn y5_y11_any_failure_exits_non_zero_and_creates_nothing() {
    let w = old_world();
    let app = w.repo("app");
    // not JSON
    let r = w.wt_stdin(&w.home, &["hook", "create"], "not json");
    assert_eq!(r.code, 1);
    assert_eq!(r.stdout, "");
    assert!(r.stderr.contains("is not JSON"), "{}", r.stderr);
    // a JSON array
    assert_eq!(w.wt_stdin(&w.home, &["hook", "create"], "[1]").code, 1);
    // a folder that is in no repository
    let r = create(&w, json!({"cwd": w.home, "name": "x"}));
    assert_eq!(r.code, 6);
    assert_eq!(r.stdout, "");
    // a repository outside the repos root
    let foreign = w.repo_at(&w.root.join("elsewhere/foreign"));
    let r = create(&w, json!({"cwd": foreign, "name": "x"}));
    assert_eq!(r.code, 5);
    assert_eq!(r.stdout, "");
    // a name git cannot use as a branch
    let r = create(&w, json!({"cwd": app, "name": "bad..name"}));
    assert_ne!(r.code, 0);
    assert_eq!(r.stdout, "");
    // An unknown hook
    let r = w.wt_stdin(&w.home, &["hook", "frobnicate"], "{}");
    assert_eq!(r.code, 2);
    assert!(!w.worktrees.join("app").exists());
    assert!(!w.worktrees.join("foreign").exists());
}

#[test]
fn y6_worktreeinclude_files_are_copied_when_switched_on() {
    let mut w = old_world();
    let app = w.repo("app");
    std::fs::write(app.join(".gitignore"), ".env\n*.local\nnode_modules/\n").unwrap();
    std::fs::write(
        app.join(".worktreeinclude"),
        ".env\nconfig/*.local\nnotes.md\n",
    )
    .unwrap();
    w.git(&app, &["add", ".gitignore", ".worktreeinclude"]);
    w.git(&app, &["commit", "-q", "-m", "ignore"]);
    std::fs::write(app.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir_all(app.join("config")).unwrap();
    std::fs::write(app.join("config/dev.local"), "local\n").unwrap();
    // matches .worktreeinclude but is not ignored by git: ordinary untracked work, not copied
    std::fs::write(app.join("notes.md"), "notes\n").unwrap();
    // ignored but not named
    std::fs::create_dir_all(app.join("node_modules/x")).unwrap();
    std::fs::write(app.join("node_modules/x/i.js"), "x\n").unwrap();

    // off by default
    let p = create(&w, json!({"cwd": app, "name": "plain"})).ok().path();
    assert!(!p.join(".env").exists());

    w.set("new", "copy_worktreeinclude = true");
    let r = create(&w, json!({"cwd": app, "name": "with-files"}));
    let p = r.ok().path();
    assert_eq!(r.stdout.lines().count(), 1, "still only the path on stdout");
    assert_eq!(
        std::fs::read_to_string(p.join(".env")).unwrap(),
        "SECRET=1\n"
    );
    assert_eq!(
        std::fs::read_to_string(p.join("config/dev.local")).unwrap(),
        "local\n"
    );
    assert!(!p.join("notes.md").exists());
    assert!(!p.join("node_modules").exists());
    assert!(
        r.stderr.contains(".worktreeinclude: 2 files copied"),
        "{}",
        r.stderr
    );
    // `wt new` does the same
    let p = w.wt(&["new", "app", "feature/also"]).ok().path();
    assert!(p.join(".env").is_file());
}

// ── hook remove ──────────────────────────────────────────────────────────────────

#[test]
fn y7_y10_hook_remove_removes_a_clean_worktree_quietly() {
    let w = old_world();
    let app = w.repo("app");
    let made = create(&w, json!({"cwd": app, "name": "quiet"})).ok().path();
    let r = remove(&w, &made);
    r.ok();
    assert_eq!(
        (r.stdout.as_str(), r.stderr.as_str()),
        ("", ""),
        "no output"
    );
    assert!(!made.exists());
    let ev = w.log_lines().last().cloned().unwrap();
    assert_eq!(ev["event"], "remove");
    assert_eq!(ev["via"], "claude");
    assert_eq!(ev["path"], made.to_str().unwrap());
    // the branch stays
    assert!(
        w.try_git(
            &app,
            &["rev-parse", "--verify", "-q", "refs/heads/worktree-quiet"]
        )
        .0
    );
    // Already gone, or nothing named: exit 0
    remove(&w, &made).ok();
    w.wt_stdin(&w.home, &["hook", "remove"], "{}").ok();
    w.wt_stdin(
        &w.home,
        &["hook", "remove"],
        r#"{"worktree_path": "relative/path"}"#,
    )
    .ok();
}

#[test]
fn y8_y9_hook_remove_keeps_unsaved_work_and_says_so() {
    let w = old_world();
    let app = w.repo("app");
    std::fs::write(app.join(".gitignore"), ".env\n").unwrap();
    w.git(&app, &["add", ".gitignore"]);
    w.git(&app, &["commit", "-q", "-m", "ignore"]);

    // Tracked changes, as v1
    let dirty = create(&w, json!({"cwd": app, "name": "dirty"})).ok().path();
    std::fs::write(dirty.join("README.md"), "changed\n").unwrap();
    let r = remove(&w, &dirty);
    assert_eq!(r.code, 1);
    assert_eq!(r.stdout, "");
    assert!(
        r.stderr
            .starts_with(&format!("wt: kept {}: ", dirty.display())),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("has unsaved work (1 changed)"),
        "{}",
        r.stderr
    );
    assert!(dirty.is_dir());

    // v1 ran a plain `git worktree remove` here, which deletes ignored files worth keeping
    let secret = create(&w, json!({"cwd": app, "name": "secret"}))
        .ok()
        .path();
    std::fs::write(secret.join(".env"), "SECRET=1\n").unwrap();
    let r = remove(&w, &secret);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("ignored: .env"), "{}", r.stderr);
    assert_eq!(
        std::fs::read_to_string(secret.join(".env")).unwrap(),
        "SECRET=1\n"
    );

    // ... and drops a clean detached HEAD whose commits are on no branch
    let lost = create(&w, json!({"cwd": app, "name": "detached"}))
        .ok()
        .path();
    w.git(&lost, &["switch", "-q", "--detach"]);
    let commit = w.commit(&lost, "only-here.txt", "x\n");
    let r = remove(&w, &lost);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("detached commits on no branch"),
        "{}",
        r.stderr
    );
    assert_eq!(w.git(&lost, &["rev-parse", "HEAD"]), commit);
    assert!(w.log_lines().iter().all(|e| e["event"] != "remove"));
}

#[test]
fn hook_remove_respects_holders_and_the_root_gate() {
    let w = old_world();
    let app = w.repo("app");
    let used = create(&w, json!({"cwd": app, "name": "used"})).ok().path();
    let mut helper = w.sleeper(&used);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = remove(&w, &used);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains(&format!("is in use by sleep:{}", helper.pid())),
        "{}",
        r.stderr
    );
    assert!(used.is_dir());
    helper.stop();
    remove(&w, &used).ok();
    assert!(!used.exists());

    // the parent checkout is never removed, whatever the payload says
    let r = remove(&w, &app);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains(&format!("wt: kept {}", app.display())),
        "{}",
        r.stderr
    );
    assert!(app.join(".git").is_dir() && app.join("README.md").is_file());
    // a folder that is no worktree at all
    let plain = w.root.join("elsewhere/plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("keep.txt"), "x").unwrap();
    assert_eq!(remove(&w, &plain).code, 1);
    assert!(plain.join("keep.txt").is_file());
    // a worktree outside the configured roots
    let outside = w.root.join("elsewhere/scratch");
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
    let r = remove(&w, &outside);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("outside the configured roots"),
        "{}",
        r.stderr
    );
    assert!(outside.join("README.md").is_file());
}

// ── doctor ───────────────────────────────────────────────────────────────────────

fn checks(run: &common::Run) -> Vec<Value> {
    run.json()["result"]["checks"].as_array().unwrap().clone()
}

fn check<'a>(list: &'a [Value], id: &str) -> &'a Value {
    list.iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no check {id}: {list:#?}"))
}

/// The speed check has its own test; in the others a generous budget keeps a loaded machine
/// from failing them.
const SLOW_OK: (&str, &str) = ("WT_PERF_BUDGET_MS", "2000");

fn doctor(w: &World, args: &[&str]) -> common::Run {
    let mut a = vec!["doctor"];
    a.extend_from_slice(args);
    w.wt_env(&w.root, &a, &[SLOW_OK], None)
}

fn install_hooks(w: &World) {
    let bin = "/opt/tools/bin/wt";
    std::fs::create_dir_all(w.home.join(".claude")).unwrap();
    std::fs::create_dir_all(w.home.join(".codex")).unwrap();
    std::fs::create_dir_all(w.home.join(".cursor")).unwrap();
    std::fs::write(
        w.home.join(".claude/settings.json"),
        json!({"hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": format!("{bin} guard"), "timeout": 5}]}],
            "WorktreeCreate": [{"hooks": [{"type": "command", "command": format!("{bin} hook create")}]}],
            "WorktreeRemove": [{"hooks": [{"type": "command", "command": format!("{bin} hook remove")}]}]}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        w.home.join(".codex/hooks.json"),
        json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": format!("{bin} guard")}]}]}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        w.home.join(".cursor/hooks.json"),
        json!({"version": 1, "hooks": {"beforeShellExecution": [{"command": format!("{bin} guard --cursor")}]}})
            .to_string(),
    )
    .unwrap();
}

#[test]
fn o7_d2_to_d5_doctor_passes_on_a_complete_setup() {
    let w = old_world();
    w.repo("app");
    w.wt(&["new", "app", "feature/x"]).ok();
    install_hooks(&w);
    let r = doctor(&w, &[]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    for line in r.stdout.lines() {
        assert!(line.starts_with("  ok  "), "{line}");
    }
    for name in [
        "config loads",
        "repos root exists",
        "state folder is writable",
        "in-use probes run (ps, ",
        "claude PreToolUse guard",
        "claude WorktreeCreate/Remove",
        "codex PreToolUse guard",
        "cursor beforeShellExecution guard",
        "guard fails open without errors",
        "guard answers within its budget",
        "no worktrees outside the worktrees root",
        "parents on their default branch",
        "promoted markers match their parents",
    ] {
        assert!(
            r.stdout.contains(&format!("  ok  {name}")),
            "{name}:\n{}",
            r.stdout
        );
    }
    // What cannot be seen from here is said
    assert!(r
        .stdout
        .contains("whether Codex trusts this hook definition cannot be seen"));
    assert!(r.stdout.contains("the guard may run twice per command"));
    let v = doctor(&w, &["--json"]);
    assert_eq!(v.code, 0);
    let list = checks(&v);
    assert!(list.iter().all(|c| c["ok"] == true));
    assert!(check(&list, "guard_speed")["note"]
        .as_str()
        .unwrap()
        .starts_with("median of 20: fast path "));
}

#[test]
fn d2_to_d9_q3_q4_doctor_names_what_is_wrong_and_exits_1() {
    let w = old_world();
    let app = w.repo("app");
    let other = w.repo("other");
    let third = w.repo("third");
    // harness folders exist, hooks are missing
    for d in [".claude", ".codex", ".cursor"] {
        std::fs::create_dir_all(w.home.join(d)).unwrap();
    }
    std::fs::write(w.home.join(".claude/settings.json"), "{}").unwrap();
    // A stray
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
    // A parent that is off its default branch
    w.git(&other, &["switch", "-q", "-c", "side"]);
    // A promoted parent is reported as promoted
    w.wt(&["new", "app", "feature/x"]).ok();
    w.wt(&["promote", "app", "feature/x"]).ok();
    // A marker the parent no longer matches
    w.wt(&["new", "third", "feature/y"]).ok();
    w.wt(&["promote", "third", "feature/y"]).ok();
    w.git(&third, &["switch", "-q", "main"]);

    let r = doctor(&w, &["--json"]);
    assert_eq!(r.code, 1);
    assert_eq!(r.json()["ok"], false);
    let list = checks(&r);
    for id in [
        "claude_guard",
        "claude_worktree_hooks",
        "codex_guard",
        "cursor_guard",
    ] {
        assert_eq!(check(&list, id)["ok"], false, "{id}");
    }
    assert!(check(&list, "claude_guard")["note"]
        .as_str()
        .unwrap()
        .contains("wt integration show claude"));
    let strays = check(&list, "strays");
    assert_eq!(strays["ok"], false);
    assert!(
        strays["note"].as_str().unwrap().starts_with("1: "),
        "{strays}"
    );
    let parents = check(&list, "parents");
    assert_eq!(parents["ok"], false);
    assert_eq!(
        parents["note"], "other (side); promoted: app (feature/x)",
        "promoted is not 'off main'"
    );
    let markers = check(&list, "markers");
    assert_eq!(markers["ok"], false);
    assert!(
        markers["note"].as_str().unwrap().contains(
            "third: the marker says feature/y but the parent is on main; run `wt demote third`"
        ),
        "{markers}"
    );
    // the human form marks them with NO
    let r = doctor(&w, &[]);
    assert_eq!(r.code, 1);
    assert!(
        r.stdout.contains("  NO  claude PreToolUse guard"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains(
        "  NO  parents on their default branch  (other (side); promoted: app (feature/x))"
    ));
    // a harness that is not installed is not a failure
    let w2 = old_world();
    w2.repo("app");
    let r = doctor(&w2, &["--json"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    assert!(check(&checks(&r), "claude_guard")["note"]
        .as_str()
        .unwrap()
        .contains("is not installed"));
}

#[test]
fn g39_d10_doctor_reports_guard_errors_since_its_last_run() {
    let w = old_world();
    w.repo("app");
    // a broken payload: the guard allows it and leaves one line in guard.jsonl
    let r = w.guard(&[], "this is not json");
    assert_eq!(r.code, 0);
    assert_eq!(w.guard_log().len(), 1);
    let r = doctor(&w, &["--json"]);
    assert_eq!(r.code, 1);
    let c = check(&checks(&r), "guard_errors").clone();
    assert_eq!(c["ok"], false);
    assert!(
        c["note"]
            .as_str()
            .unwrap()
            .starts_with("1 errors so far, 1 in the log"),
        "{c}"
    );
    // the next run has nothing new to report
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let r = doctor(&w, &["--json"]);
    let c = check(&checks(&r), "guard_errors").clone();
    assert_eq!(c["ok"], true, "{c}");
    assert!(c["note"]
        .as_str()
        .unwrap()
        .starts_with("0 errors since the last doctor run, 1 in the log"));
    // doctor's own guard runs are allowed commands and log nothing
    assert_eq!(w.guard_log().len(), 1);
}

#[test]
fn g39_doctor_also_counts_guard_lines_in_the_default_state_folder() {
    // The guard writes to the default location when it could not read the config in time to
    // learn roots.state. With a state folder of its own, doctor has to look in both.
    let w = old_world();
    w.repo("app");
    let default_dir = w.home.join(".local/state/wt");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::write(
        default_dir.join("guard.jsonl"),
        format!(
            "{}\n",
            json!({"at": "2026-01-01T00:00:00+00:00", "kind": "deadline", "dialect": "hook",
                   "rule": "", "detail": "no decision after 50 ms"})
        ),
    )
    .unwrap();
    assert_ne!(default_dir, w.state);
    let r = doctor(&w, &["--json"]);
    assert_eq!(r.code, 1);
    let c = check(&checks(&r), "guard_errors").clone();
    assert_eq!(c["ok"], false, "{c}");
    let note = c["note"].as_str().unwrap();
    assert!(note.starts_with("1 errors so far, 1 in the log"), "{note}");
    assert!(
        note.contains(&format!(
            "and 1 lines in {} (written before the config could be read)",
            default_dir.join("guard.jsonl").display()
        )),
        "{note}"
    );
}

#[test]
fn d10_the_guard_speed_check_has_a_budget() {
    let w = old_world();
    w.repo("app");
    let r = w.wt_env(
        &w.root,
        &["doctor", "--json"],
        &[("WT_PERF_BUDGET_MS", "0.001")],
        None,
    );
    assert_eq!(r.code, 1);
    let c = check(&checks(&r), "guard_speed").clone();
    assert_eq!(c["ok"], false);
    assert!(c["note"].as_str().unwrap().contains("budget 0 ms"), "{c}");
}

#[test]
fn d1_d6_d7_the_optional_checks_are_off_until_the_config_names_their_files() {
    let mut w = old_world();
    w.repo("app");
    let r = doctor(&w, &["--json"]);
    let list = checks(&r);
    assert!(list.iter().all(
        |c| !["toml_dir", "symlink", "instructions", "pane_snapshot"]
            .contains(&c["id"].as_str().unwrap())
    ));

    let mux = w.home.join(".config/mux/config.toml");
    std::fs::create_dir_all(mux.parent().unwrap()).unwrap();
    std::fs::write(
        &mux,
        format!("[worktrees]\ndirectory = \"{}\"\n", w.worktrees.display()),
    )
    .unwrap();
    let link = w.home.join(".editor/worktrees");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&w.worktrees, &link).unwrap();
    let agents = w.home.join("AGENTS.md");
    std::fs::write(&agents, "intro\n\n# Worktrees\nGit worktrees live in ...\n").unwrap();
    w.set(
        "doctor",
        &format!(
            "toml_dirs_under_worktrees = [\"{}:worktrees.directory\"]\nsymlinks_into_worktrees = [\"{}\"]\ninstruction_files = [\"{}\"]",
            mux.display(),
            link.display(),
            agents.display()
        ),
    );
    let r = doctor(&w, &["--json"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    let list = checks(&r);
    for id in ["toml_dir", "symlink", "instructions"] {
        assert_eq!(check(&list, id)["ok"], true, "{id}");
    }
    // each of them can fail
    std::fs::write(&mux, "[worktrees]\ndirectory = \"/somewhere/else\"\n").unwrap();
    std::fs::remove_file(&link).unwrap();
    std::fs::create_dir_all(&link).unwrap();
    std::fs::write(&agents, "nothing about worktrees\n").unwrap();
    let r = doctor(&w, &["--json"]);
    assert_eq!(r.code, 1);
    let list = checks(&r);
    for id in ["toml_dir", "symlink", "instructions"] {
        assert_eq!(check(&list, id)["ok"], false, "{id}");
    }
    assert_eq!(check(&list, "toml_dir")["note"], "/somewhere/else");
}

#[test]
fn doctor_changes_nothing_but_its_own_stamp() {
    let w = old_world();
    let app = w.repo("app");
    w.wt(&["new", "app", "feature/x"]).ok();
    install_hooks(&w);
    let before = w.fingerprint();
    let refs = w.git(&app, &["for-each-ref"]);
    doctor(&w, &[]).ok();
    assert_eq!(w.fingerprint(), before);
    assert_eq!(w.git(&app, &["for-each-ref"]), refs);
    let state: Vec<String> = std::fs::read_dir(&w.state)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // `ports.json` is from `new` above.
        .filter(|n| n != "log.jsonl" && n != "locks" && n != "ports.json")
        .collect();
    assert_eq!(state, ["doctor.json"]);
}

// ── integration show ─────────────────────────────────────────────────────────────

#[test]
fn i2_to_i6_integration_show_prints_snippets_and_edits_nothing() {
    let w = old_world();
    w.repo("app");
    install_hooks(&w);
    let before = w.fingerprint();
    let settings_before = std::fs::read_to_string(w.home.join(".claude/settings.json")).unwrap();

    let r = w.wt(&["integration", "show", "claude", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(
        v["result"]["file"],
        w.home.join(".claude/settings.json").to_str().unwrap()
    );
    let hooks = &v["result"]["snippet"]["hooks"];
    let guard = hooks["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    // An absolute path, and the command string v1 used
    assert!(
        guard.starts_with('/') && guard.ends_with("/wt guard"),
        "{guard}"
    );
    assert_eq!(hooks["PreToolUse"][0]["matcher"], "Bash");
    assert!(hooks["WorktreeCreate"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .ends_with("/wt hook create"));
    assert!(hooks["WorktreeRemove"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .ends_with("/wt hook remove"));

    // Codex gets a matcher, so the hook does not fire on patches
    let v = w.wt(&["integration", "show", "codex", "--json"]).json();
    assert_eq!(
        v["result"]["snippet"]["hooks"]["PreToolUse"][0]["matcher"],
        "Bash"
    );
    let v = w.wt(&["integration", "show", "cursor", "--json"]).json();
    assert!(
        v["result"]["snippet"]["hooks"]["beforeShellExecution"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("/wt guard --cursor")
    );
    // the human form names the file and says it is not edited
    let r = w.wt(&["integration", "show", "claude"]);
    assert!(
        r.ok().stdout.starts_with("# Merge this into "),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("(wt does not edit it)"));

    assert_eq!(w.fingerprint(), before, "nothing was written");
    assert_eq!(
        std::fs::read_to_string(w.home.join(".claude/settings.json")).unwrap(),
        settings_before
    );
}

#[test]
fn i12_i13_x3_the_instructions_are_rendered_from_the_config() {
    let w = old_world();
    let r = w.wt(&["integration", "show", "instructions"]);
    let text = r.ok().stdout.clone();
    assert!(text.starts_with("# Worktrees\n"), "{text}");
    assert!(
        text.contains(&format!("`{}/<repo>/<slug>`", w.worktrees.display())),
        "the real roots, no literal path\n{text}"
    );
    for cmd in [
        "wt new <repo> <branch>",
        "wt promote <repo> <branch>",
        "wt demote <repo>",
        "wt rm <repo> <branch>",
        "wt ls",
        "wt clean",
    ] {
        assert!(text.contains(cmd), "{cmd}");
    }
    assert!(
        text.contains("It refuses while the worktree is in use"),
        "{text}"
    );
    assert!(!text.contains("/Users/") && !text.contains("origin/main"));
}

#[allow(dead_code)]
fn unused(_: PathBuf) {}

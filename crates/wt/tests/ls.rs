//! `wt ls` against temporary repositories: the classification table end to end, the in-use
//! probes against helper processes this test starts, synthetic harness folders, and the PR
//! lookup through a fake `gh`.

mod common;

use common::World;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A world where nothing counts as "recent", so the other rules can be seen.
fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn rows(w: &World, args: &[&str]) -> Vec<Value> {
    let mut a = vec!["ls", "--json"];
    a.extend_from_slice(args);
    let r = w.wt(&a);
    r.ok();
    r.json()["result"]["rows"].as_array().unwrap().clone()
}

fn row_for<'a>(rows: &'a [Value], path: &Path) -> &'a Value {
    rows.iter()
        .find(|r| r["path"] == path.to_str().unwrap())
        .unwrap_or_else(|| panic!("no row for {}: {rows:#?}", path.display()))
}

fn verdict(rows: &[Value], path: &Path) -> (String, String) {
    let r = row_for(rows, path);
    (
        r["action"].as_str().unwrap().to_string(),
        r["why"].as_str().unwrap().to_string(),
    )
}

fn new(w: &World, repo: &str, branch: &str) -> PathBuf {
    w.wt(&["new", repo, branch]).ok().path()
}

#[test]
fn l1_l3_l5_json_envelope_and_row_keys() {
    let w = World::new();
    w.repo("app");
    w.repo("empty"); // no linked worktree: skipped
    let made = new(&w, "app", "feature/ACME-123");
    let r = w.wt(&["ls", "--json"]);
    r.ok();
    let v = r.json();
    assert_eq!(v["schema"], 1);
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "ls");
    let rows = v["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    // Every v1 key, plus the additions
    for key in [
        "repo",
        "path",
        "branch",
        "head",
        "locked",
        "managed",
        "tracked",
        "untracked",
        "ignored_keep",
        "unique",
        "in_main",
        "reachable",
        "pr",
        "touched_h",
        "users",
        "action",
        "why",
        "state",
        "repo_path",
        "pr_info",
        "holders",
        "recent",
        "submodules",
        "protected",
        "unknown",
        "lock_stale",
    ] {
        assert!(row.get(key).is_some(), "row lacks {key}: {row}");
    }
    // `recent` is a yes/no: touched within clean.recent_hours. It was made a moment ago.
    assert_eq!(row["recent"], true);
    assert!(row["touched_h"].as_f64().unwrap() < 1.0);
    assert_eq!(row["repo"], "app");
    assert_eq!(row["path"], made.to_str().unwrap());
    assert_eq!(row["branch"], "feature/ACME-123");
    assert_eq!(row["head"].as_str().unwrap().len(), 10);
    assert_eq!(row["managed"], true);
    assert_eq!(row["tracked"], 0);
    assert_eq!(row["unique"], 0);
    assert_eq!(row["in_main"], true);
    assert_eq!(row["reachable"], true);
    assert_eq!(row["pr"], "");
    assert_eq!(row["pr_info"], Value::Null);
    assert_eq!(row["locked"], Value::Null);
    assert_eq!(row["unknown"], serde_json::json!([]));
    // Created a moment ago
    assert_eq!(row["action"], "keep");
    assert_eq!(
        row["why"],
        "touched 0.0h ago (clean waits clean.recent_hours = 24h; `wt rm` removes it now)"
    );
    // A named repo; a repo without worktrees gives no rows
    assert_eq!(rows_len(&w, &["app"]), 1);
    assert_eq!(rows_len(&w, &["empty"]), 0);
}

fn rows_len(w: &World, args: &[&str]) -> usize {
    rows(w, args).len()
}

#[test]
fn l4_o2_human_table() {
    let w = old_world();
    let app = w.repo("app");
    new(&w, "app", "finished");
    let kept = new(&w, "app", "feature/x");
    w.commit(&kept, "work.txt", "x\n");
    let detached = w.worktrees.join("app/det");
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
    let r = w.wt(&["ls"]);
    r.ok();
    let expect = format!(
        "\nREMOVE · 2\n  {:<20} {:<62} {:<48} {}\n  {:<20} {:<62} {:<48} {}\n\nKEEP · 1\n  {:<20} {:<62} {:<48} {}\n",
        "app", "worktrees/app/det", "(detached)", "already in main",
        "app", "worktrees/app/finished", "finished", "already in main",
        "app", "worktrees/app/feature-x", "feature/x", "1 commits not in main, no PR",
    );
    assert_eq!(r.stdout, expect);
    // nothing to list prints nothing
    let w2 = World::new();
    w2.repo("app");
    assert_eq!(w2.wt(&["ls"]).ok().stdout, "");
}

#[test]
fn k7_to_k13_classification_end_to_end() {
    let mut w = old_world();
    let app = w.repo("app");
    std::fs::write(app.join(".gitignore"), ".env\nnode_modules/\n").unwrap();
    w.git(&app, &["add", ".gitignore"]);
    w.git(&app, &["commit", "-q", "-m", "ignore"]);

    let finished = new(&w, "app", "finished");
    let ahead = new(&w, "app", "ahead");
    w.commit(&ahead, "a.txt", "a\n");
    let changed = new(&w, "app", "changed");
    std::fs::write(changed.join("README.md"), "edited\n").unwrap();
    let untracked = new(&w, "app", "untracked");
    std::fs::write(untracked.join("notes.txt"), "n\n").unwrap();
    let ignored = new(&w, "app", "ignored");
    std::fs::write(ignored.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir_all(ignored.join("node_modules/pkg")).unwrap();
    std::fs::write(ignored.join("node_modules/pkg/index.js"), "x").unwrap();
    let regen_only = new(&w, "app", "regen-only");
    std::fs::create_dir_all(regen_only.join("node_modules/pkg")).unwrap();
    std::fs::write(regen_only.join("node_modules/pkg/index.js"), "x").unwrap();
    let gone = new(&w, "app", "gone");
    std::fs::rename(&gone, w.root.join("gone-moved")).unwrap();
    let merged = new(&w, "app", "merged");
    w.commit(&merged, "m.txt", "m\n");
    w.git(&app, &["merge", "-q", "--ff-only", "merged"]);
    // after the merge `finished` and friends are behind main but still have nothing of their own
    let lost = w.worktrees.join("app/lost");
    w.git(
        &app,
        &["worktree", "add", "-q", "--detach", lost.to_str().unwrap()],
    );
    w.commit(&lost, "lost.txt", "l\n");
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
    w.commit(&stray, "s.txt", "s\n");
    let stray_done = w.repos.join(".strays/s2");
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "stray-done",
            stray_done.to_str().unwrap(),
        ],
    );
    let outside = w.root.join("outside/o1");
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
    let extra_dir = app.join(".agents/worktrees/e1");
    std::fs::create_dir_all(extra_dir.parent().unwrap()).unwrap();
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "in-extra",
            extra_dir.to_str().unwrap(),
        ],
    );
    w.commit(&extra_dir, "e.txt", "e\n");
    w.set("repo.app", "extra_worktree_dirs = [\".agents/worktrees\"]");

    let all = rows(&w, &[]);
    let v = |p: &Path| verdict(&all, p);
    let s = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(v(&finished), s("remove", "already in main"));
    assert_eq!(v(&ahead), s("keep", "1 commits not in main, no PR"));
    assert_eq!(v(&changed), s("keep", "1 changed"));
    assert_eq!(v(&untracked), s("keep", "1 untracked"));
    assert_eq!(v(&ignored), s("keep", "ignored: .env"));
    assert_eq!(
        v(&regen_only),
        s("remove", "already in main"),
        "regenerable ignored files are not unsaved work"
    );
    assert_eq!(v(&gone), s("prune", "folder is gone"));
    assert_eq!(v(&merged), s("remove", "already in main"));
    assert_eq!(
        v(&lost),
        s(
            "keep",
            "detached commits on no branch, 1 commits not in main, no PR"
        )
    );
    assert_eq!(v(&stray), s("move", "1 commits not in main, no PR"));
    assert_eq!(v(&stray_done), s("remove", "already in main"));
    assert_eq!(v(&outside), s("keep", "outside the configured roots"));
    assert_eq!(v(&extra_dir), s("keep", "1 commits not in main, no PR"));

    let r = row_for(&all, &gone);
    assert_eq!(r["state"], "missing");
    assert_eq!(r["tracked"], Value::Null, "the same key set on every row");
    assert_eq!(row_for(&all, &stray)["managed"], false);
    assert_eq!(
        row_for(&all, &ignored)["ignored_keep"],
        serde_json::json!([".env"])
    );
    assert_eq!(row_for(&all, &lost)["reachable"], false);
    assert_eq!(row_for(&all, &lost)["branch"], Value::Null);

    // roots.extra makes the outside folder a place `clean` may act in
    w.set(
        "roots",
        &format!(
            "repos = \"{}\"\nworktrees = \"{}\"\nstate = \"{}\"\nextra = [\"{}\"]",
            w.repos.display(),
            w.worktrees.display(),
            w.state.display(),
            w.root.join("outside").display()
        ),
    );
    assert_eq!(
        verdict(&rows(&w, &[]), &outside),
        s("remove", "already in main")
    );
    // move_strays off: a stray is kept where it is
    w.set("clean", "recent_hours = 0\nmove_strays = false");
    assert_eq!(verdict(&rows(&w, &[]), &stray).0, "keep");
    // regenerable names are config
    w.set("clean", "recent_hours = 0\nregenerable_names = []");
    assert_eq!(
        verdict(&rows(&w, &[]), &regen_only),
        s("keep", "ignored: node_modules/")
    );
}

#[test]
fn k10_locks_and_stale_locks() {
    let w = old_world();
    let app = w.repo("app");
    let live = new(&w, "app", "live-lock");
    let stale = new(&w, "app", "stale-lock");
    let manual = new(&w, "app", "manual-lock");
    let helper = w.sleeper(&w.root);
    let mut dead = w.sleeper(&w.root);
    let dead_pid = dead.pid();
    dead.stop();
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            &format!("agent session (pid {})", helper.pid()),
            live.to_str().unwrap(),
        ],
    );
    w.git(
        &app,
        &[
            "worktree",
            "lock",
            "--reason",
            &format!("agent session (pid {dead_pid})"),
            stale.to_str().unwrap(),
        ],
    );
    w.git(&app, &["worktree", "lock", manual.to_str().unwrap()]);
    let all = rows(&w, &[]);
    assert_eq!(
        verdict(&all, &live),
        (
            "keep".to_string(),
            format!("locked: agent session (pid {})", helper.pid())
        )
    );
    // In v1 a stale lock was always "keep"; here staleness is judged while classifying
    assert_eq!(
        verdict(&all, &stale),
        ("remove".to_string(), "already in main".to_string())
    );
    assert_eq!(row_for(&all, &stale)["lock_stale"], true);
    assert_eq!(
        row_for(&all, &stale)["recent"],
        false,
        "recent_hours is 0 here"
    );
    assert_eq!(
        verdict(&all, &manual),
        ("keep".to_string(), "locked".to_string())
    );
    assert_eq!(row_for(&all, &manual)["locked"], true);
}

#[test]
fn u1_u2_live_processes_hold_a_worktree() {
    let w = old_world();
    w.repo("app");
    let used = new(&w, "app", "feature/in-use-by-cwd");
    let named = new(&w, "app", "feature/named-on-a-command-line");
    let free = new(&w, "app", "feature/free");
    std::fs::create_dir_all(used.join("sub")).unwrap();
    let mut by_cwd = w.sleeper(&used.join("sub"));
    // a process whose command line names a file inside the worktree
    let mut by_name = common::Helper(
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
    let all = rows(&w, &[]);
    let r = row_for(&all, &used);
    assert_eq!(r["action"], "keep");
    assert_eq!(r["why"], format!("in use by sleep:{}", by_cwd.pid()));
    assert_eq!(
        r["users"],
        serde_json::json!([format!("sleep:{}", by_cwd.pid())])
    );
    let h = &r["holders"][0];
    assert_eq!(
        (
            h["kind"].as_str(),
            h["strength"].as_str(),
            h["pid"].as_u64()
        ),
        (Some("cwd"), Some("hard"), Some(by_cwd.pid() as u64))
    );

    let r = row_for(&all, &named);
    assert_eq!(r["action"], "keep");
    let why = r["why"].as_str().unwrap();
    assert!(
        why.starts_with(&format!("in use by process:{} (parent ", by_name.pid())),
        "{why}"
    );
    assert_eq!(r["holders"][0]["kind"], "process");

    assert_eq!(
        verdict(&all, &free).0,
        "remove",
        "the caller's own processes do not count"
    );

    by_cwd.stop();
    by_name.stop();
    let all = rows(&w, &[]);
    assert_eq!(verdict(&all, &used).0, "remove");
    assert_eq!(verdict(&all, &named).0, "remove");
}

#[test]
fn u3_open_files_are_a_signal_only_when_switched_on() {
    let mut w = old_world();
    w.repo("app");
    let held = new(&w, "app", "feature/file-held-open");
    // `tail -f` keeps the file open; with a relative name its command line does not name the
    // worktree, and the working-directory probe is switched off below
    let _tail = common::Helper(
        std::process::Command::new("/usr/bin/tail")
            .args(["-f", "README.md"])
            .current_dir(&held)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(std::time::Duration::from_millis(150));
    w.set("in_use", "crontab = false\ncwd = false\nprocesses = false");
    assert_eq!(verdict(&rows(&w, &[]), &held).0, "remove");
    w.set(
        "in_use",
        "crontab = false\ncwd = false\nprocesses = false\nopen_files = true",
    );
    let all = rows(&w, &[]);
    let r = row_for(&all, &held);
    assert_eq!(r["action"], "keep");
    assert!(
        r["why"].as_str().unwrap().starts_with("in use by tail:"),
        "{r}"
    );
    assert!(
        r["holders"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["kind"] == "open_file"),
        "{r}"
    );
}

fn now_iso(offset_secs: i64) -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + offset_secs;
    // civil time from epoch seconds (UTC)
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[test]
fn u4_u5_claude_sessions_by_folder_and_by_transcript() {
    let mut w = World::new();
    w.set("clean", "recent_hours = 2");
    w.repo("app");
    let by_cwd = new(&w, "app", "feature/session-cwd");
    let by_text = new(&w, "app", "feature/session-transcript");
    let old_text = new(&w, "app", "feature/session-old-mention");
    let tool_only = new(&w, "app", "feature/tool-output-only");
    // make "recent" irrelevant: push the HEAD files into the past
    for p in [&by_cwd, &by_text, &old_text, &tool_only] {
        age(&w, p);
    }
    let live = w.sleeper(&w.root);
    let sessions = w.home.join(".claude/sessions");
    let project = w.home.join(".claude/projects/-home-user-src-app");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    // session 1: its recorded folder is inside the worktree
    std::fs::write(
        sessions.join("one.json"),
        serde_json::json!({"pid": live.pid(), "sessionId": "11111111-aaaa", "cwd": by_cwd.join("src"), "name": "planner"}).to_string(),
    )
    .unwrap();
    // session 2: elsewhere, but its own recent lines name a worktree
    std::fs::write(
        sessions.join("two.json"),
        serde_json::json!({"pid": live.pid(), "sessionId": "22222222-bbbb", "cwd": w.root})
            .to_string(),
    )
    .unwrap();
    let line = |kind: &str, ts: &str, text: &str| {
        serde_json::json!({"type": kind, "timestamp": ts, "message": {"content": text}}).to_string()
    };
    let transcript = [
        line(
            "assistant",
            &now_iso(-60),
            &format!("cd {} && cargo test", by_text.display()),
        ),
        line(
            "assistant",
            &now_iso(-3 * 3600),
            &format!("cd {} && ls", old_text.display()),
        ),
        line(
            "user",
            &now_iso(-60),
            &format!("worktree {}", tool_only.display()),
        ),
    ]
    .join("\n");
    std::fs::write(project.join("22222222-bbbb.jsonl"), transcript + "\n").unwrap();
    // a session whose process is gone is ignored
    let mut dead = w.sleeper(&w.root);
    let dead_pid = dead.pid();
    dead.stop();
    std::fs::write(
        sessions.join("dead.json"),
        serde_json::json!({"pid": dead_pid, "sessionId": "33333333-cccc", "cwd": tool_only})
            .to_string(),
    )
    .unwrap();
    std::fs::write(sessions.join("broken.json"), "{").unwrap();

    let all = rows(&w, &[]);
    let r = row_for(&all, &by_cwd);
    assert_eq!(r["why"], "in use by claude:planner");
    assert_eq!(
        (
            r["holders"][0]["kind"].as_str(),
            r["holders"][0]["strength"].as_str()
        ),
        (Some("session"), Some("hard"))
    );
    let r = row_for(&all, &by_text);
    assert_eq!(
        r["why"],
        "live session claude:22222222 mentioned it recently (`wt rm` warns and removes it)"
    );
    assert_eq!(
        (
            r["holders"][0]["kind"].as_str(),
            r["holders"][0]["strength"].as_str()
        ),
        (Some("transcript"), Some("soft"))
    );
    assert_eq!(
        row_for(&all, &old_text)["users"],
        serde_json::json!([]),
        "a mention outside the window does not count"
    );
    assert_eq!(
        row_for(&all, &tool_only)["users"],
        serde_json::json!([]),
        "tool output and dead sessions do not count"
    );
    assert_eq!(row_for(&all, &tool_only)["action"], "remove");
}

/// Set the times of the worktree's HEAD files three days back, as if nothing had happened since.
fn age(w: &World, worktree: &Path) {
    let gd = PathBuf::from(w.git(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    ));
    for name in ["HEAD", "logs/HEAD"] {
        let f = gd.join(name);
        if f.exists() {
            let st = std::process::Command::new("touch")
                .args(["-A", "-720000"])
                .arg(&f)
                .status()
                .unwrap();
            assert!(st.success());
        }
    }
}

#[test]
fn u13_k9_recent_touch_and_its_window() {
    let mut w = World::new();
    w.repo("app");
    let fresh = new(&w, "app", "fresh");
    let old = new(&w, "app", "old");
    age(&w, &old);
    let all = rows(&w, &[]);
    assert_eq!(
        verdict(&all, &fresh),
        (
            "keep".to_string(),
            "touched 0.0h ago (clean waits clean.recent_hours = 24h; `wt rm` removes it now)"
                .to_string()
        )
    );
    assert_eq!(verdict(&all, &old).0, "remove");
    let h = row_for(&all, &old)["touched_h"].as_f64().unwrap();
    assert!((71.0..=73.0).contains(&h), "{h}");
    // the window is config; the v1 variable still works
    w.set("clean", "recent_hours = 100");
    assert_eq!(
        verdict(&rows(&w, &[]), &old),
        (
            "keep".to_string(),
            "touched 72.0h ago (clean waits clean.recent_hours = 100h; `wt rm` removes it now)"
                .to_string()
        )
    );
    let r = w.wt_env(
        &w.root,
        &["ls", "--json"],
        &[("WT_RECENT_HOURS", "1")],
        None,
    );
    let all = r.json()["result"]["rows"].as_array().unwrap().clone();
    assert_eq!(verdict(&all, &old).0, "remove");
}

#[test]
fn u6_u7_compressed_transcripts_are_read_when_the_harness_runs() {
    // A harness is a table in the config. This one has the shape of the built-in `codex` table
    // (compressed transcripts, found by process name) under a name no real process has, so the
    // test does not depend on what else runs on this machine.
    let mut w = World::new();
    w.set(
        "harness.testagent",
        &format!(
            "state_dir = \"{}\"\ntranscripts = \"sessions/**/*.jsonl*\"\nprocess_names = [\"wt-test-agent\"]",
            w.home.join(".testagent").display()
        ),
    );
    w.repo("app");
    let used = new(&w, "app", "feature/agent-mentioned");
    age(&w, &used);
    let dir = w.home.join(".testagent/sessions/2026/01/02");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "{{\"timestamp\":\"{}\",\"type\":\"response_item\",\"payload\":\"cd {}\"}}\n",
        now_iso(-30),
        used.display()
    );
    let zst = ruzstd::encoding::compress_to_vec(
        text.as_bytes(),
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    std::fs::write(dir.join("rollout-2026-01-02-abcdef12.jsonl.zst"), zst).unwrap();
    // no process of that name: the folder is not scanned (as v1)
    assert_eq!(verdict(&rows(&w, &[]), &used).0, "remove");
    // v1 looked for *.jsonl only and found nothing in a layout of compressed files
    let _agent = w.sleeper_named("wt-test-agent", &w.root);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let all = rows(&w, &[]);
    assert_eq!(
        verdict(&all, &used),
        (
            "keep".to_string(),
            "live session testagent:abcdef12 mentioned it recently (`wt rm` warns and removes it)"
                .to_string()
        )
    );
    assert_eq!(row_for(&all, &used)["holders"][0]["strength"], "soft");
    // a mention older than the window does not count
    let old = format!(
        "{{\"timestamp\":\"{}\",\"payload\":\"cd {}\"}}\n",
        now_iso(-40 * 3600),
        used.display()
    );
    let zst = ruzstd::encoding::compress_to_vec(
        old.as_bytes(),
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    std::fs::write(dir.join("rollout-2026-01-02-abcdef12.jsonl.zst"), zst).unwrap();
    assert_eq!(verdict(&rows(&w, &[]), &used).0, "remove");
}

#[test]
fn u11_u12_config_files_and_crontab() {
    let mut w = old_world();
    w.repo("app");
    let in_rc = new(&w, "app", "feature/in-shell-rc");
    let in_mcp = new(&w, "app", "feature/in-mcp-servers");
    let in_history = new(&w, "app", "feature/only-in-history");
    let in_cron = new(&w, "app", "feature/in-crontab");
    let in_plist = new(&w, "app", "feature/in-launch-agent");
    std::fs::write(
        w.home.join(".zshrc"),
        format!("alias dev='cd {} && make dev'\n", in_rc.display()),
    )
    .unwrap();
    std::fs::write(
        w.home.join(".claude.json"),
        serde_json::json!({
            "mcpServers": {"tool": {"command": in_mcp.join("bin/server")}},
            "projects": {in_history.to_str().unwrap(): {"history": ["x"], "lastCost": 1}},
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(w.home.join("Library/LaunchAgents")).unwrap();
    std::fs::write(
        w.home.join("Library/LaunchAgents/test.example.agent.plist"),
        format!(
            "<plist><string>{}/run.sh</string></plist>",
            in_plist.display()
        ),
    )
    .unwrap();
    w.fake_program(
        "crontab",
        &format!("#!/bin/sh\necho '0 * * * * {}/job.sh'\n", in_cron.display()),
    );

    let all = rows(&w, &[]);
    assert_eq!(
        verdict(&all, &in_rc),
        ("keep".to_string(), "in use by ~/.zshrc".to_string())
    );
    assert_eq!(
        verdict(&all, &in_mcp),
        (
            "keep".to_string(),
            "in use by ~/.claude.json mcpServers".to_string()
        )
    );
    assert_eq!(
        verdict(&all, &in_history).0,
        "remove",
        "only the named keys of that file are read"
    );
    assert_eq!(
        verdict(&all, &in_plist),
        (
            "keep".to_string(),
            "in use by ~/Library/LaunchAgents/test.example.agent.plist".to_string()
        )
    );
    assert_eq!(
        verdict(&all, &in_cron).0,
        "remove",
        "the crontab is not read while the switch is off"
    );
    assert_eq!(row_for(&all, &in_rc)["holders"][0]["kind"], "config");

    w.set("in_use", "crontab = true");
    assert_eq!(
        verdict(&rows(&w, &[]), &in_cron),
        ("keep".to_string(), "in use by crontab".to_string())
    );
    // the file list is config
    w.set("in_use", "crontab = false\nconfig_files = []");
    assert_eq!(verdict(&rows(&w, &[]), &in_rc).0, "remove");
}

fn fake_gh(w: &World, json: &str) -> PathBuf {
    let calls = w.root.join("gh.calls");
    let data = w.root.join("gh.json");
    std::fs::write(&data, json).unwrap();
    w.fake_program(
        "gh",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat {}\n",
            calls.display(),
            data.display()
        ),
    );
    calls
}

fn calls(p: &Path) -> usize {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn b1_to_b6_k5_pr_lookup_through_gh() {
    let mut w = old_world();
    let app = w.repo("app");
    w.git(
        &app,
        &[
            "remote",
            "add",
            "origin",
            "git@git.example.test:example-org/example-repo.git",
        ],
    );
    let merged = new(&w, "app", "feature/merged");
    let merged_head = w.commit(&merged, "m.txt", "m\n");
    let moved_on = new(&w, "app", "feature/merged-then-more");
    let pr_head = w.commit(&moved_on, "a.txt", "a\n");
    w.commit(&moved_on, "b.txt", "b\n");
    let open = new(&w, "app", "feature/open");
    w.commit(&open, "o.txt", "o\n");
    let json = serde_json::json!([
        {"number": 3, "state": "CLOSED", "headRefName": "feature/merged", "headRefOid": "0000"},
        {"number": 12, "state": "MERGED", "headRefName": "feature/merged", "headRefOid": merged_head},
        {"number": 13, "state": "MERGED", "headRefName": "feature/merged-then-more", "headRefOid": pr_head},
        {"number": 14, "state": "OPEN", "headRefName": "feature/open", "headRefOid": "1111"},
    ])
    .to_string();
    let gh = fake_gh(&w, &json);

    // The host is not in pr.hosts: no lookup at all
    w.set("pr", "lookup = \"gh\"");
    let all = rows(&w, &[]);
    assert_eq!(row_for(&all, &merged)["pr"], "");
    assert_eq!(calls(&gh), 0);

    w.set(
        "pr",
        "lookup = \"gh\"\nhosts = [\"git.example.test\"]\nauthor = \"someone\"\nlimit = 50",
    );
    let all = rows(&w, &[]);
    assert_eq!(calls(&gh), 1);
    let called = std::fs::read_to_string(&gh).unwrap();
    assert!(
        called.contains("--author someone") && called.contains("--limit 50"),
        "{called}"
    );
    // The newest PR per branch; the reason names the PR
    assert_eq!(
        verdict(&all, &merged),
        ("remove".to_string(), "PR #12 merged".to_string())
    );
    assert_eq!(row_for(&all, &merged)["pr"], "#12 merged");
    assert_eq!(row_for(&all, &merged)["pr_info"]["number"], 12);
    // v1 matched by branch name only and called this finished
    assert_eq!(
        verdict(&all, &moved_on),
        ("keep".to_string(), "PR #13 merged".to_string())
    );
    assert_eq!(
        verdict(&all, &open),
        ("keep".to_string(), "PR #14 open".to_string())
    );

    // Cached
    rows(&w, &[]);
    assert_eq!(calls(&gh), 1);
    // A corrupt cache file is fetched again instead of crashing
    let cache = w
        .state
        .join("prs/git.example.test__example-org__example-repo.json");
    std::fs::write(&cache, "{corrupt").unwrap();
    assert_eq!(row_for(&rows(&w, &[]), &open)["pr"], "#14 open");
    assert_eq!(calls(&gh), 2);
    // --offline never calls gh, and reads the cache whatever its age
    w.set(
        "pr",
        "lookup = \"gh\"\nhosts = [\"git.example.test\"]\nttl_seconds = 0",
    );
    assert_eq!(row_for(&rows(&w, &["--offline"]), &open)["pr"], "#14 open");
    assert_eq!(calls(&gh), 2);
    rows(&w, &[]);
    assert_eq!(calls(&gh), 3, "a time-to-live of zero fetches every time");

    // gh fails: one warning, no PR, nothing cached, no crash
    std::fs::rename(&cache, w.root.join("cache-away")).unwrap();
    w.fake_program("gh", "#!/bin/sh\necho 'not logged in' >&2\nexit 4\n");
    let r = w.wt(&["ls", "--json"]);
    r.ok();
    assert!(
        r.stderr
            .contains("could not list PRs for example-org/example-repo: not logged in"),
        "{}",
        r.stderr
    );
    let v = r.json();
    assert_eq!(v["warnings"][0]["code"], "pr_lookup");
    let all = v["result"]["rows"].as_array().unwrap().clone();
    assert_eq!(row_for(&all, &merged)["pr"], "");
    assert_eq!(
        verdict(&all, &merged).0,
        "keep",
        "without the PR this branch is unfinished"
    );
    assert!(!cache.exists());
}

#[test]
fn h2_h14_a_status_that_fails_reads_as_unknown_not_clean() {
    let w = old_world();
    w.repo("app");
    let finished = new(&w, "app", "finished");
    assert_eq!(verdict(&rows(&w, &[]), &finished).0, "remove");
    // a git that fails for `status` and passes everything else through
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    w.fake_program(
        "git",
        &format!("#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = status ]; then echo boom >&2; exit 128; fi; done\nexec {} \"$@\"\n", real.trim()),
    );
    let all = rows(&w, &[]);
    let r = row_for(&all, &finished);
    assert_eq!(
        r["action"], "keep",
        "v1 read a failed status as clean and would remove this"
    );
    assert_eq!(r["why"], "unknown: [status]");
    assert_eq!(r["unknown"], serde_json::json!(["status"]));
    assert_eq!(r["tracked"], Value::Null);
}

#[test]
fn k14_a_worktree_with_submodules_is_kept() {
    let w = old_world();
    w.repo("app");
    let sub = new(&w, "app", "with-submodules");
    // the marker file is enough for the classification; no submodule is cloned
    std::fs::write(
        sub.join(".gitmodules"),
        "[submodule \"x\"]\n\tpath = x\n\turl = ../x\n",
    )
    .unwrap();
    w.git(&sub, &["add", ".gitmodules"]);
    w.git(&sub, &["commit", "-q", "-m", "modules"]);
    w.git(
        &w.repos.join("app"),
        &["merge", "-q", "--ff-only", "with-submodules"],
    );
    let all = rows(&w, &[]);
    assert_eq!(
        verdict(&all, &sub),
        ("keep".to_string(), "contains submodules".to_string())
    );
    assert_eq!(row_for(&all, &sub)["submodules"], true);
}

#[test]
fn e7_missing_tools_are_unknown_facts_not_crashes() {
    let mut w = old_world();
    let app = w.repo("app");
    w.git(
        &app,
        &[
            "remote",
            "add",
            "origin",
            "https://git.example.test/example-org/example-repo.git",
        ],
    );
    let finished = new(&w, "app", "finished");
    w.set("pr", "lookup = \"gh\"\nhosts = [\"git.example.test\"]");
    w.set("in_use", "crontab = true");
    // a PATH with git and nothing else: no ps, no lsof, no gh, no crontab
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let only_git = w.root.join("only-git");
    std::fs::create_dir_all(&only_git).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let f = only_git.join("git");
        std::fs::write(&f, format!("#!/bin/sh\nexec {} \"$@\"\n", real.trim())).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let r = w.wt_env(
        &w.root,
        &["ls", "--json"],
        &[("PATH", only_git.to_str().unwrap())],
        None,
    );
    r.ok();
    let v = r.json();
    let row = &v["result"]["rows"][0];
    assert_eq!(row["path"], finished.to_str().unwrap());
    let unknown: Vec<&str> = row["unknown"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u.as_str().unwrap())
        .collect();
    assert!(
        unknown.contains(&"processes") && unknown.contains(&"cwd"),
        "{unknown:?}"
    );
    // What could not be read is never "unused": the row is kept
    assert_eq!(row["action"], "keep");
    assert!(
        row["why"].as_str().unwrap().starts_with("unknown: ["),
        "{row}"
    );
    // A missing gh is one warning, not a crash
    assert_eq!(v["warnings"][0]["code"], "pr_lookup");
    assert!(
        r.stderr
            .contains("could not list PRs for example-org/example-repo"),
        "{}",
        r.stderr
    );
}

//! Guard protocol tests: the real binary is started with a hook payload on stdin, against real
//! git repositories in a temporary folder. Exit code, stdout and stderr are compared byte for
//! byte in each dialect. The parsing corpus is in `src/guard/tests.rs`.

mod common;

use common::{Run, World, GUARD_ROOM};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn claude(cwd: &Path, command: &str) -> String {
    json!({"session_id": "s-1", "transcript_path": "/home/user/.claude/projects/p/s-1.jsonl", "cwd": cwd,
        "permission_mode": "default", "hook_event_name": "PreToolUse", "tool_name": "Bash",
        "tool_input": {"command": command, "description": "Run a command"}, "tool_use_id": "toolu_1"})
    .to_string()
}

fn codex(cwd: &Path, command: &str) -> String {
    json!({"session_id": "s-2", "transcript_path": null, "cwd": cwd, "hook_event_name": "PreToolUse", "model": "m",
        "permission_mode": "default", "turn_id": "t-1", "tool_name": "Bash", "tool_use_id": "call_1",
        "tool_input": {"command": command}})
    .to_string()
}

fn cursor(cwd: &Path, command: &str) -> String {
    json!({"command": command, "cwd": cwd, "sandbox": false, "hook_event_name": "beforeShellExecution",
        "conversation_id": "c-1", "generation_id": "g-1", "model": "m", "cursor_version": "0.0.0",
        "workspace_roots": [cwd], "user_email": "person@example.test", "transcript_path": null})
    .to_string()
}

fn switch_text(repo: &str, main: &str, name: &str) -> String {
    format!(
        "{repo} is a parent checkout and stays on {main}. Work on branches in a worktree: `wt new {name} <branch>`. \
         If the user asked to have the branch in the parent folder (to apply or run it locally), run \
         `wt promote {name} <branch>`; `wt demote {name}` undoes it."
    )
}

fn out_of_time_text(ms: u64) -> String {
    format!(
        "wt guard ran out of time ({ms} ms) before it could check this command, so it blocked it. \
         Run the command again; if this keeps happening, see `wt doctor`."
    )
}

fn add_text(root: &str) -> String {
    format!(
        "Worktrees go in {root}/<repo>/<slug>. Create one with `wt new <repo> <branch>` (prints the path), \
         or pass a path under {root}/ to git worktree add."
    )
}

fn assert_allow(r: &Run) {
    assert_eq!(
        (r.code, r.stdout.as_str(), r.stderr.as_str()),
        (0, "", ""),
        "expected a silent allow"
    );
}

fn assert_deny(r: &Run, text: &str) {
    assert_eq!(
        (r.code, r.stdout.as_str()),
        (2, ""),
        "expected a deny; stderr: {}",
        r.stderr
    );
    assert_eq!(r.stderr, format!("{text}\n"));
}

/// A parent `app` with a second branch and one linked worktree.
fn world() -> (World, PathBuf, PathBuf) {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["branch", "feature/x"]);
    w.git(&app, &["tag", "v1.0"]);
    let linked = w.wt(&["new", "app", "feature/linked"]).path();
    (w, app, linked)
}

#[test]
fn g1_g2_g3_claude_code_allow_and_deny() {
    let (w, app, _) = world();
    let r = w.guard(&[], &claude(&app, "git switch feature/x"));
    assert_deny(&r, &switch_text(app.to_str().unwrap(), "main", "app"));
    // Allow is exit 0 and nothing on stdout, so the normal permission flow continues
    assert_allow(&w.guard(&[], &claude(&app, "git switch main")));
    assert_allow(&w.guard(&[], &claude(&app, "git status")));
    assert_eq!(
        w.git(&app, &["branch", "--show-current"]),
        "main",
        "the guard never runs the command"
    );
}

#[test]
fn g5_g6_g7_g10_codex_shapes() {
    let (w, app, _) = world();
    let r = w.guard(
        &[],
        &codex(&app, "git worktree add ../scratch -b feature/ACME-123"),
    );
    assert_deny(&r, &add_text(w.worktrees.to_str().unwrap()));
    assert_allow(&w.guard(
        &[],
        &codex(
            &app,
            "git worktree add ../worktrees/app/ok -b feature/ACME-123",
        ),
    ));
    // The older shape, a list. The tool's own folder wins over the session folder.
    let old = json!({"session_id": "s-2", "cwd": w.root, "tool_name": "shell",
        "tool_input": {"command": ["bash", "-lc", "git switch feature/x"], "workdir": app}})
    .to_string();
    assert_deny(
        &w.guard(&[], &old),
        &switch_text(app.to_str().unwrap(), "main", "app"),
    );
    // v1 took the session folder first: with the session elsewhere it let this through
    let session_in_parent = json!({"cwd": app, "tool_name": "shell",
        "tool_input": {"command": ["bash", "-lc", "git switch feature/x"], "workdir": w.root}})
    .to_string();
    assert_allow(&w.guard(&[], &session_in_parent));
}

#[test]
fn g13_g14_g15_cursor_allow_and_deny() {
    let (w, app, _) = world();
    let r = w.guard(&["--cursor"], &cursor(&app, "gh pr checkout 12"));
    let text = switch_text(app.to_str().unwrap(), "main", "app");
    let quoted = Value::String(text.clone()).to_string();
    assert_eq!(
        r.code, 0,
        "Cursor reads the decision from stdout, never from the exit code"
    );
    assert_eq!(r.stdout, format!("{{\"permission\": \"deny\", \"user_message\": {quoted}, \"agent_message\": {quoted}}}\n"));
    assert_eq!(r.stderr, "");
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["user_message"], text);
    let r = w.guard(&["--cursor"], &cursor(&app, "gh pr view 12"));
    assert_eq!(
        (r.code, r.stdout.as_str(), r.stderr.as_str()),
        (0, "{\"permission\": \"allow\"}\n", "")
    );
    // the fast path answers in the dialect too
    let r = w.guard(&["--cursor"], &cursor(&app, "ls"));
    assert_eq!(r.stdout, "{\"permission\": \"allow\"}\n");
    // the dialect follows the flag, the reader takes any shape
    let r = w.guard(&["--cursor"], &claude(&app, "git switch feature/x"));
    assert!(
        r.stdout.starts_with("{\"permission\": \"deny\""),
        "{}",
        r.stdout
    );
    let r = w.guard(&[], &cursor(&app, "gh pr checkout 12"));
    assert_deny(&r, &text);
}

#[test]
fn g21_g26_home_is_shortened_in_the_texts() {
    let mut w = World::new();
    let repos = w.home.join("src");
    let worktrees = repos.join("worktrees");
    std::fs::create_dir_all(&worktrees).unwrap();
    w.set(
        "roots",
        &format!(
            "repos = \"~/src\"\nworktrees = \"~/src/worktrees\"\nstate = \"{}\"",
            w.state.display()
        ),
    );
    let app = w.repo_at(&repos.join("example-repo"));
    w.git(&app, &["branch", "feature/ACME-123"]);
    let r = w.guard(&[], &claude(&app, "git switch feature/ACME-123"));
    assert_deny(
        &r,
        &switch_text("~/src/example-repo", "main", "example-repo"),
    );
    let r = w.guard(
        &[],
        &claude(&app, "git worktree add ../scratch -b feature/ACME-123"),
    );
    assert_deny(&r, &add_text("~/src/worktrees"));
    // ~ and $HOME in the command resolve to the hook's home
    assert_allow(&w.guard(
        &[],
        &claude(&app, "git worktree add ~/src/worktrees/example-repo/x -b x"),
    ));
    let r = w.guard(
        &[],
        &claude(
            &w.root,
            "cd \"$HOME/src/example-repo\" && git checkout -b new",
        ),
    );
    assert_eq!(r.code, 2);
}

#[test]
fn g43_the_fast_path_reads_no_file_and_writes_no_log() {
    let (w, app, _) = world();
    // a config that cannot be loaded would be logged on the slow path
    std::fs::write(&w.config_file, "this is not toml").unwrap();
    for cmd in [
        "ls -la",
        "cargo test --all",
        "git status && git diff --stat",
        "echo \"hello 'there'\"",
    ] {
        assert_allow(&w.guard(&[], &claude(&app, cmd)));
    }
    // with a config that cannot be loaded, the log goes to the default state folder
    let fallback = w.home.join(".local/state/wt/guard.jsonl");
    assert!(
        !fallback.exists() && !w.state.join("guard.jsonl").exists(),
        "nothing was logged, so the config was never read"
    );
    // the slow path does read it: allow, and one log line
    assert_allow(&w.guard(&[], &claude(&app, "git switch feature/x")));
    let log = common::read_jsonl(&fallback);
    assert_eq!(log.len(), 1);
    assert_eq!(
        (log[0]["kind"].as_str(), log[0]["rule"].as_str()),
        (Some("error"), Some("config"))
    );
}

#[test]
fn g38_g39_g40_broken_input_allows_and_leaves_one_log_line() {
    let (w, app, _) = world();
    let big = format!(
        "{{\"command\": \"git switch feature/x {}\", \"cwd\": {:?}}}",
        "x".repeat(2 * 1024 * 1024),
        app
    );
    let cases: Vec<(&str, String)> = vec![
        ("not json", "git switch feature/x".to_string()),
        ("empty", String::new()),
        (
            "an array",
            json!([{"command": "git switch feature/x", "cwd": app}]).to_string(),
        ),
        ("a string", json!("git switch feature/x").to_string()),
        (
            "tool_input is a string",
            json!({"cwd": app, "tool_name": "Bash", "tool_input": "git switch feature/x"})
                .to_string(),
        ),
        (
            "command is a number",
            json!({"cwd": app, "command": 5}).to_string(),
        ),
        (
            "command list with a number",
            json!({"cwd": app, "tool_input": {"command": ["git", 5]}}).to_string(),
        ),
        ("2 MiB", big),
        ("unbalanced quote", claude(&app, "git switch \"feature/x")),
    ];
    for (i, (name, payload)) in cases.iter().enumerate() {
        let r = w.guard(&[], payload);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (0, "", ""),
            "{name}"
        );
        // Cursor blocks on output that is not valid JSON, so the allow object is always printed
        let r = w.guard(&["--cursor"], payload);
        assert_eq!(
            (r.code, r.stdout.as_str()),
            (0, "{\"permission\": \"allow\"}\n"),
            "{name}"
        );
        let log = w.guard_log();
        assert_eq!(log.len(), (i + 1) * 2, "{name}: one line per call");
        let last = &log[log.len() - 1];
        assert_eq!(last["kind"], "error", "{name}");
        assert_eq!(last["dialect"], "cursor");
        assert!(last["at"].as_str().unwrap().len() >= 20);
    }
    // The log never holds the payload or the command text
    let raw = std::fs::read_to_string(w.state.join("guard.jsonl")).unwrap();
    assert!(
        !raw.contains("feature/x") && !raw.contains("git switch"),
        "{raw}"
    );
    assert!(raw.len() < 8_000, "short lines only");
}

#[test]
fn g19_denials_are_logged_without_the_payload() {
    let (w, app, _) = world();
    let r = w.guard(
        &["--cursor"],
        &cursor(&app, "git switch feature/x # secret-token-123"),
    );
    assert!(r.stdout.contains("\"deny\""));
    w.guard(&[], &claude(&app, "git worktree add /tmp/secret-dir-456"));
    let log = w.guard_log();
    assert_eq!(log.len(), 2);
    assert_eq!(
        (
            log[0]["kind"].as_str(),
            log[0]["rule"].as_str(),
            log[0]["dialect"].as_str()
        ),
        (Some("deny"), Some("parent_switch"), Some("cursor"))
    );
    assert_eq!(
        (
            log[1]["kind"].as_str(),
            log[1]["rule"].as_str(),
            log[1]["dialect"].as_str()
        ),
        (Some("deny"), Some("worktree_add"), Some("hook"))
    );
    assert_eq!(log[0]["detail"], "app");
    let raw = std::fs::read_to_string(w.state.join("guard.jsonl")).unwrap();
    for secret in [
        "secret-token-123",
        "secret-dir-456",
        "person@example.test",
        "feature/x",
        "transcript",
    ] {
        assert!(!raw.contains(secret), "the log holds {secret}: {raw}");
    }
    // allows on the slow path leave nothing
    assert_allow(&w.guard(&[], &claude(&app, "git switch main")));
    assert_eq!(w.guard_log().len(), 2);
}

#[test]
fn g8_only_shell_tools_are_looked_at() {
    let (w, app, _) = world();
    let payload = |tool: &str| {
        json!({"cwd": app, "tool_name": tool, "tool_input": {"command": "*** Begin Patch\n+git switch feature/x\n*** End Patch"}}).to_string()
    };
    // v1 had no matcher for Codex and denied a patch that adds this line to a file
    assert_allow(&w.guard(&[], &payload("apply_patch")));
    assert_allow(&w.guard(&[], &payload("Edit")));
    for tool in ["Bash", "Shell", "shell", "exec_command", "local_shell"] {
        let p = json!({"cwd": app, "tool_name": tool, "tool_input": {"command": "git switch feature/x"}}).to_string();
        assert_eq!(w.guard(&[], &p).code, 2, "{tool}");
    }
    // no tool name at all (Cursor): looked at
    assert_eq!(
        w.guard(
            &[],
            &json!({"cwd": app, "command": "git switch feature/x"}).to_string()
        )
        .code,
        2
    );
}

#[test]
fn nothing_to_enforce_means_allow() {
    let (mut w, app, _) = world();
    let p = claude(&app, "git switch feature/x");
    assert_eq!(w.guard(&[], &p).code, 2);
    // WT_GUARD=off in the hook's environment
    let r = w.wt_env(
        &w.home,
        &["guard"],
        &[("WT_GUARD", "off"), GUARD_ROOM],
        Some(p.as_bytes()),
    );
    assert_allow(&r);
    // guard.enabled = false
    w.set("guard", "enabled = false");
    assert_allow(&w.guard(&[], &p));
    w.set("guard", "enabled = true");
    assert_eq!(w.guard(&[], &p).code, 2);
    let logged = w.guard_log().len();
    // no roots: nothing to enforce, and not an error
    std::fs::write(
        &w.config_file,
        format!("[roots]\nstate = \"{}\"\n", w.state.display()),
    )
    .unwrap();
    assert_allow(&w.guard(&[], &p));
    // no config file at all
    let r = w.wt_env(
        &w.home,
        &["guard"],
        &[
            ("WT_CONFIG", ""),
            ("WT_STATE", w.state.to_str().unwrap()),
            GUARD_ROOM,
        ],
        Some(p.as_bytes()),
    );
    assert_allow(&r);
    assert_eq!(w.guard_log().len(), logged, "none of these is logged");
}

#[test]
fn a3_g30_unknown_flags_are_ignored_and_logged_and_never_exit_2() {
    let (w, app, _) = world();
    // a mistyped hook entry must not block every command: usage problems never exit 2
    let r = w.guard(&["--cursr"], &claude(&app, "ls"));
    assert_allow(&r);
    let r = w.guard(&["--help"], "");
    assert_eq!(r.code, 0);
    // the decision is still made
    let r = w.guard(&["--verbose"], &claude(&app, "git switch feature/x"));
    assert_eq!(r.code, 2);
    let log = w.guard_log();
    assert!(
        log.iter().filter(|l| l["rule"] == "usage").count() >= 3,
        "{log:?}"
    );
}

#[test]
fn g22_g24_g27_real_repositories() {
    let (w, app, linked) = world();
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(app.join("src/lib.rs"), "x").unwrap();
    let deny = |cwd: &Path, cmd: &str| {
        assert_eq!(
            w.guard(&[], &claude(cwd, cmd)).code,
            2,
            "should deny in {}: {cmd}",
            cwd.display()
        )
    };
    let allow = |cwd: &Path, cmd: &str| assert_allow(&w.guard(&[], &claude(cwd, cmd)));
    let app_s = app.to_str().unwrap();

    for cmd in [
        "git switch feature/x",
        "git checkout feature/x",
        "git checkout feature/x --",
        "git checkout v1.0",
        "git checkout -b new",
        "git switch --detach",
        "git checkout -",
        "git checkout HEAD~0",
        "env git switch feature/x",
        "bash -lc 'git switch feature/x'",
        "(cd . && git switch feature/x)",
        "gh co 7",
        "gh pr checkout 7",
        "git worktree add ../scratch",
        "git worktree add /tmp/somewhere -b x",
        "git worktree add --orphan ../x",
        // a variable the command set itself, and wrappers that run a command
        "BR=feature/x; git switch $BR",
        "export BR=feature/x && git checkout \"$BR\"",
        "find . -maxdepth 0 -exec git switch feature/x \\;",
        "watch -n1 git switch feature/x",
        "script -q /dev/null git switch feature/x",
        "f() { git switch feature/x; }; f",
    ] {
        deny(&app, cmd);
    }
    deny(&app.join("src"), "git switch feature/x");
    deny(&w.root, &format!("cd {app_s} && git switch feature/x"));
    deny(&w.root, &format!("git -C {app_s} switch feature/x"));
    deny(
        &w.root,
        &format!("git --git-dir={app_s}/.git --work-tree={app_s} checkout feature/x"),
    );
    deny(
        &w.root,
        &format!("GIT_DIR={app_s}/.git git checkout feature/x"),
    );
    deny(&linked, "git worktree add ../../../scratch");
    deny(&linked, &format!("cd {app_s} && git switch feature/x"));

    for cmd in [
        "git switch main",
        "git checkout main",
        "git checkout -- README.md",
        "git checkout README.md",
        "git checkout src",
        "git checkout feature/x README.md",
        "git checkout feature/x -- README.md",
        "git checkout HEAD",
        "git checkout no-such-thing",
        "git switch no-such-branch",
        "echo \"then run: git switch feature/x\"",
        "git commit -m 'git switch feature/x'",
        "cat <<EOF\ngit switch feature/x\nEOF",
        "git worktree add ../worktrees/app/new -b new",
        "git worktree list",
        "gh pr checkout --help",
        "gh co --help",
        "BR=main; git switch $BR",
        "BR=feature/x; read BR; git switch $BR",
    ] {
        allow(&app, cmd);
    }
    // a linked worktree is never a parent
    for cmd in [
        "git switch feature/x",
        "git checkout -b new",
        "gh pr checkout 7",
        "git worktree add ../another -b another",
    ] {
        allow(&linked, cmd);
    }
    // a repo outside the repos root, a folder that is no repo, a folder that does not exist
    let outside = w.repo_at(&w.root.join("elsewhere/app"));
    w.git(&outside, &["branch", "feature/x"]);
    allow(&outside, "git switch feature/x");
    allow(&outside, "git worktree add ../x");
    allow(&w.root, "git switch feature/x");
    allow(&app.join("gone"), "git switch feature/x");
    // No folder in the payload
    assert_allow(&w.guard(&[], &json!({"command": "git switch feature/x"}).to_string()));
    assert_eq!(
        w.guard(
            &[],
            &json!({"command": format!("cd {app_s} && git switch feature/x")}).to_string()
        )
        .code,
        2
    );
}

#[test]
fn refs_are_found_packed_and_through_the_remote() {
    let w = World::new();
    let (origin, app) = w.cloned_repo("app", "trunk");
    w.push_to_origin(&origin, "feature/only-remote", "r.txt");
    w.git(&app, &["fetch", "-q", "origin"]);
    w.git(&app, &["branch", "feature/local"]);
    w.git(&app, &["tag", "v2.0"]);
    let check = |packed: &str| {
        // The default branch comes from refs/remotes/origin/HEAD, not from a list of names
        let r = w.guard(&[], &claude(&app, "git switch feature/local"));
        assert_deny(&r, &switch_text(app.to_str().unwrap(), "trunk", "app"));
        assert_allow(&w.guard(&[], &claude(&app, "git switch trunk")));
        assert_allow(&w.guard(&[], &claude(&app, "git checkout origin/trunk")));
        // git would create a tracking branch for a name only the remote has
        assert_eq!(
            w.guard(&[], &claude(&app, "git checkout feature/only-remote"))
                .code,
            2,
            "{packed}"
        );
        assert_eq!(
            w.guard(
                &[],
                &claude(&app, "git checkout origin/feature/only-remote")
            )
            .code,
            2,
            "{packed}"
        );
        assert_eq!(
            w.guard(&[], &claude(&app, "git checkout v2.0")).code,
            2,
            "{packed}"
        );
        assert_allow(&w.guard(&[], &claude(&app, "git checkout feature/unknown")));
        // `main` is not a branch here and not the default: a file checkout of nothing
        assert_allow(&w.guard(&[], &claude(&app, "git checkout main")));
    };
    check("loose refs");
    w.git(&app, &["pack-refs", "--all"]);
    assert!(
        !app.join(".git/refs/heads/feature/local").exists(),
        "the refs are packed now"
    );
    check("packed refs");
}

#[test]
fn a_reftable_repository_is_answered_through_git() {
    let w = World::new();
    let app = w.repos.join("rt");
    std::fs::create_dir_all(&app).unwrap();
    let (ok, _, err) = w.try_git(
        &app,
        &["init", "-q", "-b", "main", "--ref-format=reftable", "."],
    );
    if !ok {
        eprintln!("skipped: this git cannot create a reftable repository ({err})");
        return;
    }
    w.commit(&app, "README.md", "x\n");
    w.git(&app, &["branch", "feature/x"]);
    assert!(app.join(".git/reftable").is_dir());
    // the git calls get what is left of the guard's deadline
    let run = |cmd: &str| w.guard(&[], &claude(&app, cmd));
    assert_deny(
        &run("git switch feature/x"),
        &switch_text(app.to_str().unwrap(), "main", "rt"),
    );
    assert_allow(&run("git switch main"));
    assert_allow(&run("git switch no-such-branch"));
    // A git that does not answer in time: the ref is not known, which is not "no such branch".
    // The guard has no decision, and a switch it may have to block is denied, not allowed.
    w.fake_program("git", "#!/bin/sh\nexec sleep 2\n");
    let r = w.wt_env(
        &w.home,
        &["guard"],
        &[("WT_GUARD_DEADLINE_MS", "300")],
        Some(claude(&app, "git switch main").as_bytes()),
    );
    assert_deny(&r, &out_of_time_text(300));
    let log = w.guard_log();
    let last = log.last().unwrap();
    assert_eq!(
        (last["kind"].as_str(), last["detail"].as_str()),
        (Some("deadline"), Some("no decision after 300 ms")),
        "{log:?}"
    );
}

#[test]
fn h3_a_folder_spelled_in_another_case_and_a_symlinked_folder() {
    let (w, app, _) = world();
    // through a symlink: the canonical path is what counts
    let link = w.root.join("link-to-app");
    std::os::unix::fs::symlink(&app, &link).unwrap();
    assert_eq!(w.guard(&[], &claude(&link, "git switch feature/x")).code, 2);
    // in another case: the same folder only where the file system ignores case
    let upper = w.repos.join("APP");
    let same_folder = upper.is_dir();
    let r = w.guard(&[], &claude(&upper, "git switch feature/x"));
    assert_eq!(
        r.code,
        if same_folder { 2 } else { 0 },
        "case-insensitive file system: {same_folder}"
    );
}

#[test]
fn a_submodule_inside_a_parent_is_not_the_parent() {
    let (w, app, _) = world();
    // the shape git gives a submodule: a `.git` file that points into the parent's modules
    // folder, which has no `commondir`
    let sub = app.join("vendor/lib");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(app.join(".git/modules/lib/refs/heads/feature")).unwrap();
    std::fs::write(app.join(".git/modules/lib/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        app.join(".git/modules/lib/refs/heads/feature/x"),
        "0123456789012345678901234567890123456789\n",
    )
    .unwrap();
    std::fs::write(sub.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();
    assert_allow(&w.guard(&[], &claude(&sub, "git switch feature/x")));
    assert_allow(&w.guard(&[], &claude(&sub, "git checkout -b new")));
}

#[test]
fn per_repo_extra_folders_and_guard_switch() {
    let (mut w, app, _) = world();
    let other = w.repo("other");
    w.git(&other, &["branch", "feature/x"]);
    w.set("repo.app", "extra_worktree_dirs = [\".agents/worktrees\"]");
    assert_allow(&w.guard(
        &[],
        &claude(&app, "git worktree add .agents/worktrees/x -b x"),
    ));
    assert_eq!(
        w.guard(
            &[],
            &claude(&other, "git worktree add .agents/worktrees/x -b x")
        )
        .code,
        2
    );
    w.set("repo.app", "guard = false");
    assert_allow(&w.guard(&[], &claude(&app, "git switch feature/x")));
    assert_eq!(
        w.guard(&[], &claude(&other, "git switch feature/x")).code,
        2
    );
}

#[test]
fn g41_a_payload_that_never_arrives_is_allowed_at_the_deadline_and_logged() {
    let (w, _, _) = world();
    // stdin stays open and nothing is ever written: without a deadline the guard would wait.
    // There is no command to judge, so it is allowed.
    for (flags, want) in [
        (vec!["guard"], ""),
        (vec!["guard", "--cursor"], "{\"permission\": \"allow\"}\n"),
    ] {
        let mut cmd = Command::new(common::BIN);
        cmd.env_clear()
            .env("HOME", &w.home)
            .env("WT_CONFIG", &w.config_file)
            .env("WT_SANDBOX", &w.root)
            .env("WT_STATE", &w.state)
            .env("WT_GUARD_DEADLINE_MS", "40")
            .args(&flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let mut child = cmd.spawn().unwrap();
        let _keep_open = child.stdin.take().unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(out, want);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }
    let log = w.guard_log();
    assert_eq!(log.len(), 2);
    assert!(log.iter().all(|l| l["kind"] == "deadline"), "{log:?}");
    assert_eq!(log[0]["detail"], "stdin still open after 40 ms");
}

#[test]
fn g41_a_command_it_may_block_is_denied_when_the_deadline_passes() {
    let (w, app, _) = world();
    // A config file that never finishes reading (a FIFO nobody writes): the guard holds a
    // command that names `switch`, and no decision comes. Allowing it would let a busy machine
    // switch a parent checkout, so the deadline denies it and says why.
    let fifo = w.root.join("slow-config.toml");
    let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());
    let run = |flags: &[&str], command: &str| {
        let mut args = vec!["guard"];
        args.extend_from_slice(flags);
        let started = Instant::now();
        let r = w.wt_env(
            &w.home,
            &args,
            &[
                ("WT_CONFIG", fifo.to_str().unwrap()),
                ("WT_STATE", w.state.to_str().unwrap()),
                ("WT_GUARD_DEADLINE_MS", "40"),
            ],
            Some(claude(&app, command).as_bytes()),
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
        r
    };
    let text = out_of_time_text(40);
    assert_deny(&run(&[], "git switch feature/x"), &text);
    // it may be a file checkout the rules would allow; without a decision it is denied as well
    assert_deny(&run(&[], "git checkout -- README.md"), &text);
    let r = run(&["--cursor"], "git worktree add ../scratch");
    let quoted = Value::String(text.clone()).to_string();
    assert_eq!(
        (r.code, r.stdout.as_str()),
        (0, format!("{{\"permission\": \"deny\", \"user_message\": {quoted}, \"agent_message\": {quoted}}}\n").as_str())
    );
    let log = w.guard_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(
        log.iter()
            .all(|l| l["kind"] == "deadline" && l["detail"] == "no decision after 40 ms"),
        "{log:?}"
    );
    // a command without the guarded words is answered before any file is read
    assert_allow(&run(&[], "cargo test --all"));
    assert_eq!(w.guard_log().len(), 3);
}

#[test]
fn g41_a_deadline_before_the_config_was_read_is_logged_in_the_configured_state_folder() {
    let (w, _, _) = world();
    // No WT_STATE: the state folder is named only in the config file, which the guard has not
    // read when stdin never ends. The line must still land where `wt doctor` reads it, not in
    // the default folder under the home folder.
    let mut cmd = Command::new(common::BIN);
    cmd.env_clear()
        .env("HOME", &w.home)
        .env("WT_CONFIG", &w.config_file)
        .env("WT_SANDBOX", &w.root)
        .env("WT_GUARD_DEADLINE_MS", "40")
        .arg("guard")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let _keep_open = child.stdin.take().unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let log = w.guard_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["kind"], "deadline");
    assert!(
        !w.home.join(".local/state/wt/guard.jsonl").exists(),
        "nothing in the default folder"
    );
    // A config that cannot be loaded: the default folder is all there is.
    std::fs::write(&w.config_file, "not = [toml").unwrap();
    let mut child = cmd.spawn().unwrap();
    let _keep_open = child.stdin.take().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let fallback = common::read_jsonl(&w.home.join(".local/state/wt/guard.jsonl"));
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0]["kind"], "deadline");
}

#[test]
fn the_guard_log_is_cut_at_one_mebibyte() {
    let (w, app, _) = world();
    let file = w.state.join("guard.jsonl");
    let line = format!(
        "{}\n",
        json!({"at": "2026-01-01T00:00:00+00:00", "kind": "error", "dialect": "hook", "rule": "old", "detail": "x".repeat(100)})
    );
    std::fs::write(&file, line.repeat(1_200_000 / line.len() + 1)).unwrap();
    assert!(std::fs::metadata(&file).unwrap().len() > 1024 * 1024);
    assert_eq!(w.guard(&[], &claude(&app, "git switch feature/x")).code, 2);
    let size = std::fs::metadata(&file).unwrap().len();
    assert!(size < 600 * 1024, "the file was cut: {size}");
    let log = w.guard_log(); // every line still parses: the cut is at a line boundary
    assert_eq!(log.last().unwrap()["kind"], "deny");
    assert_eq!(log[0]["rule"], "old");
}

#[test]
fn the_guard_log_stays_inside_the_sandbox() {
    let (w, app, _) = world();
    let outside = tempfile::tempdir().unwrap();
    // the state folder points outside the sandbox: the config is refused (allow), and nothing
    // is written there
    let r = w.wt_env(
        &w.home,
        &["guard"],
        &[("WT_STATE", outside.path().to_str().unwrap()), GUARD_ROOM],
        Some(claude(&app, "git switch feature/x").as_bytes()),
    );
    assert_allow(&r);
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

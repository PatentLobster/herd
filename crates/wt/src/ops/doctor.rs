//! `wt doctor`: one line per check, `ok` or `NO`. Exit 0 when every check
//! passes, else 1. It changes nothing except its own time stamp in the state folder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::{json, Value};

use crate::config::Env;
use crate::error::Result;
use crate::git::refs::{self, GitRefs};
use crate::git::worktree;
use crate::inuse::procs;
use crate::inuse::sessions::parse_time;
use crate::inventory::short;
use crate::ops::{integration, App, Outcome};
use crate::paths;
use crate::repo;
use crate::state::{epoch, Marker};

#[derive(Debug, Clone)]
pub struct Check {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub note: String,
}

fn check(id: &str, name: impl Into<String>, ok: bool, note: impl Into<String>) -> Check {
    Check {
        id: id.to_string(),
        name: name.into(),
        ok,
        note: note.into(),
    }
}

fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: access() on a NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// The folder itself when it exists, else its closest existing ancestor.
fn existing_ancestor(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    while !cur.exists() {
        if !cur.pop() {
            break;
        }
    }
    cur
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Guard errors and missed deadlines in `guard.jsonl` since the last doctor run. The
/// stamp remembers the time of the newest error it has seen and how many errors carried that
/// same second, so an error in the second of a doctor run is counted once: not twice, not never.
///
/// `fallback` is the default state folder (`guard::early_state_dir`). The guard writes there
/// when it could not read the config in time to learn `roots.state`; with a custom state folder
/// those lines would otherwise never be counted.
fn guard_log(state: &Path, fallback: Option<&Path>, now: i64) -> Check {
    let file = state.join("guard.jsonl");
    let fallback_file = fallback
        .filter(|f| paths::canon(f) != paths::canon(state))
        .map(|f| f.join("guard.jsonl"));
    let mut text = read(&file).unwrap_or_default();
    let mut elsewhere = 0usize;
    if let Some(extra) = fallback_file.as_deref().and_then(read) {
        elsewhere = extra.lines().count();
        text.push('\n');
        text.push_str(&extra);
    }
    let stamp_file = state.join("doctor.json");
    let stamp: Option<Value> = read(&stamp_file).and_then(|t| serde_json::from_str(&t).ok());
    let stamp_num = |key: &str| {
        stamp
            .as_ref()
            .and_then(|v| v.get(key).and_then(Value::as_i64))
    };
    let seen_at = stamp_num("seen_at").unwrap_or(i64::MIN);
    let seen_n = stamp_num("seen_n").unwrap_or(0);
    let mut errors: Vec<i64> = Vec::new();
    let mut denies = 0u64;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("kind").and_then(Value::as_str) {
            Some("error") | Some("deadline") => errors.push(
                v.get("at")
                    .and_then(Value::as_str)
                    .and_then(parse_time)
                    .unwrap_or(now),
            ),
            Some("deny") => denies += 1,
            _ => {}
        }
    }
    let newer = errors.iter().filter(|t| **t > seen_at).count() as i64;
    let same = errors.iter().filter(|t| **t == seen_at).count() as i64;
    let fresh = newer + (same - seen_n).max(0);
    let newest = errors.iter().copied().max();
    let (next_at, next_n) = match newest {
        Some(t) if t >= seen_at => (t, errors.iter().filter(|x| **x == t).count() as i64),
        _ => (seen_at, seen_n),
    };
    // The stamp is the one thing doctor writes: its own file, in its own state folder.
    if state.is_dir() || std::fs::create_dir_all(state).is_ok() {
        let mut v = json!({"at": now});
        if next_at != i64::MIN {
            v["seen_at"] = json!(next_at);
            v["seen_n"] = json!(next_n);
        }
        let _ = std::fs::write(&stamp_file, format!("{v}\n"));
    }
    let since = if stamp.is_none() {
        "so far"
    } else {
        "since the last doctor run"
    };
    check(
        "guard_errors",
        "guard fails open without errors",
        fresh == 0,
        format!(
            "{fresh} errors {since}, {} in the log, {denies} denials; {}{}",
            errors.len(),
            file.display(),
            match (&fallback_file, elsewhere) {
                (Some(f), n) if n > 0 => format!(
                    " and {n} lines in {} (written before the config could be read)",
                    f.display()
                ),
                _ => String::new(),
            }
        ),
    )
}

fn median_ms(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[v.len() / 2]
}

/// Start the guard as a harness does, `runs` times, and return the median in milliseconds.
fn time_guard(bin: &Path, payload: &str, runs: usize) -> Option<f64> {
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let started = Instant::now();
        let mut child = Command::new(bin)
            .arg("guard")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        child.stdin.take()?.write_all(payload.as_bytes()).ok()?;
        let status = child.wait().ok()?;
        if status.code() != Some(0) {
            return None;
        }
        times.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    Some(median_ms(times))
}

/// The guard's latency on this machine: 20 calls on the fast path and 20 on
/// the slow path. Both sample commands are allowed, so nothing is logged.
fn guard_speed(app: &App, env: &Env) -> Check {
    let name = "guard answers within its budget";
    let Ok(bin) = std::env::current_exe() else {
        return check("guard_speed", name, false, "cannot find this binary");
    };
    let cwd = app
        .cfg
        .worktrees
        .clone()
        .unwrap_or_else(|| PathBuf::from("/"));
    let payload = |command: &str| {
        json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "cwd": cwd,
               "tool_input": {"command": command}})
        .to_string()
    };
    let budget: f64 = env
        .non_empty("WT_PERF_BUDGET_MS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    let fast = time_guard(&bin, &payload("ls -la"), 20);
    let slow = time_guard(&bin, &payload("git checkout -- README.md"), 20);
    match (fast, slow) {
        (Some(f), Some(s)) => check(
            "guard_speed",
            name,
            f < budget && s < budget,
            format!(
                "median of 20: fast path {f:.1} ms, slow path {s:.1} ms; budget {budget:.0} ms"
            ),
        ),
        _ => check(
            "guard_speed",
            name,
            false,
            "the guard did not run or did not allow the sample command",
        ),
    }
}

/// Is the guard (and for Claude Code the two worktree hooks) registered.
fn harness_checks(app: &App, out: &mut Vec<Check>) {
    let cfg = &app.cfg;
    let mut guard_in: Vec<&str> = Vec::new();
    for spec in integration::HOOK_FILES {
        let name = spec.harness;
        let Some(file) = integration::hook_file(cfg, name) else {
            continue;
        };
        let dir_exists = file.parent().map(Path::is_dir).unwrap_or(false);
        let shown = paths::tilde(&file, cfg.home.as_deref());
        if !dir_exists {
            out.push(check(
                &format!("{name}_guard"),
                format!("{name} guard hook"),
                true,
                format!(
                    "{name} is not installed (no {})",
                    paths::tilde(file.parent().unwrap_or(&file), cfg.home.as_deref())
                ),
            ));
            continue;
        }
        let text = read(&file).unwrap_or_default();
        let doc: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let hooks = doc.get("hooks").cloned().unwrap_or(Value::Null);
        let (event, needle) = match name {
            "cursor" => ("beforeShellExecution", "wt guard --cursor"),
            _ => ("PreToolUse", "wt guard"),
        };
        let under = hooks.get(event).map(Value::to_string).unwrap_or_default();
        let has_guard = under.contains(needle);
        let count = under.matches(needle).count();
        let mut note = shown.clone();
        if has_guard {
            guard_in.push(name);
            if count > 1 {
                note.push_str(&format!("; registered {count} times"));
            }
            match name {
                "codex" => note.push_str("; whether Codex trusts this hook definition cannot be seen from here"),
                "cursor" if guard_in.contains(&"claude") => note.push_str(
                    "; Cursor also loads Claude Code hooks, so the guard may run twice per command (same answer)",
                ),
                _ => {}
            }
        } else {
            note.push_str(&format!("; see `wt integration show {name}`"));
        }
        out.push(check(
            &format!("{name}_guard"),
            format!("{name} {event} guard"),
            has_guard,
            note,
        ));
        if name == "claude" {
            let flat = hooks.to_string();
            out.push(check(
                "claude_worktree_hooks",
                "claude WorktreeCreate/Remove",
                flat.contains("wt hook create") && flat.contains("wt hook remove"),
                shown,
            ));
        }
    }
}

/// The optional checks, each off until the config names its files.
fn optional_checks(app: &App, out: &mut Vec<Check>) {
    let cfg = &app.cfg;
    let home = cfg.home.as_deref();
    let Ok((_, worktrees)) = cfg.roots() else {
        return;
    };
    let label = short(worktrees, cfg);
    for (file, key) in &cfg.doctor.toml_dirs {
        let name = format!("{} {key} is under {label}", paths::tilde(file, home));
        let value = read(file)
            .and_then(|t| t.parse::<toml::Table>().ok())
            .and_then(|t| {
                let mut cur = toml::Value::Table(t);
                for seg in key.split('.') {
                    cur = cur.get(seg)?.clone();
                }
                cur.as_str().map(String::from)
            });
        match value {
            Some(v) => {
                let p = paths::canon(&paths::expand_tilde(&v, home));
                out.push(check(
                    "toml_dir",
                    name,
                    paths::under(&p, worktrees, cfg.fold_case),
                    v,
                ));
            }
            None => out.push(check("toml_dir", name, false, "unset")),
        }
    }
    for link in &cfg.doctor.symlinks {
        let is_link = std::fs::symlink_metadata(link)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let ok = is_link && paths::under(&paths::canon(link), worktrees, cfg.fold_case);
        out.push(check(
            "symlink",
            format!("{} → {label}", paths::tilde(link, home)),
            ok,
            if is_link { "" } else { "not a symlink" },
        ));
    }
    for file in &cfg.doctor.instruction_files {
        let ok = read(file)
            .map(|t| t.contains(&cfg.doctor.instruction_marker))
            .unwrap_or(false);
        out.push(check(
            "instructions",
            format!("instructions in {}", paths::tilde(file, home)),
            ok,
            if ok {
                ""
            } else {
                "see `wt integration show instructions`"
            },
        ));
    }
}

pub fn run(app: &mut App, env: &Env) -> Result<Outcome> {
    let (repos_root, worktrees_root) = app.cfg.roots()?;
    let (repos_root, worktrees_root) = (repos_root.to_path_buf(), worktrees_root.to_path_buf());
    let home = app.cfg.home.clone();
    let mut checks: Vec<Check> = Vec::new();

    // The config, the roots, the state folder.
    let cfg_note = match (&app.cfg.file, app.cfg.file_loaded) {
        (Some(f), true) => paths::tilde(f, home.as_deref()),
        _ => "no config file; the roots come from the environment".to_string(),
    };
    checks.push(check("config", "config loads", true, cfg_note));
    checks.push(check(
        "roots",
        "repos root exists",
        repos_root.is_dir(),
        format!(
            "{}; worktrees root {}{}",
            paths::tilde(&repos_root, home.as_deref()),
            paths::tilde(&worktrees_root, home.as_deref()),
            if worktrees_root.is_dir() {
                ""
            } else {
                " (created by the first `wt new`)"
            }
        ),
    ));
    let state_dir = app.cfg.state_dir()?.to_path_buf();
    checks.push(check(
        "state",
        "state folder is writable",
        writable(&existing_ancestor(&state_dir)),
        state_dir.display().to_string(),
    ));

    // The in-use probes that every destructive command depends on.
    // Without them `rm`, `clean --apply` and `hook remove` refuse everything (exit 9).
    let ps = procs::ps_table().is_ok();
    let source = procs::path_source();
    let cwds = procs::cwd_table().is_ok();
    let fix = if source == "lsof" {
        "; install lsof, or every removal is refused (exit 9)"
    } else {
        "; every removal is refused until it can be read (exit 9)"
    };
    checks.push(check(
        "probes",
        format!("in-use probes run (ps, {source})"),
        ps && cwds,
        match (ps, cwds) {
            (true, true) => String::new(),
            (false, true) => {
                "ps failed; every removal is refused until it runs (exit 9)".to_string()
            }
            (true, false) => format!("{source} failed{fix}"),
            (false, false) => format!("ps and {source} failed{fix}"),
        },
    ));
    if let Some(src) = app.panes.as_deref() {
        let res = src.panes();
        checks.push(check(
            "pane_snapshot",
            format!("pane snapshot from {}", src.name()),
            res.is_ok(),
            match &res {
                Ok(p) => format!("{} panes; optional, wt works without it", p.len()),
                Err(e) => format!(
                    "{}; optional, the other checks still run",
                    e.chars().take(120).collect::<String>()
                ),
            },
        ));
    }
    if app.cfg.pr.lookup {
        let gh = crate::exec::run(
            Command::new("gh").arg("--version"),
            std::time::Duration::from_secs(10),
        );
        checks.push(check(
            "pr_lookup",
            "PR lookup tool (gh) is installed",
            gh.ok(),
            if gh.ok() {
                "optional; a failed lookup only means no PR state".to_string()
            } else {
                "not found; set pr.lookup = \"off\" or install it. Lookups fail soft".to_string()
            },
        ));
    }

    // The guard: registered, failing open quietly, fast.
    harness_checks(app, &mut checks);
    let fallback = crate::guard::early_state_dir(env);
    checks.push(guard_log(&state_dir, fallback.as_deref(), epoch(app.now)));
    checks.push(guard_speed(app, env));
    optional_checks(app, &mut checks);

    // The layout itself.
    let state = app.state()?;
    let mut strays: Vec<String> = Vec::new();
    let mut off: Vec<String> = Vec::new();
    let mut promoted: Vec<String> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for parent in repo::parents(&app.cfg)? {
        match worktree::list(&app.git, &parent.path) {
            Ok(all) => {
                let extra = app.cfg.extra_dirs_of(&parent.name, &parent.path);
                for w in all.iter().skip(1) {
                    let p = paths::canon(&w.path);
                    let fold = app.cfg.fold_case;
                    if !paths::under(&p, &worktrees_root, fold)
                        && !extra.iter().any(|d| paths::under(&p, d, fold))
                    {
                        strays.push(short(&p, &app.cfg));
                    }
                }
            }
            Err(_) => unreadable.push(parent.name.clone()),
        }
        let main = refs::default_branch(
            &app.cfg,
            &parent.name,
            &GitRefs {
                git: &app.git,
                repo: &parent.path,
            },
        );
        let cur = refs::current_branch(&app.git, &parent.path);
        let on = match cur.as_deref() {
            Some("") => "detached HEAD".to_string(),
            Some(b) => b.to_string(),
            None => "unknown".to_string(),
        };
        match state.marker(&parent) {
            Marker::Mine(p) if cur.as_deref() == Some(p.branch.as_str()) => {
                // A promoted parent is reported as promoted, not as "off main".
                promoted.push(format!("{} ({})", parent.name, p.branch));
            }
            Marker::Mine(p) => stale.push(format!(
                "{}: the marker says {} but the parent is on {on}; run `wt demote {}`",
                parent.name, p.branch, parent.name
            )),
            Marker::Other(_) | Marker::Corrupt => stale.push(format!(
                "{}: {} cannot be used",
                parent.name,
                state.marker_path(&parent).display()
            )),
            Marker::None => {
                if cur.as_deref() != Some(main.as_str()) {
                    off.push(format!("{} ({on})", parent.name));
                }
            }
        }
    }
    checks.push(check(
        "strays",
        "no worktrees outside the worktrees root",
        strays.is_empty() && unreadable.is_empty(),
        if strays.is_empty() && unreadable.is_empty() {
            "0".to_string()
        } else {
            let mut note = format!(
                "{}: {}",
                strays.len(),
                strays.iter().take(5).cloned().collect::<Vec<_>>().join(" ")
            );
            if !unreadable.is_empty() {
                note.push_str(&format!("; could not list {}", unreadable.join(" ")));
            }
            note
        },
    ));
    checks.push(check(
        "parents",
        "parents on their default branch",
        off.is_empty(),
        match (off.is_empty(), promoted.is_empty()) {
            (true, true) => String::new(),
            (true, false) => format!("promoted: {}", promoted.join(", ")),
            (false, true) => off.join(" "),
            (false, false) => format!("{}; promoted: {}", off.join(" "), promoted.join(", ")),
        },
    ));
    checks.push(check(
        "markers",
        "promoted markers match their parents",
        stale.is_empty(),
        stale.join("; "),
    ));

    let mut text = String::new();
    for c in &checks {
        text.push_str(&format!(
            "  {} {}",
            if c.ok { "ok " } else { "NO " },
            c.name
        ));
        if !c.note.is_empty() {
            text.push_str(&format!("  ({})", c.note));
        }
        text.push('\n');
    }
    let all_ok = checks.iter().all(|c| c.ok);
    let json_checks: Vec<Value> = checks
        .iter()
        .map(|c| json!({"id": c.id, "name": c.name, "ok": c.ok, "note": c.note}))
        .collect();
    Ok(Outcome {
        text,
        result: json!({ "checks": json_checks }),
        exit: if all_ok { 0 } else { 1 },
    })
}

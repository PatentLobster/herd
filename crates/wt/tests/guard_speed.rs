//! Guard latency. Two measurements:
//!
//! 1. The real binary, one process per call, as a harness starts it: spawn, payload on stdin,
//!    wait for the exit. This is the number a user feels.
//! 2. The decision alone, in this process, without the process start.
//!
//! Run with `cargo test --release --test guard_speed -- --nocapture` to see the numbers.
//! `WT_SKIP_PERF=1` skips the assertion; `WT_PERF_BUDGET_MS` changes the budget (default: 10 for a
//! release build, 40 for a debug build).

mod common;

use common::World;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use wt::config::Env;
use wt::guard::{decide, Trace, Verdict};

fn payload(cwd: &Path, command: &str) -> String {
    // The shape and size of a real Claude Code PreToolUse payload.
    json!({"session_id": "0f0f0f0f-1111-2222-3333-444444444444",
        "transcript_path": "/home/user/.claude/projects/-home-user-src-example-repo/0f0f0f0f-1111-2222-3333-444444444444.jsonl",
        "cwd": cwd, "permission_mode": "default", "hook_event_name": "PreToolUse", "tool_name": "Bash",
        "tool_input": {"command": command, "description": "Run the test suite and show the last lines of output", "timeout": 120000},
        "tool_use_id": "toolu_01ABCDEFGHIJKLMNOPQRSTUV"})
    .to_string()
}

fn one_call(w: &World, payload: &str) -> (Duration, i32) {
    let mut cmd = Command::new(common::BIN);
    cmd.env_clear()
        .env("HOME", &w.home)
        .env("WT_CONFIG", &w.config_file)
        .env("WT_SANDBOX", &w.root)
        .env("WT_GUARD_DEADLINE_MS", "2000")
        .arg("guard")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let status = child.wait().unwrap();
    (started.elapsed(), status.code().unwrap_or(-1))
}

struct Stats {
    median: f64,
    p95: f64,
    min: f64,
}

fn stats(mut ms: Vec<f64>) -> Stats {
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Stats {
        median: ms[ms.len() / 2],
        p95: ms[(ms.len() * 95 / 100).min(ms.len() - 1)],
        min: ms[0],
    }
}

fn measure(w: &World, payload: &str, want_exit: i32, runs: usize) -> Stats {
    for _ in 0..5 {
        one_call(w, payload); // warm the file cache
    }
    let mut ms = Vec::with_capacity(runs);
    for _ in 0..runs {
        let (d, code) = one_call(w, payload);
        assert_eq!(code, want_exit);
        ms.push(d.as_secs_f64() * 1000.0);
    }
    stats(ms)
}

fn in_process(env: &Env, payload: &str, want_deny: bool, runs: usize) -> f64 {
    let started = Instant::now();
    for _ in 0..runs {
        let mut trace = Trace::default();
        let v = decide(payload.as_bytes(), env, &mut trace);
        assert_eq!(matches!(v, Verdict::Deny(_)), want_deny);
    }
    started.elapsed().as_secs_f64() * 1_000_000.0 / runs as f64
}

#[test]
fn guard_latency_per_call() {
    let w = World::new();
    let app = w.repo("example-repo");
    w.git(&app, &["branch", "feature/ACME-123"]);
    // a repository with some history in its refs, like a real one
    for i in 0..40 {
        w.git(&app, &["branch", &format!("feature/ACME-{}", 200 + i)]);
    }
    w.git(&app, &["pack-refs", "--all"]);
    let linked = w.wt(&["new", "example-repo", "feature/ACME-999"]).path();

    let fast = payload(&linked, "cargo test --all 2>&1 | tail -20");
    let slow_allow = payload(
        &linked,
        "cd crates && git checkout -b feature/ACME-124 && git status --short",
    );
    let slow_deny = payload(&app, "git fetch origin && git switch feature/ACME-123");

    let runs = 60;
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    // Three rounds, best median: other work on the machine only ever makes a round slower.
    let best = |p: &str, exit: i32| {
        (0..3)
            .map(|_| measure(&w, p, exit, runs))
            .min_by(|a, b| a.median.partial_cmp(&b.median).unwrap())
            .unwrap()
    };
    let f = best(&fast, 0);
    let a = best(&slow_allow, 0);
    let d = best(&slow_deny, 2);
    println!("wt guard latency, {profile} build, one process per call, {runs} calls x 3 rounds (best round):");
    println!(
        "  fast path (no git word in the command): median {:.2} ms, p95 {:.2} ms, min {:.2} ms",
        f.median, f.p95, f.min
    );
    println!(
        "  slow path, allow (checkout in a worktree): median {:.2} ms, p95 {:.2} ms, min {:.2} ms",
        a.median, a.p95, a.min
    );
    println!(
        "  slow path, deny (switch in a parent):      median {:.2} ms, p95 {:.2} ms, min {:.2} ms",
        d.median, d.p95, d.min
    );

    let mut m: BTreeMap<String, String> = BTreeMap::new();
    m.insert("HOME".into(), w.home.display().to_string());
    m.insert("WT_CONFIG".into(), w.config_file.display().to_string());
    m.insert("WT_SANDBOX".into(), w.root.display().to_string());
    let env = Env::Map(m);
    let n = 2000;
    let fi = in_process(&env, &fast, false, n);
    let ai = in_process(&env, &slow_allow, false, n);
    let di = in_process(&env, &slow_deny, true, n);
    println!("decision only, in process, {n} calls each:");
    println!("  fast path {fi:.1} us, slow path allow {ai:.1} us, slow path deny {di:.1} us");
    let started = Instant::now();
    for _ in 0..n {
        wt::config::Config::load(&env).unwrap();
    }
    let load = started.elapsed().as_secs_f64() * 1_000_000.0 / n as f64;
    println!(
        "  of the slow path, loading and checking the config (test interlock on): {load:.1} us"
    );

    if std::env::var("WT_SKIP_PERF")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        println!("WT_SKIP_PERF=1: budget not checked");
        return;
    }
    // The 10 ms budget is for the release build. An unoptimised, unstripped debug binary starts
    // more slowly, so a plain `cargo test` checks a looser bound.
    let default_budget = if cfg!(debug_assertions) { 40.0 } else { 10.0 };
    let budget: f64 = std::env::var("WT_PERF_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_budget);
    assert!(
        f.median < budget,
        "fast path median {:.2} ms is over the {budget} ms budget",
        f.median
    );
    assert!(
        a.median < budget,
        "slow path (allow) median {:.2} ms is over the {budget} ms budget",
        a.median
    );
    assert!(
        d.median < budget,
        "slow path (deny) median {:.2} ms is over the {budget} ms budget",
        d.median
    );
}

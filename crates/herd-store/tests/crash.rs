//! Crash safety of THIS crate, by killing it.
//!
//! A writer process (`herd-store-tool writer`) commits transactions through
//! the store and writes each command id to an ack file only after the
//! commit has returned. This test kills it with SIGKILL at a random moment,
//! opens the store on the files as the kill left them, and checks:
//!
//!   - the engine's integrity check and the store's own rules hold;
//!   - no acknowledged id is missing;
//!   - no half transaction is visible: every command is `done`, has exactly
//!     the events it says it has, and the item it changed is at the newest
//!     command;
//!   - the committed commands are a prefix with no hole.
//!
//! Small by default. Long when asked:
//!
//!   HERD_STORE_KILL_CYCLES=1000 cargo test --release --test crash -- --ignored --nocapture
//!   (or scripts/kill-test.sh 1000)
//!
//! `the_kill_test_can_fail` runs the same check against a writer that
//! acknowledges before it commits, and must catch it.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use herd_store::inject::ManualClock;
use herd_store::model::*;
use herd_store::{Error, OpenOptions, Store};

const TOOL: &str = env!("CARGO_BIN_EXE_herd-store-tool");
/// A new database after this many kills, so each check stays fast.
const KILLS_PER_DATABASE: usize = 25;

struct Rng(u64);

impl Rng {
    fn new() -> Rng {
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        Rng(t ^ 0x9E37_79B9_7F4A_7C15 ^ (u64::from(std::process::id()) << 32))
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// What one look at the files after a kill found.
#[derive(Debug, Default)]
struct Check {
    commands: usize,
    acked: usize,
    problems: Vec<String>,
}

fn acked_ids(ack: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(ack).unwrap_or_default();
    // A last line without its newline was cut by the kill: not an ack.
    let complete = match text.rfind('\n') {
        Some(i) => &text[..i],
        None => "",
    };
    complete.lines().map(str::to_string).collect()
}

fn check_after_kill(dir: &Path, ack: &Path) -> Check {
    let mut out = Check::default();
    // The writer of the next cycle starts on the same files; here the
    // store itself opens them first, as herdd would after a crash.
    let opened = Store::open(
        OpenOptions::new(db_path(dir), "7f3a9c21", "example")
            .clock(Arc::new(ManualClock::new(T0)))
            .migration_backup_dir(dir),
    );
    let store = match opened {
        Ok((store, _)) => store,
        Err(e) => {
            out.problems.push(format!("the store does not open: {e}"));
            return out;
        }
    };
    out.problems.extend(store.verify().wait().unwrap());

    let mut by_cause: HashMap<String, i64> = HashMap::new();
    let mut since = Since::Zero;
    loop {
        let page = store
            .events(EventQuery::since(since).limit(1000))
            .wait()
            .unwrap();
        for e in &page.events {
            if let Some(c) = &e.cause {
                *by_cause.entry(c.clone()).or_default() += 1;
            }
        }
        if !page.more {
            break;
        }
        since = Since::Cursor(page.next);
    }
    let (commands, item) = store
        .read(|v| Ok::<_, Error>((v.commands(&CommandFilter::default())?, v.item("kill/a")?)))
        .wait()
        .unwrap();
    let mut ids = HashSet::new();
    let mut newest = 0;
    for c in &commands {
        ids.insert(c.id.clone());
        let params = c.params.to_value();
        let n = params["n"].as_i64().unwrap_or(-1);
        let rev = params["rev"].as_i64().unwrap_or(-1);
        newest = newest.max(rev);
        if c.status != CommandStatus::Done {
            out.problems.push(format!("{} is {}", c.id, c.status));
        }
        let have = by_cause.get(&c.id).copied().unwrap_or(0);
        if have != n {
            out.problems.push(format!(
                "half a transaction: {} has {have} of its {n} events",
                c.id
            ));
        }
    }
    out.commands = commands.len();
    if newest != commands.len() as i64 {
        out.problems.push(format!(
            "a hole: {} commands, the newest is number {newest}",
            commands.len()
        ));
    }
    let item_rev = item
        .map(|i| i.extra.to_value()["rev"].as_i64().unwrap_or(0))
        .unwrap_or(0);
    if item_rev != newest {
        out.problems.push(format!(
            "the item is at {item_rev}, the commands at {newest}"
        ));
    }
    let acked = acked_ids(ack);
    out.acked = acked.len();
    for id in &acked {
        if !ids.contains(id) {
            out.problems
                .push(format!("acknowledged id {id} is missing"));
        }
    }
    store.close();
    out
}

#[derive(Debug, Default)]
struct Run {
    cycles: usize,
    failed_cycles: usize,
    first_problems: Vec<String>,
    /// Distinct acknowledged ids.
    acked: usize,
    /// Checks of an acknowledged id: each id is checked again after every
    /// later kill of its database.
    acked_checked: usize,
    kills_after_first_commit: usize,
    writer_exited_by_itself: usize,
    /// Where the kills landed: before the store was open, while opening it,
    /// inside a transaction's statements, between the statements and the
    /// return of the commit (the store's checks and COMMIT), after the
    /// commit while the ack was written.
    before_open: usize,
    opening: usize,
    in_statements: usize,
    in_commit: usize,
    in_ack: usize,
}

/// Runs kill cycles. With `stop_at_first_failure` it returns as soon as a
/// cycle fails (for the control).
fn kill_cycles(cycles: usize, early_ack: bool, stop_at_first_failure: bool) -> Run {
    let mut rng = Rng::new();
    let mut run = Run::default();
    let mut dir = tempfile::tempdir().unwrap();
    let mut in_this_database = 0;
    for cycle in 0..cycles {
        if cycle > 0 && cycle % KILLS_PER_DATABASE == 0 {
            run.acked += in_this_database;
            dir = tempfile::tempdir().unwrap();
        }
        let ack = dir.path().join("acks.txt");
        let phase = dir.path().join("phase");
        let _ = std::fs::remove_file(&phase);
        let before = acked_ids(&ack).len();
        let mut child = Command::new(TOOL)
            .arg("writer")
            .arg(format!("dir={}", dir.path().display()))
            .arg(format!("ack={}", ack.display()))
            .arg(format!("phase={}", phase.display()))
            .arg(format!("early_ack={}", u8::from(early_ack)))
            .arg("max_seconds=10")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the writer");
        // 0 to 120 ms: from "not yet in main" over "opening" to "writing".
        std::thread::sleep(Duration::from_micros(rng.below(120_000)));
        if let Ok(Some(_)) = child.try_wait() {
            run.writer_exited_by_itself += 1;
        }
        let _ = child.kill();
        let _ = child.wait();
        match std::fs::read(&phase).ok().and_then(|b| b.first().copied()) {
            Some(b'O') => run.opening += 1,
            Some(b'S') => run.in_statements += 1,
            Some(b'C') => run.in_commit += 1,
            Some(b'A') => run.in_ack += 1,
            _ => run.before_open += 1,
        }

        let check = check_after_kill(dir.path(), &ack);
        run.cycles += 1;
        run.acked_checked += check.acked;
        in_this_database = check.acked;
        if check.acked > before {
            run.kills_after_first_commit += 1;
        }
        if !check.problems.is_empty() {
            run.failed_cycles += 1;
            if run.first_problems.is_empty() {
                run.first_problems = check.problems;
            }
            if stop_at_first_failure {
                break;
            }
            // Start clean after a failure so one fault is counted once.
            run.acked += in_this_database;
            in_this_database = 0;
            dir = tempfile::tempdir().unwrap();
        }
    }
    run.acked += in_this_database;
    run
}

fn report(name: &str, run: &Run) {
    eprintln!(
        "{name}: {} kill cycles, {} failed, {} acknowledged ids ({} checks of one: each id is \
         checked again after every later kill of its database). Kill landed: before the store \
         was opened {}, while opening {}, inside a transaction's statements {}, between the \
         statements and the return of COMMIT {}, after the commit while writing the ack {}. \
         {} kills landed after the writer had committed in that cycle; {} writers had exited by \
         themselves",
        run.cycles,
        run.failed_cycles,
        run.acked,
        run.acked_checked,
        run.before_open,
        run.opening,
        run.in_statements,
        run.in_commit,
        run.in_ack,
        run.kills_after_first_commit,
        run.writer_exited_by_itself
    );
}

#[test]
fn acknowledged_commits_survive_sigkill() {
    let run = kill_cycles(40, false, false);
    report("kill test (default)", &run);
    assert_eq!(run.failed_cycles, 0, "{:?}", run.first_problems);
    assert_eq!(
        run.writer_exited_by_itself, 0,
        "the writer must be alive when it is killed"
    );
    assert!(
        run.in_statements + run.in_commit >= 5,
        "only {} of 40 kills landed inside a transaction: the test did not exercise the engine",
        run.in_statements + run.in_commit
    );
}

#[test]
#[ignore = "long: set HERD_STORE_KILL_CYCLES (default 1000) and run with --ignored"]
fn acknowledged_commits_survive_sigkill_long() {
    let cycles = std::env::var("HERD_STORE_KILL_CYCLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000);
    let run = kill_cycles(cycles, false, false);
    report("kill test (long)", &run);
    assert_eq!(run.failed_cycles, 0, "{:?}", run.first_problems);
    assert_eq!(run.writer_exited_by_itself, 0);
}

#[test]
fn the_kill_test_can_fail() {
    // The same supervisor and the same checks, against a writer that
    // acknowledges BEFORE its commit. Some kill lands between the two, and
    // the check must say so.
    let run = kill_cycles(400, true, true);
    report("kill test control (acknowledge before commit)", &run);
    assert_eq!(
        run.failed_cycles, 1,
        "a broken writer went unnoticed for {} cycles",
        run.cycles
    );
    assert!(
        run.first_problems
            .iter()
            .any(|p| p.starts_with("acknowledged id") && p.ends_with("is missing")),
        "{:?}",
        run.first_problems
    );
}

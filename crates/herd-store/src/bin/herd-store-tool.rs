//! Test and measurement helper for the herd-store crate. Not a product.
//!
//! It is the process the kill test kills, the second process of the lock
//! tests, and the program behind the numbers in README.md. It only ever
//! works in the directory it is given, and every loop has a time ceiling
//! and stops when the process that started it is gone.
//!
//! ```text
//! herd-store-tool writer dir=<dir> ack=<file> [phase=<file>] [early_ack=1] [max_seconds=10]
//! herd-store-tool try-open dir=<dir>
//! herd-store-tool hold dir=<dir>            (prints "ready", closes on stdin EOF)
//! herd-store-tool fcntl-probe file=<path>   (prints "free" or "locked")
//! herd-store-tool bench dir=<dir> [what=latency,append,read,backup] [n=2000] [mb=100]
//! ```

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use herd_store::model::*;
use herd_store::{Durability, Error, OpenOptions, Store};
use serde_json::json;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const MACHINE: &str = "7f3a9c21";

fn args() -> (String, HashMap<String, String>) {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let map = it
        .filter_map(|a| {
            a.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    (cmd, map)
}

fn need<'a>(a: &'a HashMap<String, String>, key: &str) -> Res<&'a str> {
    a.get(key)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {key}=").into())
}

fn open(dir: &Path, durability: Durability) -> Result<Store, Error> {
    let options = OpenOptions::new(dir.join("herd.db"), MACHINE, "example")
        .durability(durability)
        .migration_backup_dir(dir);
    Store::open(options).map(|(s, _)| s)
}

/// Stops a loop when its time is up or the starting process is gone.
struct Limit {
    until: Instant,
    parent: u32,
}

impl Limit {
    fn new(seconds: u64) -> Limit {
        Limit {
            until: Instant::now() + Duration::from_secs(seconds),
            parent: std::os::unix::process::parent_id(),
        }
    }

    fn over(&self) -> bool {
        Instant::now() >= self.until || std::os::unix::process::parent_id() != self.parent
    }
}

/// A small deterministic generator (the kill test needs variety, not
/// quality).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn ensure_item(store: &Store) -> Result<(), Error> {
    store
        .write(Origin::herdd(), |tx| {
            if tx.plan("kill")?.is_none() {
                tx.create_plan(
                    NewPlan::new("kill", "Kill test"),
                    EventDraft::new(EventKind::PlanRegistered),
                )?;
            }
            if tx.item("kill/a")?.is_none() {
                tx.create_item(NewItem::new("kill", "a", DoneRule::Manual))?;
            }
            Ok(())
        })
        .wait()
}

/// Where the writer is, as one byte at the start of a file, so that the
/// supervisor can tell where its kill landed:
/// `O` opening the store, `S` inside the statements of a transaction,
/// `C` statements done (the store's checks and COMMIT follow), `A` commit
/// returned (writing the ack).
#[derive(Clone)]
struct Phase(Option<std::sync::Arc<std::fs::File>>);

impl Phase {
    fn open(path: Option<&String>) -> Res<Phase> {
        Ok(Phase(match path {
            Some(p) => Some(std::sync::Arc::new(
                std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(p)?,
            )),
            None => None,
        }))
    }

    fn mark(&self, phase: u8) {
        if let Some(f) = &self.0 {
            use std::os::unix::fs::FileExt;
            let _ = f.write_at(&[phase], 0);
        }
    }
}

/// The writer of the kill test. Each transaction stores one command with
/// `params.n`, changes the item and appends exactly `n` events that name
/// the command. The command id goes to the ack file only after the commit
/// has returned (or, with `early_ack=1`, before: the broken writer the
/// test must catch).
fn cmd_writer(a: &HashMap<String, String>) -> Res<()> {
    let dir = PathBuf::from(need(a, "dir")?);
    let ack_path = PathBuf::from(need(a, "ack")?);
    let phase = Phase::open(a.get("phase"))?;
    phase.mark(b'O');
    let early = a.get("early_ack").is_some_and(|v| v == "1");
    let limit = Limit::new(
        a.get("max_seconds")
            .and_then(|s| s.parse().ok())
            .unwrap_or(10),
    );
    let store = open(&dir, Durability::Fsync)?;
    ensure_item(&store)?;
    let base = store.stats().wait()?.counts.commands;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (base as u64 + 1) ^ u64::from(std::process::id()));
    let mut i = base;
    while !limit.over() {
        i += 1;
        let id = format!("c_kill_{i:08}");
        let n = 1 + (rng.next() % 4) as i64;
        let pad = if rng.next() % 100 < 3 {
            "x".repeat(3000 + (rng.next() % 9000) as usize)
        } else {
            String::new()
        };
        let early_ack = early.then(|| ack_path.clone());
        let tx_id = id.clone();
        let tx_phase = phase.clone();
        store
            .write(Origin::local(Channel::Socket), move |tx| {
                tx_phase.mark(b'S');
                let cmd = NewCommand::new(tx_id.clone(), CommandKind::ItemSet, Decided::Done)
                    .params(json!({ "n": n, "rev": i }))
                    .subject(Subject::plan("kill").with_item("kill/a"));
                if !tx.submit_command(cmd)?.is_new() {
                    return Ok(());
                }
                let mut patch = ItemPatch::default();
                patch.extra.insert("rev".into(), json!(i));
                tx.set_item("kill/a", patch)?;
                for _ in 1..n {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .subject(Subject::plan("kill").with_item("kill/a"))
                            .field("kind", "kill-test")
                            .field("text", pad.as_str()),
                    )?;
                }
                if let Some(path) = early_ack {
                    // Wrong on purpose: acknowledged before the commit.
                    append_ack(&path, &tx_id).map_err(|e| Error::Io {
                        what: "ack".into(),
                        message: e.to_string(),
                    })?;
                }
                tx_phase.mark(b'C');
                Ok::<(), Error>(())
            })
            .wait()?;
        phase.mark(b'A');
        if !early {
            append_ack(&ack_path, &id)?;
        }
    }
    store.close();
    Ok(())
}

/// One `write` per ack and no sync: the test kills the process, not the
/// machine, and what a finished `write` handed to the kernel survives a
/// kill. (A sync here would take forty times longer than the transaction
/// and nearly every kill would land in it, testing nothing.)
fn append_ack(path: &Path, id: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(format!("{id}\n").as_bytes())
}

fn cmd_try_open(a: &HashMap<String, String>) -> Res<i32> {
    let dir = PathBuf::from(need(a, "dir")?);
    match open(&dir, Durability::Fsync) {
        Ok(store) => {
            println!("opened");
            store.close();
            Ok(0)
        }
        Err(Error::AlreadyOpen { pid, .. }) => {
            println!(
                "already-open pid={}",
                pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into())
            );
            Ok(3)
        }
        Err(e) => Err(e.into()),
    }
}

fn cmd_hold(a: &HashMap<String, String>) -> Res<()> {
    let dir = PathBuf::from(need(a, "dir")?);
    let limit = Limit::new(60);
    let store = open(&dir, Durability::Fsync)?;
    ensure_item(&store)?;
    println!("ready");
    std::io::stdout().flush()?;
    // Wait for the starter to close our stdin (or to die).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16];
        while matches!(std::io::stdin().read(&mut buf), Ok(n) if n > 0) {}
        let _ = tx.send(());
    });
    while !limit.over() {
        if rx.recv_timeout(Duration::from_millis(50)).is_ok() {
            break;
        }
    }
    store.close();
    Ok(())
}

/// Tries to take a POSIX record lock on the whole file, as a second
/// process would.
fn cmd_fcntl_probe(a: &HashMap<String, String>) -> Res<()> {
    let path = need(a, "file")?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    // SAFETY: a zeroed flock is a valid value; the fields set below are the
    // ones fcntl reads.
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_WRLCK as _;
    fl.l_whence = libc::SEEK_SET as _;
    // SAFETY: the descriptor is open and `fl` outlives the call.
    let rc = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLK, &fl) };
    println!("{}", if rc == 0 { "free" } else { "locked" });
    Ok(())
}

// ------------------------------------------------------------------ bench

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i]
}

fn small_tx(store: &Store, i: u64, prefix: &str) -> Result<(), Error> {
    let id = format!("c_{prefix}_{i:010}");
    store
        .write(Origin::local(Channel::Socket), move |tx| {
            let cmd = NewCommand::new(id, CommandKind::ItemSet, Decided::Done)
                .params(json!({ "set": { "rev": i } }))
                .subject(Subject::plan("kill").with_item("kill/a"));
            if tx.submit_command(cmd)?.is_new() {
                let mut patch = ItemPatch::default();
                patch.extra.insert("rev".into(), json!(i));
                tx.set_item("kill/a", patch)?;
            }
            Ok(())
        })
        .wait()
}

fn bench_latency(dir: &Path, n: u64, durability: Durability, label: &str) -> Res<()> {
    let sub = dir.join(format!("latency-{label}"));
    std::fs::create_dir_all(&sub)?;
    let store = open(&sub, durability)?;
    ensure_item(&store)?;
    for i in 0..200 {
        small_tx(&store, i, "warm")?;
    }
    let mut times = Vec::with_capacity(n as usize);
    let started = Instant::now();
    for i in 0..n {
        let t = Instant::now();
        small_tx(&store, i, "lat")?;
        times.push(t.elapsed().as_micros());
    }
    let total = started.elapsed();
    times.sort_unstable();
    println!(
        "latency {label}: n={n} p50={}us p90={}us p99={}us max={}us ({:.0} tx/s)",
        percentile(&times, 0.5),
        percentile(&times, 0.9),
        percentile(&times, 0.99),
        times.last().copied().unwrap_or(0),
        n as f64 / total.as_secs_f64()
    );
    store.close();
    Ok(())
}

fn append_batch(store: &Store, count: u64, payload: usize) -> Result<(), Error> {
    store
        .write(Origin::herdd(), move |tx| {
            let text = "p".repeat(payload);
            for _ in 0..count {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(Subject::plan("kill"))
                        .field("kind", "bench")
                        .field("text", text.as_str()),
                )?;
            }
            Ok(())
        })
        .wait()
}

fn bench_append(dir: &Path, n: u64) -> Res<()> {
    let sub = dir.join("append");
    std::fs::create_dir_all(&sub)?;
    let store = open(&sub, Durability::Fsync)?;
    ensure_item(&store)?;
    let t = Instant::now();
    for _ in 0..n {
        append_batch(&store, 1, 60)?;
    }
    let single = n as f64 / t.elapsed().as_secs_f64();
    let batches = (n / 100).max(10);
    let t = Instant::now();
    for _ in 0..batches {
        append_batch(&store, 100, 60)?;
    }
    let batched = (batches * 100) as f64 / t.elapsed().as_secs_f64();
    // Many callers at once, one event per transaction each: what the queue
    // in front of the writer thread costs.
    let t = Instant::now();
    let pending: Vec<_> = (0..n)
        .map(|_| {
            store.write(Origin::herdd(), |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "bench")
                        .field("text", "p".repeat(60)),
                )?;
                Ok::<(), Error>(())
            })
        })
        .collect();
    for p in pending {
        p.wait()?;
    }
    let queued = n as f64 / t.elapsed().as_secs_f64();
    println!(
        "append: one event per durable transaction {single:.0} events/s; queued without waiting \
         {queued:.0} events/s; 100 events per transaction {batched:.0} events/s"
    );
    store.close();
    Ok(())
}

fn bench_read(dir: &Path) -> Res<()> {
    let sub = dir.join("read");
    std::fs::create_dir_all(&sub)?;
    let store = open(&sub, Durability::Fsync)?;
    ensure_item(&store)?;
    for _ in 0..40 {
        append_batch(&store, 500, 200)?;
    }
    let head = store.head();
    let mut times = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        let mut at = Since::Cursor(Cursor::new(head.epoch.clone(), head.seq - 10_000));
        let mut got = 0;
        loop {
            let page = store.events(EventQuery::since(at).limit(1000)).wait()?;
            got += page.events.len();
            if !page.more {
                break;
            }
            at = Since::Cursor(page.next);
        }
        assert_eq!(got, 10_000);
        times.push(t.elapsed().as_micros());
    }
    times.sort_unstable();
    let t = Instant::now();
    let filter = EventFilter {
        kinds: vec!["item.*".into()],
        ..EventFilter::default()
    };
    let page = store
        .events(EventQuery::since(Since::Zero).limit(1000).filter(filter))
        .wait()?;
    let filtered = t.elapsed().as_micros();
    println!(
        "read: 10,000 events by cursor in pages of 1,000: p50={}us max={}us; one filtered read \
         that scans {} rows and keeps {}: {}us",
        percentile(&times, 0.5),
        times.last().copied().unwrap_or(0),
        page.next.seq,
        page.events.len(),
        filtered
    );
    store.close();
    Ok(())
}

fn bench_backup(dir: &Path, mb: i64) -> Res<()> {
    let sub = dir.join("backup");
    std::fs::create_dir_all(&sub)?;
    let store = open(&sub, Durability::Fsync)?;
    ensure_item(&store)?;
    let limit = Limit::new(600);
    let t = Instant::now();
    while store.stats().wait()?.size_bytes < mb * 1024 * 1024 && !limit.over() {
        for _ in 0..10 {
            append_batch(&store, 500, 1000)?;
        }
    }
    let stats = store.stats().wait()?;
    println!(
        "backup: filled to {:.1} MB ({} events) in {:.1}s",
        stats.size_bytes as f64 / 1048576.0,
        stats.counts.events,
        t.elapsed().as_secs_f64()
    );
    for (label, pace) in [
        ("50 tx/s", Some(Duration::from_millis(20))),
        ("unpaced", None),
    ] {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w_store = store.clone();
        let w_stop = stop.clone();
        let writer = std::thread::spawn(move || -> Result<Vec<u128>, Error> {
            let mut times = Vec::new();
            let mut i = 0u64;
            let limit = Limit::new(120);
            while !w_stop.load(std::sync::atomic::Ordering::SeqCst) && !limit.over() {
                let t = Instant::now();
                small_tx(&w_store, i, &format!("bk{}", std::process::id()))?;
                times.push(t.elapsed().as_micros());
                i += 1;
                if let Some(p) = pace {
                    std::thread::sleep(p.saturating_sub(t.elapsed()));
                }
            }
            Ok(times)
        });
        std::thread::sleep(Duration::from_millis(200));
        let mut copies = Vec::new();
        for k in 0..5 {
            let dest = sub.join(format!("copy-{}-{k}.db", label.replace([' ', '/'], "")));
            let before = store.head().seq;
            let t = Instant::now();
            let report = store.backup(&dest).wait()?;
            let total = t.elapsed().as_millis();
            let during = store.head().seq - before;
            copies.push((
                total,
                report.copy_ms,
                report.verify_ms,
                during,
                report.bytes,
            ));
            std::fs::remove_file(&dest)?;
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut times = writer.join().map_err(|_| "writer panicked")??;
        times.sort_unstable();
        let mid = copies.len() / 2;
        copies.sort_unstable();
        let (total, copy, verify, _, bytes) = copies[mid];
        let during: Vec<i64> = copies.iter().map(|c| c.3).collect();
        println!(
            "backup under write load ({label}): {:.1} MB copy, median total {total} ms (copy \
             {copy} ms, verify {verify} ms); events committed during each backup: {during:?}; \
             writer commit latency meanwhile p50={}us p99={}us max={}us over {} commits",
            bytes as f64 / 1048576.0,
            percentile(&times, 0.5),
            percentile(&times, 0.99),
            times.last().copied().unwrap_or(0),
            times.len()
        );
    }
    store.close();
    Ok(())
}

fn cmd_bench(a: &HashMap<String, String>) -> Res<()> {
    let dir = PathBuf::from(need(a, "dir")?);
    if !dir.is_dir() {
        return Err("dir= must be an existing (temporary) directory".into());
    }
    let what = a
        .get("what")
        .cloned()
        .unwrap_or_else(|| "latency,append,read,backup".into());
    let n: u64 = a.get("n").and_then(|s| s.parse().ok()).unwrap_or(2000);
    let mb: i64 = a.get("mb").and_then(|s| s.parse().ok()).unwrap_or(100);
    for w in what.split(',') {
        match w {
            "latency" => {
                bench_latency(&dir, n, Durability::Fsync, "fsync")?;
                bench_latency(&dir, n.min(500), Durability::FullFlush, "fullflush")?;
            }
            "append" => bench_append(&dir, n)?,
            "read" => bench_read(&dir)?,
            "backup" => bench_backup(&dir, mb)?,
            other => return Err(format!("unknown bench {other:?}").into()),
        }
    }
    Ok(())
}

fn main() {
    let (cmd, a) = args();
    let out: Res<i32> = match cmd.as_str() {
        "writer" => cmd_writer(&a).map(|()| 0),
        "try-open" => cmd_try_open(&a),
        "hold" => cmd_hold(&a).map(|()| 0),
        "fcntl-probe" => cmd_fcntl_probe(&a).map(|()| 0),
        "bench" => cmd_bench(&a).map(|()| 0),
        _ => {
            eprintln!(
                "usage: herd-store-tool <writer|try-open|hold|fcntl-probe|bench> key=value ..."
            );
            Ok(2)
        }
    };
    match out {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("herd-store-tool {cmd}: {e}");
            std::process::exit(1);
        }
    }
}

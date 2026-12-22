//! Backups: made by the engine while the store keeps writing, verified
//! after the copy (opens, integrity ok, ONE transactional snapshot: every
//! command has its events) and written atomically.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::Command as Process;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_store::model::*;
use herd_store::{check_export, verify_backup, Error, Intent, IntentCheck, Store};
use serde_json::json;

/// One transaction of the load: a command with `params.n`, the item
/// changed, and exactly n events that name the command.
fn load_tx(store: &Store, i: i64) {
    let n = 1 + i % 4;
    store
        .write(Origin::local(Channel::Socket), move |tx| {
            let cmd = NewCommand::new(
                format!("c_load_{i:08}"),
                CommandKind::ItemSet,
                Decided::Done,
            )
            .params(json!({"n": n, "rev": i}));
            if tx.submit_command(cmd)?.is_new() {
                let mut patch = ItemPatch::default();
                patch.extra.insert("rev".into(), json!(i));
                tx.set_item("demo/a", patch)?;
                for _ in 1..n {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised).field("text", "x".repeat(200)),
                    )?;
                }
            }
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
}

/// Reads a copy with a plain connection and applies the load's own rule:
/// every command has exactly its n events, and the item is at the newest
/// command. Returns the number of commands.
fn check_copy(path: &Path) -> Result<i64, String> {
    let c = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    let ok: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if ok != "ok" {
        return Err(format!("integrity_check: {ok}"));
    }
    let mut by_cause: HashMap<String, i64> = HashMap::new();
    let mut st = c
        .prepare("SELECT cause, count(*) FROM events WHERE cause IS NOT NULL GROUP BY cause")
        .unwrap();
    for row in st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
    {
        let (cause, n) = row.unwrap();
        by_cause.insert(cause, n);
    }
    let mut st = c
        .prepare("SELECT id, json_extract(params, '$.n'), json_extract(params, '$.rev'), status FROM commands WHERE id LIKE 'c_load_%' ORDER BY id")
        .unwrap();
    let mut count = 0;
    let mut last_rev = 0;
    for row in st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .unwrap()
    {
        let (id, n, rev, status) = row.unwrap();
        count += 1;
        if status != "done" {
            return Err(format!("{id} is {status}"));
        }
        let have = by_cause.get(&id).copied().unwrap_or(0);
        if have != n {
            return Err(format!("{id} has {have} of its {n} events"));
        }
        if rev != last_rev + 1 {
            return Err(format!("{id}: command {} is missing", last_rev + 1));
        }
        last_rev = rev;
    }
    let item_rev: i64 = c
        .query_row(
            "SELECT coalesce(json_extract(extra, '$.rev'), 0) FROM items WHERE id = 'demo/a'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if item_rev != last_rev {
        return Err(format!(
            "the item is at {item_rev}, the commands at {last_rev}"
        ));
    }
    Ok(count)
}

#[test]
fn a_backup_under_write_load_is_one_snapshot() {
    let f = fixture();
    f.seed();
    for i in 1..=300 {
        load_tx(&f.store, i);
    }
    let committed = Arc::new(AtomicI64::new(300));
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (store, committed, stop) = (f.store.clone(), committed.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut i = 300;
            while !stop.load(Ordering::SeqCst) && i < 200_000 {
                i += 1;
                load_tx(&store, i);
                committed.store(i, Ordering::SeqCst);
            }
        })
    };
    let rounds = 25;
    let mut grew_during = 0;
    for k in 0..rounds {
        std::thread::sleep(Duration::from_millis(5 + (k % 5) * 7));
        let dest = f.dir.path().join(format!("copy-{k}.db"));
        let lo = committed.load(Ordering::SeqCst);
        let report = f
            .store
            .backup(&dest)
            .wait()
            .unwrap_or_else(|e| panic!("backup {k}: {e}"));
        let hi = committed.load(Ordering::SeqCst) + 1; // one may be in flight
        if hi - 1 > lo {
            grew_during += 1;
        }
        // The store's own verdict …
        assert_eq!(report.path, dest);
        assert!(report.bytes > 0);
        // … and an independent reading of the copy with the load's own rule.
        let commands =
            check_copy(&dest).unwrap_or_else(|e| panic!("copy {k} is not one snapshot: {e}"));
        assert!(
            (lo..=hi).contains(&commands),
            "copy {k} holds {commands} commands; {lo} were committed before it started, {hi} when it ended"
        );
        assert_eq!(report.counts.commands, commands);
        verify_backup(&dest).unwrap();
        // One self-contained file: nothing beside it.
        assert!(!f.dir.path().join(format!("copy-{k}.db-wal")).exists());
        assert!(!f.dir.path().join(format!("copy-{k}.db-shm")).exists());
        assert!(!f.dir.path().join(format!("copy-{k}.db-journal")).exists());
    }
    stop.store(true, Ordering::SeqCst);
    writer.join().unwrap();
    assert!(
        grew_during >= rounds / 2,
        "the writer committed during only {grew_during} of {rounds} backups: no real load"
    );
    // The live database is sound after all of it, and no temp file is left.
    assert!(f.store.verify().wait().unwrap().is_empty());
    let left: Vec<String> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A sound backup with a little of everything in it.
fn sample_backup(f: &Fixture, name: &str) -> std::path::PathBuf {
    f.seed();
    for i in 1..=20 {
        load_tx(&f.store, i);
    }
    f.store
        .write(Origin::herdd(), |tx| {
            let _ = tx.submit_command(act("c_act_00001", Decided::Suggested, T0))?;
            tx.open_incident(
                IncidentKind::PrConflict,
                "pr:example-org/app#1",
                "h",
                Subject::none(),
                IncidentSource::Herd,
            )?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let dest = f.dir.path().join(name);
    f.store.backup(&dest).wait().unwrap();
    dest
}

fn tampered(src: &Path, name: &str, sql: &str) -> std::path::PathBuf {
    let dest = src.with_file_name(name);
    std::fs::copy(src, &dest).unwrap();
    let c = rusqlite::Connection::open(&dest).unwrap();
    c.execute_batch(sql).unwrap();
    dest
}

fn problems(path: &Path) -> Vec<String> {
    match verify_backup(path) {
        Err(Error::Verify(p)) => p,
        other => panic!("expected the verification to fail, got {other:?}"),
    }
}

#[test]
fn verification_catches_a_copy_that_is_not_one_snapshot() {
    let f = fixture();
    let good = sample_backup(&f, "good.db");
    verify_backup(&good).unwrap();
    check_copy(&good).unwrap();

    // What Turso's torn copies looked like in a live run: the commands table
    // is newer than the events table.
    let p = problems(&tampered(
        &good,
        "t1.db",
        "DELETE FROM events WHERE cause = 'c_load_00000020';",
    ));
    assert!(
        p.iter()
            .any(|l| l == "command c_load_00000020 has no event"),
        "{p:?}"
    );
    // The other direction: events of a command that is not in the copy.
    let p = problems(&tampered(
        &good,
        "t2.db",
        "DELETE FROM commands WHERE id = 'c_act_00001';",
    ));
    assert!(
        p.iter()
            .any(|l| l.contains("belongs to command \"c_act_00001\"")),
        "{p:?}"
    );
    // A hole in old data (one event missing in the middle).
    let p = problems(&tampered(
        &good,
        "t3.db",
        "DELETE FROM events WHERE seq = 7;",
    ));
    assert!(p.iter().any(|l| l.starts_with("events: ")), "{p:?}");
    // A row that names an event the copy does not have.
    let p = problems(&tampered(
        &good,
        "t4.db",
        "DELETE FROM events WHERE seq = (SELECT max(seq) FROM events);",
    ));
    assert!(
        p.iter()
            .any(|l| l.contains("incidents.opened_seq points past the newest event")),
        "{p:?}"
    );
    let p = problems(&tampered(
        &good,
        "t5.db",
        "UPDATE policy_state SET cause_seq = 99999;",
    ));
    assert!(
        p.iter().any(|l| l.contains("policy_state.cause_seq")),
        "{p:?}"
    );
    // A child row without its parent.
    let p = problems(&tampered(
        &good,
        "t6.db",
        "PRAGMA foreign_keys = OFF; DELETE FROM plans WHERE id = 'demo';",
    ));
    assert!(p.iter().any(|l| l.contains("foreign_key_check")), "{p:?}");
    // Not a database of this build.
    let p = problems(&tampered(&good, "t7.db", "PRAGMA user_version = 99;"));
    assert!(p.iter().any(|l| l.contains("schema version 99")), "{p:?}");

    // Damaged pages: the engine's own check (or the open) fails.
    let broken = good.with_file_name("t8.db");
    let mut bytes = std::fs::read(&good).unwrap();
    let len = bytes.len();
    for b in &mut bytes[len / 2..len / 2 + 8192] {
        *b = 0x5a;
    }
    std::fs::write(&broken, bytes).unwrap();
    assert!(verify_backup(&broken).is_err());
    // Not a file.
    assert_eq!(
        verify_backup(&f.dir.path().join("missing.db"))
            .unwrap_err()
            .wire_code(),
        "not_found"
    );
}

#[test]
fn a_backup_never_replaces_a_file_and_never_targets_the_database() {
    let f = fixture();
    f.seed();
    let dest = f.dir.path().join("backup.db");
    std::fs::write(&dest, b"already here").unwrap();
    let err = f.store.backup(&dest).wait().unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "state",
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"already here");

    for name in ["herd.db", "herd.db-wal", "herd.db-shm", "herd.db.lock"] {
        let err = f.store.backup(f.dir.path().join(name)).wait().unwrap_err();
        assert!(
            matches!(
                err,
                Error::Invalid {
                    what: "backup destination",
                    ..
                }
            ),
            "{name}: {err}"
        );
    }
    // A directory that does not exist: an error, not a half-made file.
    assert!(f
        .store
        .backup(f.dir.path().join("nope").join("b.db"))
        .wait()
        .is_err());
    let mut names: Vec<String> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "backup.db",
            "herd.db",
            "herd.db-shm",
            "herd.db-wal",
            "herd.db.lock"
        ]
    );
    // The store is unharmed.
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn a_backup_is_a_plain_file_that_sqlite3_opens_read_only() {
    let f = fixture();
    let dest = sample_backup(&f, "plain.db");
    let c =
        rusqlite::Connection::open_with_flags(&dest, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    drop(c);
    let sqlite3 = Path::new("/usr/bin/sqlite3");
    if !sqlite3.exists() {
        eprintln!("SKIPPED the sqlite3 half: no /usr/bin/sqlite3 on this machine");
        return;
    }
    let out = Process::new(sqlite3)
        .arg("-readonly")
        .arg(&dest)
        .arg("pragma integrity_check; select count(*) from commands;")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok\n21");
}

#[test]
fn a_backup_keeps_a_running_command_running_and_restore_makes_it_unknown() {
    // A backup taken while a command runs holds it `running`. When that
    // backup is restored, nobody can know how the command ended.
    let mut f = fixture();
    let _ = f
        .store
        .write(Origin::owner(), |tx| {
            tx.submit_command(act("c_midrun_01", Decided::Approved, T0))
        })
        .wait()
        .unwrap();
    let run = match f
        .store
        .record_intent("c_midrun_01", |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap()
    {
        Intent::Started(r) => r,
        Intent::NotStarted(c) => panic!("{c:?}"),
    };
    let dest = f.dir.path().join("midrun.db");
    f.store.backup(&dest).wait().unwrap();
    f.store
        .finish(run, Outcome::Done { result: None })
        .wait()
        .unwrap();
    f.store.clone().close();
    herd_store::restore(&dest, &db_path(f.dir.path()), &restore_options(7)).unwrap();
    let (store, report) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    f.store = store;
    assert_eq!(report.became_unknown.len(), 1);
    assert_eq!(report.became_unknown[0].id, "c_midrun_01");
    assert_eq!(report.became_unknown[0].status, CommandStatus::Unknown);
}

#[test]
fn only_the_engine_opens_files_in_this_crate() {
    // A tripwire for the rule "nothing outside the engine may open the
    // database file, its -wal or its -shm". Every place the library opens,
    // reads, copies or writes a file by path is listed here with what it
    // may touch. A new one makes this test fail until someone has looked.
    let allowed: &[(&str, &str, &str)] = &[
        (
            "lock.rs",
            "let dir = OpenOptions::new()",
            "the directory of the database, to lock it (close-on-fork on macOS)",
        ),
        (
            "lock.rs",
            ".open(&dir_path)",
            "the directory of the database, to lock it",
        ),
        (
            "lock.rs",
            "let mut note = OpenOptions::new()",
            "the file that names the lock's holder",
        ),
        (
            "lock.rs",
            ".open(&note_path)",
            "the file that names the lock's holder",
        ),
        (
            "lock.rs",
            "File::open(note_path)",
            "the file that names the lock's holder, to read the pid",
        ),
        (
            "backup.rs",
            "std::fs::read_dir(dir)",
            "a directory, listed to sweep stale temporary files; no file is opened",
        ),
        (
            "backup.rs",
            "if let Ok(d) = File::open(dir)",
            "a directory, to sync it",
        ),
        (
            "backup.rs",
            "File::open(tmp)",
            "a finished temporary copy, to sync it",
        ),
        (
            "backup.rs",
            "File::create(tmp)",
            "the temporary file of an export",
        ),
        (
            "backup.rs",
            "File::open(path).map_err",
            "a file of exported events, after refuse_live_file(path)",
        ),
    ];
    let needles = [
        "File::open",
        "File::create",
        ".open(",
        "fs::read",
        "fs::write",
        "fs::copy",
        "OpenOptions::new",
    ];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue; // src/bin is the test tool, not the library
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "engine.rs" {
            continue; // the engine is the one place that may
        }
        let text = std::fs::read_to_string(&path).unwrap();
        // The engine is named in one file only; the contract check is a
        // test and compares against the engine directly.
        if name != "contract_check.rs" {
            let code = text.split("#[cfg(test)]").next().unwrap();
            assert!(
                !code.contains("rusqlite") && !code.contains("libsqlite"),
                "{name} names the engine; only engine.rs may"
            );
        }
        if name == "contract_check.rs" {
            continue;
        }
        // Unit tests at the end of a file work on temporary files of their own.
        let code = text.split("#[cfg(test)]").next().unwrap();
        for line in code.lines() {
            let t = line.trim();
            if t.starts_with("//") {
                continue;
            }
            if needles.iter().any(|n| t.contains(n)) {
                found.push((name.clone(), t.to_string()));
            }
        }
    }
    assert!(!found.is_empty(), "the scan found nothing: it is broken");
    for (file, line) in &found {
        let ok = allowed
            .iter()
            .any(|(f, snippet, _)| f == file && line.contains(snippet));
        assert!(
            ok,
            "{file} opens a file in a way this test does not know: {line}\nall: {found:#?}"
        );
    }
    // The one place that opens a path it was handed asks first whether the
    // path belongs to a live database. (That every function refuses such a
    // path is shown by behaviour in
    // `no_function_takes_a_file_of_the_live_database`: a scan of source
    // text cannot see which path is opened.)
    let backup = std::fs::read_to_string(src.join("backup.rs")).unwrap();
    let guard = backup
        .find("refuse_live_file(path, \"export file\")?;")
        .expect("read_export no longer asks refuse_live_file");
    let open = backup
        .find("File::open(path).map_err")
        .expect("read_export no longer opens the file");
    assert!(
        guard < open && open - guard < 200,
        "the guard must come right before the open"
    );
    // And every entry of the list is still there (no stale permission).
    for (f, snippet, what) in allowed {
        assert!(
            found
                .iter()
                .any(|(file, line)| file == f && line.contains(snippet)),
            "the list allows {f}: {snippet} ({what}) but the code no longer has it"
        );
    }
}

const TOOL: &str = env!("CARGO_BIN_EXE_herd-store-tool");

/// Asks, from a second process, whether a POSIX write lock on the whole
/// file could be taken: "locked" while the engine holds its lock on it.
fn fcntl_probe(path: &Path) -> String {
    let out = Process::new(TOOL)
        .args(["fcntl-probe", &format!("file={}", path.display())])
        .output()
        .expect("run the tool");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn invalid(r: Result<impl std::fmt::Debug, Error>, what: &str, name: &str) {
    match r {
        Err(Error::Invalid { what: w, .. }) if w == what => {}
        other => panic!("{name}: expected invalid {what}, got {other:?}"),
    }
}

#[test]
fn no_function_takes_a_file_of_the_live_database() {
    // Opening and closing the database file, its -wal or its -shm outside
    // the engine drops the engine's locks for the whole process.
    // Every function that is handed a path refuses the
    // files of a database this process holds open, under any name.
    let f = fixture();
    f.seed();
    for i in 1..=5 {
        load_tx(&f.store, i);
    }
    let dir = f.dir.path();
    let db = db_path(dir);
    // The engine's lock on the database file, as another process sees it.
    assert_eq!(fcntl_probe(&db), "locked");

    // Another name for the database file, in another directory.
    let elsewhere = tempfile::tempdir().unwrap();
    let alias = elsewhere.path().join("export.jsonl");
    std::os::unix::fs::symlink(&db, &alias).unwrap();
    let mut paths: Vec<std::path::PathBuf> = [
        "herd.db",
        "herd.db-wal",
        "herd.db-shm",
        "herd.db-journal",
        "herd.db.lock",
    ]
    .iter()
    .map(|n| dir.join(n))
    .collect();
    paths.push(alias);

    let head = f.store.head();
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        invalid(check_export(path), "export file", &name);
        invalid(
            f.store.check_import(path.clone()).wait(),
            "export file",
            &name,
        );
        invalid(
            f.store.export_events(path.clone(), Since::Zero).wait(),
            "export destination",
            &name,
        );
        invalid(verify_backup(path), "backup", &name);
        invalid(
            f.store.backup(path.clone()).wait(),
            "backup destination",
            &name,
        );
        // After each round: the lock is still held, and the store still
        // reads, writes and backs up.
        assert_eq!(fcntl_probe(&db), "locked", "after {name}");
        load_tx(
            &f.store,
            100 + paths.iter().position(|p| p == path).unwrap() as i64,
        );
        assert!(f.store.verify().wait().unwrap().is_empty(), "after {name}");
    }
    // Six transactions of the load went through meanwhile, whole.
    let written: i64 = (100..106).map(|i| 1 + i % 4).sum();
    assert_eq!(f.store.head().seq, head.seq + written);
    // No export landed where the engine expects its rollback journal.
    assert!(!dir.join("herd.db-journal").exists());
    f.store.backup(dir.join("fine.db")).wait().unwrap();
    // The same store, once closed, is an ordinary file again.
    f.store.clone().close();
    assert!(check_export(&db).is_err(), "a database is not an export");
    assert!(!matches!(
        check_export(&db),
        Err(Error::Invalid {
            what: "export file",
            ..
        })
    ));
    verify_backup(&db).unwrap();
}

#[test]
fn the_probe_can_tell_when_the_lock_is_lost() {
    // The control for the test above: one open-and-close of the database
    // file outside the engine, which is what the functions above would
    // have done, and the lock is gone.
    let f = fixture();
    f.seed();
    let db = db_path(f.dir.path());
    assert_eq!(fcntl_probe(&db), "locked");
    drop(std::fs::File::open(&db).unwrap());
    assert_eq!(fcntl_probe(&db), "free");
}

#[test]
fn a_store_that_breaks_a_rule_can_still_be_backed_up_and_restored() {
    // Verification must not be a gate that ends all backups: a store that
    // already breaks a rule gets a faithful copy, with the problems named.
    let mut f = fixture();
    f.seed();
    for i in 1..=10 {
        load_tx(&f.store, i);
    }
    f.store
        .backup(f.dir.path().join("sound.db"))
        .wait()
        .unwrap();
    {
        // What the store's own API no longer allows (an event of a command
        // that is not stored), written past it.
        let c = rusqlite::Connection::open(db_path(f.dir.path())).unwrap();
        c.execute_batch(
            "INSERT INTO events (seq, machine_id, epoch, ts, kind, actor_kind, channel, cause)
             SELECT max(seq) + 1, '7f3a9c21', '00000001', max(ts), 'cmd.started', 'herdd',
                    'internal', 'c_ghost_0001'
             FROM events;",
        )
        .unwrap();
    }
    let live = f.store.verify().wait().unwrap();
    assert_eq!(live.len(), 1, "{live:?}");
    assert!(live[0].contains("c_ghost_0001"), "{live:?}");

    // The backup is made, and says what it carries.
    load_tx(&f.store, 11);
    let dest = f.dir.path().join("damaged.db");
    let report = f.store.backup(&dest).wait().unwrap();
    assert_eq!(report.problems, live);
    assert_eq!(report.counts.commands, 11);
    check_copy(&dest).unwrap();
    // On its own the file fails verification, with the same words …
    assert_eq!(problems(&dest), live);
    // … so a restore takes it only when told to.
    f.store.clone().close();
    let db = db_path(f.dir.path());
    match herd_store::restore(&dest, &db, &restore_options(20)) {
        Err(Error::Verify(p)) => assert_eq!(p, live),
        other => panic!("{other:?}"),
    }
    let r =
        herd_store::restore(&dest, &db, &restore_options(20).accept_rule_problems(true)).unwrap();
    assert_eq!(r.problems, live);
    assert!(r.replaced.is_some());
    let (store, _) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    f.store = store;
    assert_eq!(f.store.stats().wait().unwrap().counts.commands, 11);
    load_tx(&f.store, 12);
}

#[test]
fn a_backup_sweeps_what_a_killed_backup_left() {
    let f = fixture();
    f.seed();
    let backups = f.dir.path().join("backups");
    std::fs::create_dir(&backups).unwrap();
    // A process that has ended.
    let mut child = Process::new("/usr/bin/true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    // What a backup killed yesterday left: its copy, under another
    // destination's name, and the engine's journal beside it.
    let stale = [
        backups.join(format!(".herd-yesterday.db.herd-tmp-{dead}-3")),
        backups.join(format!(".herd-yesterday.db.herd-tmp-{dead}-3-journal")),
    ];
    for p in &stale {
        std::fs::write(p, vec![0u8; 4096]).unwrap();
    }
    let other = backups.join("notes.txt");
    std::fs::write(&other, b"not ours").unwrap();
    f.store
        .backup(backups.join("herd-today.db"))
        .wait()
        .unwrap();
    let mut names: Vec<String> = std::fs::read_dir(&backups)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["herd-today.db", "notes.txt"]);
}

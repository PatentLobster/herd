//! A second read-write instance is impossible: by any name of the
//! database, with the lock note deleted, and whatever descriptors are
//! opened and closed meanwhile.
//!
//! POSIX `fcntl` locks are dropped when the process closes ANY descriptor
//! on the locked file. The store's lock is a `flock` on the directory that
//! holds the database.
//! These tests open and close extra descriptors and show the lock holds,
//! and show that an `fcntl` lock taken the same way would have been lost.
//! They reach the database through a symbolic link, a hard link and a
//! linked directory, and delete the file that names the holder.

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use herd_store::inject::ManualClock;
use herd_store::model::*;
use herd_store::{lock_path, Error, Store};

const TOOL: &str = env!("CARGO_BIN_EXE_herd-store-tool");

fn tool(args: &[&str]) -> (i32, String) {
    let out = Command::new(TOOL)
        .args(args)
        .output()
        .expect("run the tool");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}

fn try_open_in_child(dir: &Path) -> (i32, String) {
    tool(&["try-open", &format!("dir={}", dir.display())])
}

fn open_again(dir: &Path) -> Result<Store, Error> {
    Store::open(options(dir, Arc::new(ManualClock::new(T0)))).map(|(s, _)| s)
}

fn notice(store: &Store) {
    store
        .write(Origin::herdd(), |tx| {
            tx.append_event(EventDraft::new(EventKind::NoticeRaised))
        })
        .wait()
        .unwrap();
}

#[test]
fn a_second_open_fails_fast_and_names_the_holder() {
    let f = fixture();
    let lock = lock_path(&db_path(f.dir.path()));
    assert_eq!(lock, f.dir.path().join("herd.db.lock"));
    assert_eq!(
        std::fs::read_to_string(&lock).unwrap().trim(),
        std::process::id().to_string()
    );

    // In the same process.
    let t = Instant::now();
    match open_again(f.dir.path()) {
        Err(Error::AlreadyOpen { pid, lock_path }) => {
            assert_eq!(pid, Some(std::process::id()));
            assert_eq!(lock_path, lock);
        }
        other => panic!("expected AlreadyOpen, got {:?}", other.map(|_| ())),
    }
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "not fast: {:?}",
        t.elapsed()
    );
    let msg = open_again(f.dir.path())
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains(&format!("process {}", std::process::id())),
        "{msg}"
    );

    // From another process.
    let t = Instant::now();
    let (code, out) = try_open_in_child(f.dir.path());
    assert_eq!(
        (code, out.as_str()),
        (
            3,
            format!("already-open pid={}", std::process::id()).as_str()
        )
    );
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "not fast: {:?}",
        t.elapsed()
    );

    // The holder is unharmed, and after it closes the store opens.
    notice(&f.store);
    f.store.clone().close();
    let (code, out) = try_open_in_child(f.dir.path());
    assert_eq!((code, out.as_str()), (0, "opened"));
}

#[test]
fn closing_other_descriptors_does_not_release_the_lock() {
    let f = fixture();
    let lock = lock_path(&db_path(f.dir.path()));
    let dir = f.dir.path().to_path_buf();
    // Writes run the whole time, so descriptors are opened and closed while
    // the holder is inside write transactions too.
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (store, stop) = (f.store.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                notice(&store);
                n += 1;
            }
            n
        })
    };
    for round in 0..40 {
        // Every way a careless caller might touch the file.
        drop(std::fs::File::open(&lock).unwrap());
        drop(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock)
                .unwrap(),
        );
        let _ = std::fs::read_to_string(&lock).unwrap();
        let _ = std::fs::metadata(&lock).unwrap();
        {
            let a = std::fs::File::open(&lock).unwrap();
            let b = a.try_clone().unwrap(); // dup
            drop(a);
            drop(b);
        }
        // The same on the directory, which is what is locked: listing it
        // opens and closes a descriptor on it.
        assert!(std::fs::read_dir(&dir).unwrap().count() >= 2);
        drop(std::fs::File::open(&dir).unwrap());
        {
            let a = std::fs::File::open(&dir).unwrap();
            let b = a.try_clone().unwrap();
            drop(a);
            drop(b);
        }
        if round % 10 == 0 {
            assert!(
                matches!(open_again(f.dir.path()), Err(Error::AlreadyOpen { .. })),
                "round {round}"
            );
            let (code, out) = try_open_in_child(f.dir.path());
            assert_eq!(code, 3, "round {round}: a second process got in: {out}");
        }
    }
    stop.store(true, Ordering::SeqCst);
    let written = writer.join().unwrap();
    assert!(written > 0);
    assert!(matches!(
        open_again(f.dir.path()),
        Err(Error::AlreadyOpen { .. })
    ));
    // Nothing was lost meanwhile.
    assert_eq!(f.store.head().seq, written);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_fcntl_lock_is_released_by_exactly_that() {
    // The control for the test above: the same open-and-close, against a
    // POSIX record lock, lets a second process in. So the test above can
    // tell the two kinds of lock apart.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scratch.lock");
    std::fs::write(&path, b"x").unwrap();
    let probe = || tool(&["fcntl-probe", &format!("file={}", path.display())]).1;

    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    // SAFETY: a zeroed flock is valid; the descriptor is open; the struct
    // outlives the call.
    let rc = unsafe {
        let mut fl: libc::flock = std::mem::zeroed();
        fl.l_type = libc::F_WRLCK as _;
        fl.l_whence = libc::SEEK_SET as _;
        libc::fcntl(held.as_raw_fd(), libc::F_SETLK, &fl)
    };
    assert_eq!(rc, 0);
    assert_eq!(probe(), "locked");
    assert_eq!(probe(), "locked");

    // One other descriptor, opened and closed: the lock is gone although
    // `held` is still open.
    drop(std::fs::File::open(&path).unwrap());
    assert_eq!(probe(), "free");
    drop(held);
}

#[test]
fn the_lock_ends_with_its_holder_even_when_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(TOOL)
        .args(["hold", &format!("dir={}", dir.path().display())])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "ready");

    match open_again(dir.path()) {
        Err(Error::AlreadyOpen { pid, .. }) => assert_eq!(pid, Some(child.id())),
        other => panic!("expected AlreadyOpen, got {:?}", other.map(|_| ())),
    }
    // SIGKILL: no clean close, the pid stays in the lock file.
    child.kill().unwrap();
    child.wait().unwrap();
    let stale = std::fs::read_to_string(lock_path(&db_path(dir.path()))).unwrap();
    assert_eq!(stale.trim(), child.id().to_string());
    // The lock itself died with the process: the store opens and works.
    let store = open_again(dir.path()).expect("the lock does not stick");
    notice(&store);
    assert!(store.verify().wait().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(lock_path(&db_path(dir.path())))
            .unwrap()
            .trim(),
        std::process::id().to_string()
    );
    store.close();
}

#[test]
fn child_processes_being_started_do_not_make_a_reopen_fail() {
    // A child shares the lock's open file description from fork until exec
    // closes it. If the store is closed in that moment, the lock outlives
    // the close by a few microseconds. An open right after must not report
    // "already open": the holder named in the lock file is this process,
    // and this process holds nothing.
    let dir = tempfile::tempdir().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let spawners: Vec<_> = (0..4)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    let _ = Command::new("/usr/bin/true").status();
                    n += 1;
                }
                n
            })
        })
        .collect();
    for round in 0..150 {
        let store = open_again(dir.path()).unwrap_or_else(|e| panic!("round {round}: {e}"));
        store.close();
    }
    stop.store(true, Ordering::SeqCst);
    let spawned: usize = spawners.into_iter().map(|t| t.join().unwrap()).sum();
    assert!(spawned > 0);
}

#[test]
fn sqlite3_can_inspect_the_live_database_read_only() {
    let sqlite3 = Path::new("/usr/bin/sqlite3");
    if !sqlite3.exists() {
        eprintln!("SKIPPED: no /usr/bin/sqlite3 on this machine");
        return;
    }
    let f = fixture();
    for _ in 0..20 {
        notice(&f.store);
    }
    let db = db_path(f.dir.path());
    let count = |flags: &[&str]| {
        let out = Command::new(sqlite3)
            .args(flags)
            .arg(&db)
            .arg("select count(*) from events; pragma integrity_check;")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "sqlite3 failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(count(&["-readonly"]), "20\nok");
    // The store keeps working, and the tool sees the new commits.
    for _ in 0..5 {
        notice(&f.store);
    }
    assert_eq!(count(&["-readonly"]), "25\nok");
    // The tool's default (read-write) open of a read query works as well.
    assert_eq!(count(&[]), "25\nok");
    // Inspection did not open a way in for a second store.
    assert!(matches!(
        open_again(f.dir.path()),
        Err(Error::AlreadyOpen { .. })
    ));
    assert_eq!(try_open_in_child(f.dir.path()).0, 3);
    notice(&f.store);
    assert_eq!(f.store.head().seq, 26);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

fn already_open(r: Result<Store, Error>) -> Option<u32> {
    match r {
        Err(Error::AlreadyOpen { pid, .. }) => pid,
        other => panic!("expected AlreadyOpen, got {:?}", other.map(|_| ())),
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_symbolic_link_to_the_database_is_the_same_store() {
    let f = fixture();
    notice(&f.store);
    let me = std::process::id();
    // Another directory with a link named herd.db to the real file.
    let other = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(db_path(f.dir.path()), db_path(other.path())).unwrap();
    assert_eq!(already_open(open_again(other.path())), Some(me));
    assert_eq!(
        try_open_in_child(other.path()),
        (3, format!("already-open pid={me}"))
    );
    // And a link to the directory.
    let linked_dir = other.path().join("state");
    std::os::unix::fs::symlink(f.dir.path(), &linked_dir).unwrap();
    assert_eq!(already_open(open_again(&linked_dir)), Some(me));
    assert_eq!(try_open_in_child(&linked_dir).0, 3);
    // Nothing was made beside the link: no second lock note, no second
    // write-ahead log.
    assert_eq!(names_in(other.path()), ["herd.db", "state"]);
    // The running store did not notice: no command was turned unknown,
    // nothing was written by anyone else.
    notice(&f.store);
    assert_eq!(f.store.head().seq, 2);
    assert!(f.store.verify().wait().unwrap().is_empty());

    // After the close the link opens that very database, at its real path.
    f.store.clone().close();
    let store = open_again(other.path()).unwrap();
    assert_eq!(store.head().seq, 2);
    assert_eq!(
        store.path(),
        db_path(f.dir.path()).canonicalize().unwrap().as_path()
    );
    // While it is open through the link, the real name is taken too.
    assert_eq!(already_open(open_again(f.dir.path())), Some(me));
    assert_eq!(try_open_in_child(f.dir.path()).0, 3);
    notice(&store);
    store.close();
    assert_eq!(names_in(other.path()), ["herd.db", "state"]);
}

#[test]
fn a_database_file_with_a_second_hard_link_is_refused() {
    let f = fixture();
    notice(&f.store);
    let other = tempfile::tempdir().unwrap();
    std::fs::hard_link(db_path(f.dir.path()), db_path(other.path())).unwrap();
    let refused = |dir: &Path| match open_again(dir) {
        Err(Error::Invalid {
            what: "database path",
            value,
        }) => assert!(value.contains("hard links"), "{value}"),
        other => panic!("expected a refusal, got {:?}", other.map(|_| ())),
    };
    // Through the second name: not opened, in this process or another.
    refused(other.path());
    let (code, out) = try_open_in_child(other.path());
    assert!(
        code != 0 && out != "opened",
        "a second store opened: {code} {out}"
    );
    // Nothing appeared beside the second name: no write-ahead log of its
    // own, not even a lock note.
    assert_eq!(names_in(other.path()), ["herd.db"]);
    // The running store is unharmed.
    notice(&f.store);
    assert_eq!(f.store.head().seq, 2);
    assert!(f.store.verify().wait().unwrap().is_empty());
    // While the second name exists, the database is opened under neither.
    f.store.clone().close();
    refused(f.dir.path());
    refused(other.path());
    std::fs::remove_file(db_path(other.path())).unwrap();
    let store = open_again(f.dir.path()).unwrap();
    assert_eq!(store.head().seq, 2);
    store.close();
}

#[test]
fn deleting_the_lock_file_lets_nobody_in() {
    // The file beside the database only names the holder. The lock is on
    // the directory, which cannot be removed without the database.
    let f = fixture();
    let me = std::process::id();
    let note = lock_path(&db_path(f.dir.path()));
    assert_eq!(
        try_open_in_child(f.dir.path()),
        (3, format!("already-open pid={me}"))
    );
    std::fs::remove_file(&note).unwrap();
    // Still refused; only the name of the holder is gone.
    assert_eq!(
        try_open_in_child(f.dir.path()),
        (3, "already-open pid=?".to_string())
    );
    assert_eq!(already_open(open_again(f.dir.path())), Some(me));
    // Someone puts a file there again, with whatever in it.
    std::fs::write(&note, b"not a pid").unwrap();
    assert_eq!(try_open_in_child(f.dir.path()).0, 3);
    notice(&f.store);
    assert!(f.store.verify().wait().unwrap().is_empty());
    f.store.clone().close();
    assert_eq!(try_open_in_child(f.dir.path()), (0, "opened".to_string()));
}

#[test]
fn a_clean_close_leaves_no_pid_behind() {
    let f = fixture();
    let note = lock_path(&db_path(f.dir.path()));
    assert_eq!(
        std::fs::read_to_string(&note).unwrap().trim(),
        std::process::id().to_string()
    );
    f.store.clone().close();
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "");
}

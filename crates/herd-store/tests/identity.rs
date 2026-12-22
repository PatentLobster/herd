//! Identity: the meta row (machine id, database epoch), migrations at open,
//! and restore.

mod common;

use std::sync::Arc;

use common::*;
use herd_store::inject::{CountingEntropy, ManualClock};
use herd_store::model::*;
use herd_store::{restore, Error, GapReason, OpenOptions, Store, ADHOC_PLAN, SCHEMA_VERSION};

fn notices(store: &Store, n: usize) {
    store
        .write(Origin::herdd(), move |tx| {
            for _ in 0..n {
                tx.append_event(EventDraft::new(EventKind::NoticeRaised).field("kind", "t"))?;
            }
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
}

#[test]
fn a_new_database_gets_its_identity_and_keeps_it() {
    let mut f = fixture();
    assert!(f.report.created && f.report.new_epoch);
    assert_eq!(
        (f.report.migrated.from, f.report.migrated.to),
        (0, SCHEMA_VERSION)
    );
    assert_eq!(f.report.capability, "store.sqlite");
    let id = f.store.identity().clone();
    assert_eq!(id.machine_id, MACHINE);
    assert_eq!(
        id.epoch, "00000001",
        "the epoch comes from the injected random source"
    );
    assert_eq!((id.profile.as_str(), id.created_at), ("example", T0));
    assert!(f
        .store
        .read(|v| v.plan(ADHOC_PLAN))
        .wait()
        .unwrap()
        .is_some());
    let stats = f.store.stats().wait().unwrap();
    assert_eq!(stats.schema_version, SCHEMA_VERSION);
    assert!(stats.size_bytes > 0);

    notices(&f.store, 3);
    f.clock.advance(1_000_000);
    f.reopen();
    assert!(!f.report.created && !f.report.new_epoch);
    assert_eq!(
        (f.report.migrated.from, f.report.migrated.to),
        (SCHEMA_VERSION, SCHEMA_VERSION)
    );
    assert_eq!(
        f.store.identity(),
        &id,
        "same machine, same epoch, same creation time"
    );
    assert_eq!(f.report.head, Cursor::new("00000001", 3));
}

#[test]
fn another_machine_id_starts_a_new_epoch_and_keeps_the_log() {
    let f = fixture();
    notices(&f.store, 4);
    let old = f.store.identity().epoch.clone();
    f.store.clone().close();
    // The file was copied to a machine whose state/machine-id says aaaa0000.
    let (store, report) = Store::open(
        OpenOptions::new(db_path(f.dir.path()), "aaaa0000", "example")
            .clock(f.clock.clone())
            .entropy(Arc::new(CountingEntropy::new(41))),
    )
    .unwrap();
    assert!(report.new_epoch && !report.created);
    assert_eq!(report.identity.machine_id, "aaaa0000");
    assert_eq!(report.identity.epoch, "0000002a");
    assert_ne!(report.identity.epoch, old);
    // seq goes on; a cursor of the old epoch is a gap.
    assert_eq!(report.head, Cursor::new("0000002a", 4));
    let err = store
        .events(EventQuery::after(Cursor::new(old, 2)))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Gap(ref g) if g.reason == GapReason::EpochChanged));
    notices(&store, 1);
    assert_eq!(store.head().seq, 5);
    store.close();
}

#[test]
fn what_open_refuses() {
    let f = fixture();
    f.store.clone().close();
    let open = |machine: &str, profile: &str| {
        Store::open(
            OpenOptions::new(db_path(f.dir.path()), machine, profile).clock(f.clock.clone()),
        )
        .map(|_| ())
    };
    assert!(matches!(
        open("NOTHEX00", "example"),
        Err(Error::Invalid {
            what: "machine id",
            ..
        })
    ));
    assert!(matches!(
        open(MACHINE, ""),
        Err(Error::Invalid {
            what: "profile",
            ..
        })
    ));
    // One profile per instance: a database of another profile is not opened.
    match open(MACHINE, "work") {
        Err(Error::ProfileMismatch { stored, given }) => {
            assert_eq!((stored.as_str(), given.as_str()), ("example", "work"));
        }
        other => panic!("{other:?}"),
    }
    assert!(open(MACHINE, "example").is_ok());
    // A directory that does not exist.
    let missing = f.dir.path().join("nope").join("herd.db");
    assert!(Store::open(OpenOptions::new(missing, MACHINE, "example")).is_err());
}

#[test]
fn a_newer_schema_is_refused_and_nothing_is_touched() {
    let f = fixture();
    notices(&f.store, 2);
    f.store.clone().close();
    {
        // A newer herd wrote this file.
        let c = rusqlite::Connection::open(db_path(f.dir.path())).unwrap();
        c.pragma_update(None, "user_version", 99).unwrap();
    }
    let backups = f.dir.path().join("backups");
    std::fs::create_dir(&backups).unwrap();
    let opened = Store::open(
        OpenOptions::new(db_path(f.dir.path()), MACHINE, "example")
            .clock(f.clock.clone())
            .migration_backup_dir(&backups),
    );
    match opened {
        Err(Error::NewerSchema {
            found: 99,
            supported,
        }) => assert_eq!(supported, SCHEMA_VERSION),
        other => panic!("expected NewerSchema, got {:?}", other.map(|_| ())),
    }
    // No migration, no backup …
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 0);
    let c = rusqlite::Connection::open(db_path(f.dir.path())).unwrap();
    let v: i64 = c
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, 99);
    // … and the lock is free again for the build that can read it.
    c.pragma_update(None, "user_version", SCHEMA_VERSION)
        .unwrap();
    drop(c);
    let (store, _) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    assert_eq!(store.head().seq, 2);
    store.close();
}

#[test]
fn a_file_that_is_not_a_herd_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    {
        let c = rusqlite::Connection::open(db_path(dir.path())).unwrap();
        c.execute_batch("CREATE TABLE stranger (x TEXT); INSERT INTO stranger VALUES ('keep me');")
            .unwrap();
    }
    let clock = Arc::new(ManualClock::new(T0));
    assert!(matches!(
        Store::open(options(dir.path(), clock)),
        Err(Error::Verify(_))
    ));
    let c = rusqlite::Connection::open(db_path(dir.path())).unwrap();
    let kept: String = c
        .query_row("SELECT x FROM stranger", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, "keep me");
}

#[test]
fn restore_replaces_the_content_and_stamps_a_new_epoch() {
    let mut f = fixture();
    f.seed();
    notices(&f.store, 3);
    let backup = f.dir.path().join("backups-herd.db");
    let report = f.store.backup(&backup).wait().unwrap();
    let old_epoch = f.store.identity().epoch.clone();
    assert_eq!(report.head, Cursor::new(old_epoch.clone(), 6));
    let reader_cursor = f.store.head();
    // More happens after the backup, then the owner restores it.
    notices(&f.store, 10);
    f.store
        .write(Origin::owner(), |tx| {
            tx.transition_item("demo/a", ItemState::Closed, "x", Default::default())
        })
        .wait()
        .unwrap();

    // Refused while the store is open.
    match restore(&backup, &db_path(f.dir.path()), &restore_options(999)) {
        Err(Error::AlreadyOpen { pid, .. }) => assert_eq!(pid, Some(std::process::id())),
        other => panic!("{other:?}"),
    }
    f.store.clone().close();
    let r = restore(&backup, &db_path(f.dir.path()), &restore_options(999)).unwrap();
    assert_eq!(r.epoch, "000003e8");
    assert_eq!(r.head, Cursor::new("000003e8", 6));
    assert_eq!(r.counts.items, 2);

    let (store, report) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    f.store = store;
    // The restore stamped the epoch; opening does not start yet another one.
    assert!(!report.new_epoch);
    assert_eq!(f.store.identity().epoch, "000003e8");
    assert_eq!(f.store.head().seq, 6);
    let item = f.store.read(|v| v.item("demo/a")).wait().unwrap().unwrap();
    assert_eq!(item.state, ItemState::Todo, "the state as of the backup");
    // Every reader of the old stream learns of it.
    let err = f
        .store
        .events(EventQuery::after(reader_cursor))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Gap(ref g) if g.reason == GapReason::EpochChanged));
    // The old events are all there, with their old ids; new ones go on.
    notices(&f.store, 1);
    let all = f.all_events();
    assert_eq!(all.len(), 7);
    assert_eq!(all[5].epoch, old_epoch);
    assert_eq!(all[6].epoch, "000003e8");
    assert!(f.store.verify().wait().unwrap().is_empty());
    // The backup file was not written to: it still verifies with its epoch.
    assert_eq!(
        herd_store::verify_backup(&backup).unwrap().head,
        Cursor::new(old_epoch, 6)
    );
    // Nothing temporary is left beside the database.
    let names: Vec<String> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.contains("tmp")), "{names:?}");
}

#[test]
fn restore_refuses_what_is_not_a_sound_backup() {
    let f = fixture();
    f.store.clone().close();
    let db = db_path(f.dir.path());
    let junk = f.dir.path().join("junk.db");
    std::fs::write(&junk, b"this is not a database at all, not even close").unwrap();
    assert!(restore(&junk, &db, &restore_options(0)).is_err());
    assert_eq!(
        restore(&f.dir.path().join("missing.db"), &db, &restore_options(0))
            .unwrap_err()
            .wire_code(),
        "not_found"
    );
    // The database is not a backup of itself.
    assert!(matches!(
        restore(&db, &db, &restore_options(0)),
        Err(Error::Invalid { .. })
    ));
    // And it is still what it was.
    let (store, report) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    assert!(!report.new_epoch);
    store.close();
}

#[test]
fn a_refused_open_leaves_the_file_byte_for_byte() {
    // A newer database that is NOT in write-ahead-log mode: the open must
    // look at the version before it sets anything in the file.
    let f = fixture();
    notices(&f.store, 2);
    f.store.clone().close();
    let db = db_path(f.dir.path());
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        let mode: String = c
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        c.pragma_update(None, "user_version", 99).unwrap();
    }
    let before = std::fs::read(&db).unwrap();
    assert!(matches!(
        Store::open(options(f.dir.path(), f.clock.clone())),
        Err(Error::NewerSchema { found: 99, .. })
    ));
    assert!(
        std::fs::read(&db).unwrap() == before,
        "the file was changed"
    );
    for beside in ["herd.db-wal", "herd.db-shm", "herd.db-journal"] {
        assert!(!f.dir.path().join(beside).exists(), "{beside} was made");
    }
    // Twice: the first refusal changed nothing the second could trip on.
    assert!(matches!(
        Store::open(options(f.dir.path(), f.clock.clone())),
        Err(Error::NewerSchema { found: 99, .. })
    ));
    assert!(std::fs::read(&db).unwrap() == before);

    // A file that is not a herd database, also in rollback-journal mode.
    let dir = tempfile::tempdir().unwrap();
    let foreign = db_path(dir.path());
    {
        let c = rusqlite::Connection::open(&foreign).unwrap();
        c.execute_batch("CREATE TABLE stranger (x TEXT); INSERT INTO stranger VALUES ('keep me');")
            .unwrap();
    }
    let before = std::fs::read(&foreign).unwrap();
    assert!(matches!(
        Store::open(options(dir.path(), f.clock.clone())),
        Err(Error::Verify(_))
    ));
    assert!(
        std::fs::read(&foreign).unwrap() == before,
        "the file was changed"
    );
    let c = rusqlite::Connection::open(&foreign).unwrap();
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
}

fn other_instance_backup(
    machine: &str,
    profile: &str,
    name: &str,
    keep: &std::path::Path,
) -> std::path::PathBuf {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = Store::open(
        OpenOptions::new(db_path(dir.path()), machine, profile)
            .clock(Arc::new(ManualClock::new(T0)))
            .entropy(Arc::new(CountingEntropy::new(70))),
    )
    .unwrap();
    notices(&store, 4);
    let dest = keep.join(name);
    store.backup(&dest).wait().unwrap();
    store.close();
    dest
}

#[test]
fn restore_refuses_a_backup_of_another_profile_and_changes_nothing() {
    // Restored, it could never be opened here (ProfileMismatch at open),
    // and the database it replaced would be gone.
    let f = fixture();
    f.seed();
    f.store.clone().close();
    let backups = tempfile::tempdir().unwrap();
    let foreign = other_instance_backup(MACHINE, "other", "other.db", backups.path());
    herd_store::verify_backup(&foreign).unwrap();
    let db = db_path(f.dir.path());
    let before = std::fs::read(&db).unwrap();
    let names_before = std::fs::read_dir(f.dir.path()).unwrap().count();
    match restore(&foreign, &db, &restore_options(5)) {
        Err(Error::ProfileMismatch { stored, given }) => {
            assert_eq!((stored.as_str(), given.as_str()), ("other", "example"));
        }
        other => panic!("expected ProfileMismatch, got {other:?}"),
    }
    assert!(
        std::fs::read(&db).unwrap() == before,
        "the database was touched"
    );
    assert_eq!(
        std::fs::read_dir(f.dir.path()).unwrap().count(),
        names_before,
        "something was left beside the database"
    );
    // The instance still has its data and opens.
    let (store, _) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    assert_eq!(store.stats().wait().unwrap().counts.items, 2);
    store.close();
    // What the options must hold.
    assert!(matches!(
        restore(
            &foreign,
            &db,
            &herd_store::RestoreOptions::new("NOTHEX00", "example")
        ),
        Err(Error::Invalid {
            what: "machine id",
            ..
        })
    ));
    assert!(matches!(
        restore(&foreign, &db, &herd_store::RestoreOptions::new(MACHINE, "")),
        Err(Error::Invalid {
            what: "profile",
            ..
        })
    ));
}

#[test]
fn restore_keeps_a_checked_copy_of_what_it_replaces() {
    let f = fixture();
    f.seed();
    let backup = f.dir.path().join("monday.db");
    f.store.backup(&backup).wait().unwrap();
    // Work done after the backup, which the restore will replace.
    f.store
        .write(Origin::owner(), |tx| {
            tx.create_item(NewItem::new("demo", "after", DoneRule::Manual))
        })
        .wait()
        .unwrap();
    let head = f.store.head();
    f.store.clone().close();
    let db = db_path(f.dir.path());

    let r = restore(&backup, &db, &restore_options(40)).unwrap();
    let kept = r.replaced.clone().expect("the replaced database is kept");
    assert_eq!(
        kept.file_name().unwrap().to_string_lossy(),
        format!("herd.db.replaced-{}-{}.backup", head.epoch, head.seq)
    );
    // It is a sound backup of the state that was replaced: three items.
    let report = herd_store::verify_backup(&kept).unwrap();
    assert_eq!(report.counts.items, 3);
    assert_eq!(report.head, head);
    assert_eq!(r.counts.items, 2);
    // … and can itself be restored: nothing is lost by a wrong restore.
    let back = restore(&kept, &db, &restore_options(50)).unwrap();
    assert!(back.replaced.is_some());
    let (store, _) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    assert!(store
        .read(|v| v.item("demo/after"))
        .wait()
        .unwrap()
        .is_some());
    store.close();

    // Switched off: nothing is kept.
    let copies = |dir: &std::path::Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".replaced-")
            })
            .count()
    };
    let n = copies(f.dir.path());
    let r = restore(&backup, &db, &restore_options(60).keep_replaced(false)).unwrap();
    assert_eq!(r.replaced, None);
    assert_eq!(copies(f.dir.path()), n);

    // A database whose pages are damaged cannot be kept as a checked copy:
    // refused with the way out named, and nothing replaced. With keeping
    // switched off the restore goes through.
    let mut bytes = std::fs::read(&db).unwrap();
    let len = bytes.len();
    for b in &mut bytes[len / 2..len / 2 + 8192] {
        *b = 0x5a;
    }
    std::fs::write(&db, &bytes).unwrap();
    let n = copies(f.dir.path());
    let err = restore(&backup, &db, &restore_options(61)).unwrap_err();
    assert!(err.to_string().contains("keep_replaced(false)"), "{err}");
    assert!(
        std::fs::read(&db).unwrap() == bytes,
        "the database was touched"
    );
    assert_eq!(copies(f.dir.path()), n, "a damaged copy was published");
    restore(&backup, &db, &restore_options(62).keep_replaced(false)).unwrap();
    let (store, _) = Store::open(options(f.dir.path(), f.clock.clone())).unwrap();
    assert_eq!(store.stats().wait().unwrap().counts.items, 2);
    assert!(store.verify().wait().unwrap().is_empty());
    store.close();
    // Nothing temporary is left by any of it.
    let names: Vec<String> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.contains("tmp")), "{names:?}");
}

#[test]
fn a_backup_from_another_machine_is_restored_under_this_machines_id() {
    // data.md section 2: a database from another machine is kept and a new
    // epoch starts. The restore stamps both, so the open starts no third.
    let backups = tempfile::tempdir().unwrap();
    let backup = other_instance_backup("aaaa0000", "example", "laptop.db", backups.path());
    let home = tempfile::tempdir().unwrap();
    let db = db_path(home.path());
    // There is no database here yet: nothing to keep.
    let r = restore(&backup, &db, &restore_options(8)).unwrap();
    assert_eq!((r.epoch.as_str(), r.replaced.clone()), ("00000009", None));
    let clock = Arc::new(ManualClock::new(T0));
    let (store, report) = Store::open(options(home.path(), clock)).unwrap();
    assert!(!report.new_epoch && !report.created);
    assert_eq!(
        (
            report.identity.machine_id.as_str(),
            report.identity.epoch.as_str()
        ),
        (MACHINE, "00000009")
    );
    assert_eq!(store.head().seq, 4);
    // The old events keep the machine they were written on.
    let first = store
        .events(EventQuery::since(Since::Zero))
        .wait()
        .unwrap()
        .events
        .remove(0);
    assert_eq!(first.machine_id, "aaaa0000");
    store.close();
}

//! The migration runner (data.md R6).
//!
//! Migrations are numbered `.sql` files; the database remembers the last one
//! applied in `PRAGMA user_version`. Each migration runs in one transaction
//! together with its version number, so a failed migration leaves the
//! database at the version it had.

use std::path::{Path, PathBuf};

use crate::backup;
use crate::engine::Conn;
use crate::error::{Error, Result};
use crate::schema::{self, Migration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Migrated {
    pub from: i64,
    pub to: i64,
    /// The backup made before migrating; None for a new database, or when
    /// the backup for this pair of versions was already there.
    pub backup: Option<PathBuf>,
}

/// The name of the backup made before migrating from `from` to `to`: one
/// per pair of versions, outside the nightly set.
pub fn migration_backup_name(db_file: &str, from: i64, to: i64) -> String {
    format!("{db_file}.v{from}-to-v{to}.backup")
}

/// Refuses a database this build must not touch: one with a newer schema
/// version, and a file that holds tables but no version. Only reads.
/// `Store::open` calls it on a connection that has set nothing yet, so a
/// refused file stays as it was. Returns the version found.
pub(crate) fn refuse_unsupported(conn: &Conn, migrations: &[Migration]) -> Result<i64> {
    let target = migrations.last().map(|m| m.version).unwrap_or(0);
    let from = conn.schema_version()?;
    if from > target {
        // Not ours to touch: no migration, no backup, no retry.
        return Err(Error::NewerSchema {
            found: from,
            supported: target,
        });
    }
    if from == 0 && !schema::is_blank(conn)? {
        return Err(Error::Verify(vec![
            "the file holds tables but no schema version: not a herd database".into(),
        ]));
    }
    Ok(from)
}

pub(crate) fn migrate(
    conn: &Conn,
    migrations: &[Migration],
    db_path: &Path,
    backup_dir: Option<&Path>,
) -> Result<Migrated> {
    let target = migrations.last().map(|m| m.version).unwrap_or(0);
    let from = refuse_unsupported(conn, migrations)?;
    let mut out = Migrated {
        from,
        to: target,
        backup: None,
    };
    if from == target {
        return Ok(out);
    }
    if from > 0 {
        let Some(dir) = backup_dir else {
            return Err(Error::rule(format!(
                "the database needs a migration from version {from} to {target} and no backup \
                 directory was given"
            )));
        };
        let file = db_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "herd.db".into());
        let dest = dir.join(migration_backup_name(&file, from, target));
        if !dest.exists() {
            backup::copy_verified(conn, &dest, &[db_path])?;
            out.backup = Some(dest);
        }
    }
    for m in migrations.iter().filter(|m| m.version > from) {
        conn.begin_write()?;
        let step = conn
            .exec_script(m.sql)
            .and_then(|()| conn.set_schema_version(m.version))
            .and_then(|()| conn.commit());
        if let Err(e) = step {
            conn.rollback();
            return Err(Error::Engine {
                busy: false,
                message: format!("migration {} failed: {e}", m.name),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Durability;

    const TWO: &[Migration] = &[
        Migration {
            version: 1,
            name: "0001_a",
            sql: "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
                  CREATE TABLE events (seq INTEGER PRIMARY KEY, ts INTEGER NOT NULL, cause TEXT, kind TEXT) STRICT;
                  CREATE TABLE commands (id TEXT PRIMARY KEY, created_at INTEGER) STRICT;
                  CREATE TABLE incidents (opened_seq INTEGER, closed_seq INTEGER) STRICT;
                  CREATE TABLE grants (cause_seq INTEGER) STRICT;
                  CREATE TABLE policy_state (cause_seq INTEGER) STRICT;
                  CREATE TABLE lit_holds (cause_seq INTEGER) STRICT;
                  CREATE TABLE consumers (epoch TEXT, seq INTEGER) STRICT;
                  INSERT INTO meta VALUES ('machine_id', '7f3a9c21'), ('db_epoch', 'b4e10c55');",
        },
        Migration {
            version: 2,
            name: "0002_b",
            sql: "CREATE TABLE b (id INTEGER PRIMARY KEY) STRICT;",
        },
    ];

    fn tables(c: &Conn) -> Vec<String> {
        c.query(
            "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|mut r| r.text(0).unwrap())
        .collect()
    }

    #[test]
    fn new_database_runs_every_migration_without_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        let m = migrate(&c, TWO, &db, None).unwrap();
        assert_eq!((m.from, m.to, m.backup), (0, 2, None));
        assert_eq!(c.schema_version().unwrap(), 2);
        assert!(tables(&c).contains(&"b".to_string()));
        // Again: nothing to do.
        let m = migrate(&c, TWO, &db, None).unwrap();
        assert_eq!((m.from, m.to), (2, 2));
    }

    #[test]
    fn an_old_database_is_backed_up_once_per_version_pair_then_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        std::fs::create_dir(&backups).unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        migrate(&c, &TWO[..1], &db, None).unwrap();
        assert_eq!(c.schema_version().unwrap(), 1);

        // Without a backup directory the migration does not start.
        match migrate(&c, TWO, &db, None) {
            Err(Error::Rule(_)) => {}
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(c.schema_version().unwrap(), 1);

        let m = migrate(&c, TWO, &db, Some(&backups)).unwrap();
        let expect = backups.join("herd.db.v1-to-v2.backup");
        assert_eq!(m.backup.as_deref(), Some(expect.as_path()));
        assert_eq!(c.schema_version().unwrap(), 2);
        // The backup is the database as it was: version 1, no table b.
        let old = Conn::open_copy(&expect, false).unwrap();
        assert_eq!(old.schema_version().unwrap(), 1);
        assert!(!tables(&old).contains(&"b".to_string()));
    }

    #[test]
    fn an_existing_backup_for_the_pair_is_kept_and_not_remade() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        migrate(&c, &TWO[..1], &db, None).unwrap();
        let existing = dir.path().join("herd.db.v1-to-v2.backup");
        std::fs::write(&existing, b"kept").unwrap();
        let m = migrate(&c, TWO, &db, Some(dir.path())).unwrap();
        assert_eq!(m.backup, None);
        assert_eq!(std::fs::read(&existing).unwrap(), b"kept");
        assert_eq!(c.schema_version().unwrap(), 2);
    }

    #[test]
    fn a_newer_database_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        migrate(&c, TWO, &db, None).unwrap();
        match migrate(&c, &TWO[..1], &db, Some(dir.path())) {
            Err(Error::NewerSchema {
                found: 2,
                supported: 1,
            }) => {}
            other => panic!("expected NewerSchema, got {other:?}"),
        }
        assert_eq!(c.schema_version().unwrap(), 2);
        // No backup was made.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("backup"))
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn a_failing_migration_leaves_the_version_and_the_schema() {
        const BAD: &[Migration] = &[
            Migration {
                version: 1,
                name: "0001_ok",
                sql: "CREATE TABLE a (id INTEGER PRIMARY KEY) STRICT;",
            },
            Migration {
                version: 2,
                name: "0002_bad",
                sql: "CREATE TABLE c (id INTEGER PRIMARY KEY) STRICT; CREATE TABLE a (x TEXT);",
            },
        ];
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        let err = migrate(&c, BAD, &db, None).unwrap_err();
        assert!(err.to_string().contains("0002_bad"), "{err}");
        // The first migration is in, the second left nothing behind.
        assert_eq!(c.schema_version().unwrap(), 1);
        assert_eq!(tables(&c), vec!["a".to_string()]);
    }

    #[test]
    fn a_file_with_tables_and_no_version_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let c = Conn::open_write(&db, Durability::Fsync).unwrap();
        c.exec_script("CREATE TABLE stranger (x TEXT);").unwrap();
        assert!(matches!(migrate(&c, TWO, &db, None), Err(Error::Verify(_))));
    }
}

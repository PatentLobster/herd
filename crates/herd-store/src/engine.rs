//! The engine: SQLite through rusqlite, bundled.
//!
//! This is the only file in the crate that names the engine. Everything else
//! talks to [`Conn`], which runs SQL text with [`Val`] parameters and returns
//! materialised [`Row`]s. A second engine replaces this file and nothing else.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OpenFlags, ToSql};

use crate::error::{ConstraintKind, Error, Result};

/// How long a statement waits for a lock held by another connection. The
/// only other writers are tools a person points at the file.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a backup waits for the source before giving up.
const BACKUP_DEADLINE: Duration = Duration::from_secs(120);

/// A bound parameter or a column value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Val {
    Null,
    Int(i64),
    Text(String),
}

impl From<i64> for Val {
    fn from(v: i64) -> Val {
        Val::Int(v)
    }
}
impl From<bool> for Val {
    fn from(v: bool) -> Val {
        Val::Int(i64::from(v))
    }
}
impl From<&str> for Val {
    fn from(v: &str) -> Val {
        Val::Text(v.to_string())
    }
}
impl From<String> for Val {
    fn from(v: String) -> Val {
        Val::Text(v)
    }
}
impl From<&String> for Val {
    fn from(v: &String) -> Val {
        Val::Text(v.clone())
    }
}
impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Val {
        match v {
            Some(v) => v.into(),
            None => Val::Null,
        }
    }
}

impl ToSql for Val {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Val::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Val::Int(i) => ToSqlOutput::Borrowed(ValueRef::Integer(*i)),
            Val::Text(s) => ToSqlOutput::Borrowed(ValueRef::Text(s.as_bytes())),
        })
    }
}

/// Builds a parameter list: `p![a, b, c]`.
macro_rules! p {
    ($($v:expr),* $(,)?) => {
        &[$($crate::engine::Val::from($v)),*][..]
    };
}
pub(crate) use p;

/// One result row. Getters take the value out, so a row is read once.
#[derive(Debug)]
pub(crate) struct Row {
    vals: Vec<Val>,
}

impl Row {
    fn take(&mut self, i: usize) -> Result<Val> {
        match self.vals.get_mut(i) {
            Some(v) => Ok(std::mem::replace(v, Val::Null)),
            None => Err(engine_err(format!("row has no column {i}"))),
        }
    }

    pub(crate) fn i64(&mut self, i: usize) -> Result<i64> {
        match self.take(i)? {
            Val::Int(v) => Ok(v),
            other => Err(engine_err(format!(
                "column {i}: expected integer, got {other:?}"
            ))),
        }
    }

    pub(crate) fn opt_i64(&mut self, i: usize) -> Result<Option<i64>> {
        match self.take(i)? {
            Val::Int(v) => Ok(Some(v)),
            Val::Null => Ok(None),
            other => Err(engine_err(format!(
                "column {i}: expected integer or null, got {other:?}"
            ))),
        }
    }

    pub(crate) fn text(&mut self, i: usize) -> Result<String> {
        match self.take(i)? {
            Val::Text(v) => Ok(v),
            other => Err(engine_err(format!(
                "column {i}: expected text, got {other:?}"
            ))),
        }
    }

    pub(crate) fn opt_text(&mut self, i: usize) -> Result<Option<String>> {
        match self.take(i)? {
            Val::Text(v) => Ok(Some(v)),
            Val::Null => Ok(None),
            other => Err(engine_err(format!(
                "column {i}: expected text or null, got {other:?}"
            ))),
        }
    }

    pub(crate) fn bool(&mut self, i: usize) -> Result<bool> {
        Ok(self.i64(i)? != 0)
    }
}

fn engine_err(message: String) -> Error {
    Error::Engine {
        busy: false,
        message,
    }
}

fn map_err(e: rusqlite::Error) -> Error {
    use rusqlite::ffi;
    let message = e.to_string();
    if let Some(code) = e.sqlite_error_code() {
        match code {
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                return Error::Engine {
                    busy: true,
                    message,
                }
            }
            rusqlite::ErrorCode::ConstraintViolation => {
                let kind = match e.sqlite_extended_error_code().unwrap_or(0) {
                    ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
                        ConstraintKind::Unique
                    }
                    ffi::SQLITE_CONSTRAINT_CHECK | ffi::SQLITE_CONSTRAINT_DATATYPE => {
                        ConstraintKind::Check
                    }
                    ffi::SQLITE_CONSTRAINT_FOREIGNKEY => ConstraintKind::ForeignKey,
                    ffi::SQLITE_CONSTRAINT_NOTNULL => ConstraintKind::NotNull,
                    _ => ConstraintKind::Other,
                };
                return Error::Constraint { kind, message };
            }
            _ => {}
        }
    }
    Error::Engine {
        busy: false,
        message,
    }
}

/// How hard a commit pushes data to the drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Durability {
    /// `synchronous = FULL`: every commit is synced with `fsync`. Survives a
    /// process kill. On macOS `fsync` does not flush the drive's own cache.
    #[default]
    Fsync,
    /// As `Fsync`, and the sync is a full flush of the drive (`F_FULLFSYNC`
    /// on macOS). Survives power loss; costs milliseconds per commit.
    FullFlush,
}

/// One connection. Used by exactly one thread.
pub(crate) struct Conn {
    c: Connection,
}

impl Conn {
    fn tune(c: &Connection) -> Result<()> {
        c.busy_timeout(BUSY_TIMEOUT).map_err(map_err)?;
        c.set_prepared_statement_cache_capacity(128);
        Ok(())
    }

    /// Opens (or creates) a database file read-write and sets nothing in
    /// it: no journal mode, no schema. `Store::open` looks at the schema
    /// version through this before `make_live`, so a file it refuses is
    /// left as it was.
    pub(crate) fn open_unset(path: &Path) -> Result<Conn> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let c = Connection::open_with_flags(path, flags).map_err(map_err)?;
        Self::tune(&c)?;
        Ok(Conn { c })
    }

    /// Makes this the read-write connection of a store (data.md R2, R7):
    /// write-ahead log, every commit synced, foreign keys enforced.
    pub(crate) fn make_live(&self, durability: Durability) -> Result<()> {
        let c = &self.c;
        let mode: String = c
            .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))
            .map_err(map_err)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(engine_err(format!(
                "journal_mode is {mode:?} after asking for WAL"
            )));
        }
        c.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")
            .map_err(map_err)?;
        if durability == Durability::FullFlush {
            c.execute_batch("PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON;")
                .map_err(map_err)?;
        }
        Ok(())
    }

    /// The one read-write connection of a store: `open_unset`, then
    /// `make_live`.
    pub(crate) fn open_write(path: &Path, durability: Durability) -> Result<Conn> {
        let conn = Conn::open_unset(path)?;
        conn.make_live(durability)?;
        Ok(conn)
    }

    /// A read-only connection to the same database.
    pub(crate) fn open_read(path: &Path) -> Result<Conn> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let c = Connection::open_with_flags(path, flags).map_err(map_err)?;
        Self::tune(&c)?;
        c.execute_batch("PRAGMA query_only = ON;")
            .map_err(map_err)?;
        Ok(Conn { c })
    }

    /// A connection to a file that is not a live store: a backup or a
    /// temporary copy. Rollback-journal mode, synced.
    pub(crate) fn open_copy(path: &Path, writable: bool) -> Result<Conn> {
        let flags = if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
        };
        let c = Connection::open_with_flags(path, flags).map_err(map_err)?;
        Self::tune(&c)?;
        if writable {
            c.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")
                .map_err(map_err)?;
        }
        Ok(Conn { c })
    }

    pub(crate) fn engine_version() -> String {
        format!("sqlite {}", rusqlite::version())
    }

    /// How many rows this connection has changed since it was opened. A
    /// `Tx` compares it before and after an operation to learn whether a
    /// failed operation had already written.
    pub(crate) fn changes(&self) -> u64 {
        self.c.total_changes()
    }

    /// The value of one setting of this connection, as text. For the tests
    /// that pin data.md R7.
    #[cfg(test)]
    pub(crate) fn setting(&self, name: &str) -> Result<String> {
        match self.query_one(&format!("PRAGMA {name}"), &[])? {
            Some(mut r) => Ok(match r.take(0)? {
                Val::Int(i) => i.to_string(),
                Val::Text(t) => t,
                Val::Null => String::new(),
            }),
            None => Ok(String::new()),
        }
    }

    /// Runs one statement that returns no rows. Returns the rows changed.
    pub(crate) fn exec(&self, sql: &str, params: &[Val]) -> Result<usize> {
        let mut st = self.c.prepare_cached(sql).map_err(map_err)?;
        for (i, v) in params.iter().enumerate() {
            st.raw_bind_parameter(i + 1, v).map_err(map_err)?;
        }
        st.raw_execute().map_err(map_err)
    }

    /// Runs one statement and returns every row.
    pub(crate) fn query(&self, sql: &str, params: &[Val]) -> Result<Vec<Row>> {
        let mut st = self.c.prepare_cached(sql).map_err(map_err)?;
        let n = st.column_count();
        for (i, v) in params.iter().enumerate() {
            st.raw_bind_parameter(i + 1, v).map_err(map_err)?;
        }
        let mut rows = st.raw_query();
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(map_err)? {
            let mut vals = Vec::with_capacity(n);
            for i in 0..n {
                vals.push(match r.get_ref(i).map_err(map_err)? {
                    ValueRef::Null => Val::Null,
                    ValueRef::Integer(v) => Val::Int(v),
                    ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Real(_) | ValueRef::Blob(_) => {
                        return Err(engine_err(format!(
                            "column {i}: a real or blob value, which the schema never stores"
                        )))
                    }
                });
            }
            out.push(Row { vals });
        }
        Ok(out)
    }

    /// Runs one statement and returns its first row, if any.
    pub(crate) fn query_one(&self, sql: &str, params: &[Val]) -> Result<Option<Row>> {
        Ok(self.query(sql, params)?.into_iter().next())
    }

    /// Runs one statement that returns one integer (0 for NULL or no row).
    pub(crate) fn query_i64(&self, sql: &str, params: &[Val]) -> Result<i64> {
        match self.query_one(sql, params)? {
            Some(mut r) => Ok(r.opt_i64(0)?.unwrap_or(0)),
            None => Ok(0),
        }
    }

    /// Runs several statements without parameters (migration files).
    pub(crate) fn exec_script(&self, sql: &str) -> Result<()> {
        self.c.execute_batch(sql).map_err(map_err)
    }

    /// Starts a write transaction and takes the write lock at once.
    pub(crate) fn begin_write(&self) -> Result<()> {
        self.c.execute_batch("BEGIN IMMEDIATE").map_err(map_err)
    }

    /// Starts a read transaction: every statement until `commit` sees one
    /// snapshot.
    pub(crate) fn begin_read(&self) -> Result<()> {
        self.c.execute_batch("BEGIN").map_err(map_err)
    }

    pub(crate) fn commit(&self) -> Result<()> {
        self.c.execute_batch("COMMIT").map_err(map_err)
    }

    /// Rolls back if a transaction is open. Never fails loudly: it runs on
    /// error paths.
    pub(crate) fn rollback(&self) {
        if !self.c.is_autocommit() {
            let _ = self.c.execute_batch("ROLLBACK");
        }
    }

    pub(crate) fn schema_version(&self) -> Result<i64> {
        self.query_i64("PRAGMA user_version", &[])
    }

    /// Transactional: inside a transaction it commits or rolls back with it.
    pub(crate) fn set_schema_version(&self, v: i64) -> Result<()> {
        self.c
            .execute_batch(&format!("PRAGMA user_version = {v}"))
            .map_err(map_err)
    }

    /// The engine's own page-level check. Empty means "ok".
    pub(crate) fn integrity_problems(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for mut r in self.query("PRAGMA integrity_check", &[])? {
            let line = r.text(0)?;
            if line != "ok" {
                out.push(format!("integrity_check: {line}"));
            }
        }
        for mut r in self.query("PRAGMA foreign_key_check", &[])? {
            let table = r.opt_text(0)?.unwrap_or_default();
            out.push(format!(
                "foreign_key_check: a row of {table} points nowhere"
            ));
        }
        Ok(out)
    }

    /// Size of the database as the engine sees it (no file is opened).
    pub(crate) fn size_bytes(&self) -> Result<i64> {
        let pages = self.query_i64("PRAGMA page_count", &[])?;
        let size = self.query_i64("PRAGMA page_size", &[])?;
        Ok(pages * size)
    }

    /// Moves the write-ahead log into the main file and empties it.
    pub(crate) fn checkpoint(&self) -> Result<()> {
        self.query("PRAGMA wal_checkpoint(TRUNCATE)", &[])?;
        Ok(())
    }

    /// Copies the whole database into a new file at `dest` as one snapshot
    /// (the online backup API, all pages in one step under one read
    /// transaction), then turns the copy into a plain single file with no
    /// `-wal` or `-shm` beside it. Other connections keep writing meanwhile.
    pub(crate) fn backup_to(&self, dest: &Path) -> Result<()> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut dst = Connection::open_with_flags(dest, flags).map_err(map_err)?;
        copy_all(&self.c, &mut dst)?;
        dst.close().map_err(|(_, e)| map_err(e))?;
        // The copied header says "write-ahead log". Reopen and switch the
        // copy to a rollback journal, so it is one self-contained file that
        // every tool can open read-only.
        let dst = Connection::open_with_flags(
            dest,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_err)?;
        dst.busy_timeout(BUSY_TIMEOUT).map_err(map_err)?;
        dst.execute_batch("PRAGMA synchronous = FULL;")
            .map_err(map_err)?;
        let mode: String = dst
            .pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))
            .map_err(map_err)?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(engine_err(format!(
                "the copy stayed in journal mode {mode:?}"
            )));
        }
        dst.close().map_err(|(_, e)| map_err(e))?;
        Ok(())
    }

    /// Replaces the whole content of this database with the content of the
    /// file at `src`, as one transaction of this connection.
    pub(crate) fn restore_from(&mut self, src: &Path) -> Result<()> {
        let from = Connection::open_with_flags(
            src,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_err)?;
        copy_all(&from, &mut self.c)
    }

    pub(crate) fn close(self) -> Result<()> {
        self.c.close().map_err(|(_, e)| map_err(e))
    }
}

fn copy_all(from: &Connection, to: &mut Connection) -> Result<()> {
    let backup = Backup::new(from, to).map_err(map_err)?;
    let deadline = Instant::now() + BACKUP_DEADLINE;
    loop {
        // -1: every page in one step, so the copy is one snapshot and is
        // never restarted by a concurrent write.
        match backup.step(-1).map_err(map_err)? {
            StepResult::Done => return Ok(()),
            StepResult::More => {}
            StepResult::Busy | StepResult::Locked => {
                if Instant::now() > deadline {
                    return Err(Error::Engine {
                        busy: true,
                        message: "backup: the source stayed locked".into(),
                    });
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // StepResult is non-exhaustive.
            _ => {
                return Err(engine_err("backup: unexpected step result".into()));
            }
        }
    }
}

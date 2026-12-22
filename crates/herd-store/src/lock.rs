//! The lock that makes a second read-write store impossible.
//!
//! SQLite lets a second process open the same file, so the store takes its
//! own exclusive lock before it opens the database and holds it for its
//! whole life.
//!
//! **What is locked: the directory that holds the database file.** A lock
//! guards an inode, not a name. A lock on a file beside the database is
//! lost as soon as someone removes that file: the holder keeps a lock on an
//! inode nobody can reach any more, and the next opener creates and locks a
//! new one. The directory cannot be removed without removing the database,
//! and renaming it keeps its inode. The database path is resolved first
//! (symbolic links followed), so every spelling of the path leads to the
//! same directory, and a database file with a second hard link is refused:
//! its other name could sit in a directory this lock does not cover.
//!
//! The lock is a BSD `flock`, not a POSIX `fcntl` record lock. A `fcntl`
//! lock belongs to the process and the kernel drops it as soon as the
//! process closes ANY descriptor on that file.
//! A `flock` lock belongs to the open file description:
//! opening and closing other descriptors on the directory (listing it, for
//! one) does not release it, and it ends when this descriptor is closed or
//! the process dies. `tests/lock.rs` proves both halves.
//!
//! `<database file>.lock` beside the database only holds the pid of the
//! holder, for the error message. It is not the lock: deleting it changes
//! nothing but the message.
//!
//! One property of `flock` to know: a child process shares the open file
//! description from `fork` (or `posix_spawn`) until `exec` closes it (the
//! descriptor is close-on-exec). On macOS the directory is opened
//! close-on-fork as well (`O_CLOFORK`), so no child ever shares it. Where the
//! system has no such flag (Linux), `acquire` allows for that moment; see
//! there.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// How long an open waits when the lock looks held but its holder is gone
/// (see `acquire`).
const TRANSIENT_WAIT: Duration = Duration::from_secs(1);

/// `O_CLOFORK` in macOS's `<sys/fcntl.h>` (the `libc` crate does not list
/// it). 0 where the system has none.
#[cfg(target_vendor = "apple")]
const O_CLOFORK: i32 = 0x0800_0000;
#[cfg(not(target_vendor = "apple"))]
const O_CLOFORK: i32 = 0;

/// Device and inode: what a path really is, whatever it is called.
type FileId = (u64, u64);

struct Held {
    dir: FileId,
    db_path: PathBuf,
}

/// The locks this process holds. A second open in the same process is
/// answered from here, at once; and the paths are the databases this
/// process must never open outside the engine (`live_databases`).
static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

#[derive(Debug)]
pub(crate) struct LockFile {
    // Held open for the life of the store; closing it releases the lock.
    _dir: File,
    /// The pid note. Not the lock.
    note: File,
    key: FileId,
    db_path: PathBuf,
}

/// The file that names the holder of a database's lock:
/// `<database file name>.lock` beside it. The lock itself is on the
/// directory.
pub fn lock_path(db_path: &Path) -> PathBuf {
    let mut name = db_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".lock");
    db_path.with_file_name(name)
}

fn held() -> std::sync::MutexGuard<'static, Vec<Held>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The databases this process holds open (resolved paths). Nothing but the
/// engine may open these files or the files beside them.
pub(crate) fn live_databases() -> Vec<PathBuf> {
    held().iter().map(|h| h.db_path.clone()).collect()
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// The one real path of a database file: symbolic links followed, in the
/// file name too. For a file that does not exist yet, the real path of its
/// directory plus the name.
pub(crate) fn resolve_db_path(path: &Path) -> Result<PathBuf> {
    let bad = |why: String| Error::invalid("database path", format!("{}: {why}", path.display()));
    let Some(name) = path.file_name() else {
        return Err(bad("no file name".into()));
    };
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            // A symbolic link that points nowhere fails here: the store
            // would create a file wherever the link says.
            let real = path.canonicalize().map_err(|e| bad(e.to_string()))?;
            let meta = std::fs::metadata(&real).map_err(|e| bad(e.to_string()))?;
            if !meta.is_file() {
                return Err(bad("not a file".into()));
            }
            Ok(real)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let dir = parent_of(path)
                .canonicalize()
                .map_err(|e| Error::io(format!("directory of {}", path.display()), e))?;
            Ok(dir.join(name))
        }
        Err(e) => Err(Error::io(format!("look at {}", path.display()), e)),
    }
}

/// A database file must have one name. With a second hard link the same
/// database can be reached through a directory the lock does not cover,
/// and the engine would keep a separate write-ahead log beside each name.
fn refuse_hard_links(db_path: &Path) -> Result<()> {
    match std::fs::metadata(db_path) {
        Ok(meta) if meta.nlink() > 1 => Err(Error::invalid(
            "database path",
            format!(
                "{} has {} hard links; a store needs the only name of its file",
                db_path.display(),
                meta.nlink()
            ),
        )),
        _ => Ok(()),
    }
}

pub(crate) fn process_exists(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing; it only asks whether the pid exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

impl LockFile {
    /// Takes the lock of the database at `db_path`, or fails naming the
    /// holder's pid. The path is resolved first; `db_path()` gives the
    /// resolved one, and that is the path to open.
    ///
    /// Against a live holder in another process this fails at once. One
    /// case waits up to a second first: the lock is taken, but the pid
    /// beside it is this process, a process that no longer exists, or
    /// missing. Then the real holder is gone and what still holds the lock
    /// is a child process between `fork` and `exec`, which inherited the
    /// descriptor for a moment (it is close-on-exec). That ends by itself.
    pub(crate) fn acquire(db_path: &Path) -> Result<LockFile> {
        let shown = lock_path(db_path);
        let db_path = resolve_db_path(db_path)?;
        let dir_path = parent_of(&db_path).to_path_buf();
        let note_path = lock_path(&db_path);
        let me = std::process::id();
        // std opens with O_CLOEXEC, so a child process started with exec
        // does not keep the descriptor (and with it the lock). On macOS it is
        // also close-on-fork, so a child never gets it at all.
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(O_CLOFORK)
            .open(&dir_path)
            .map_err(|e| Error::io(format!("open directory {}", dir_path.display()), e))?;
        let id_of = |m: std::fs::Metadata| (m.dev(), m.ino());
        let key = dir
            .metadata()
            .map(id_of)
            .map_err(|e| Error::io(format!("look at {}", dir_path.display()), e))?;
        if held().iter().any(|h| h.dir == key) {
            return Err(Error::AlreadyOpen {
                pid: Some(me),
                lock_path: shown,
            });
        }
        let started = Instant::now();
        loop {
            // SAFETY: `dir` is an open descriptor owned by this function.
            let rc = unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(Error::io(format!("lock {}", dir_path.display()), err));
            }
            let holder = read_holder(&note_path);
            let holder_gone = match holder {
                // The holder is just writing its pid, never did, closed
                // cleanly (that empties the note), or the note was deleted.
                None => true,
                Some(pid) => pid == me || !process_exists(pid),
            };
            if !holder_gone || started.elapsed() >= TRANSIENT_WAIT {
                return Err(Error::AlreadyOpen {
                    pid: holder,
                    lock_path: shown,
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // The descriptor that is locked must still be the directory at the
        // path: a directory swapped in between the open and the lock would
        // leave this process holding a lock nobody else will ever ask for.
        let now_there = std::fs::metadata(&dir_path)
            .map(id_of)
            .map_err(|e| Error::io(format!("look at {}", dir_path.display()), e))?;
        if now_there != key {
            return Err(Error::Io {
                what: format!("lock {}", dir_path.display()),
                message: "the directory was replaced while it was being locked".into(),
            });
        }
        refuse_hard_links(&db_path)?;

        let io = |e| Error::io(format!("write {}", note_path.display()), e);
        let mut note = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&note_path)
            .map_err(io)?;
        note.set_len(0).map_err(io)?;
        note.seek(SeekFrom::Start(0)).map_err(io)?;
        note.write_all(format!("{me}\n").as_bytes()).map_err(io)?;
        note.sync_all().map_err(io)?;
        held().push(Held {
            dir: key,
            db_path: db_path.clone(),
        });
        Ok(LockFile {
            _dir: dir,
            note,
            key,
            db_path,
        })
    }

    /// The resolved path of the database this lock is for.
    pub(crate) fn db_path(&self) -> &Path {
        &self.db_path
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        held().retain(|h| h.dir != self.key);
        // A clean close leaves no pid behind; only a killed holder does.
        let _ = self.note.set_len(0);
        // The directory descriptor closes right after this, which releases
        // the lock.
    }
}

/// Reads the pid the holder wrote.
fn read_holder(note_path: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(note_path).ok()?.read_to_string(&mut text).ok()?;
    text.trim().parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_in_the_same_process_fails_and_names_the_pid() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        let first = LockFile::acquire(&db).unwrap();
        match LockFile::acquire(&db) {
            Err(Error::AlreadyOpen { pid, lock_path }) => {
                assert_eq!(pid, Some(std::process::id()));
                assert_eq!(lock_path, dir.path().join("herd.db.lock"));
            }
            other => panic!("expected AlreadyOpen, got {other:?}"),
        }
        assert!(live_databases().contains(&first.db_path().to_path_buf()));
        let resolved = first.db_path().to_path_buf();
        drop(first);
        assert!(!live_databases().contains(&resolved));
        // A clean close leaves no pid in the note.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("herd.db.lock")).unwrap(),
            ""
        );
        // Released when the holder closes its descriptor.
        LockFile::acquire(&db).unwrap();
    }

    #[test]
    fn lock_path_sits_beside_the_database() {
        assert_eq!(
            lock_path(Path::new("/home/user/.herd/state/herd.db")),
            Path::new("/home/user/.herd/state/herd.db.lock")
        );
    }

    #[test]
    fn the_path_is_resolved_and_a_dangling_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        // A file that does not exist yet: the directory is resolved.
        assert_eq!(
            resolve_db_path(&dir.path().join("herd.db")).unwrap(),
            real.join("herd.db")
        );
        std::fs::write(real.join("herd.db"), b"").unwrap();
        std::os::unix::fs::symlink(real.join("herd.db"), real.join("alias.db")).unwrap();
        assert_eq!(
            resolve_db_path(&real.join("alias.db")).unwrap(),
            real.join("herd.db")
        );
        std::os::unix::fs::symlink(real.join("nowhere.db"), real.join("dangling.db")).unwrap();
        assert!(matches!(
            resolve_db_path(&real.join("dangling.db")),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(resolve_db_path(&real), Err(Error::Invalid { .. })));
    }
}

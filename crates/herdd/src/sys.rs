//! The few system helpers herdd needs: lock files (`std`'s `File::try_lock`, an exclusive
//! `flock` on Unix), private directories, a constant-time compare and accept backoff.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

/// Equal bytes, in time that depends only on the lengths.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Sleeps after a failed `accept` (EMFILE and the like), doubling up to one second.
#[derive(Default)]
pub(crate) struct AcceptBackoff(u32);

impl AcceptBackoff {
    pub(crate) fn reset(&mut self) {
        self.0 = 0;
    }
    pub(crate) async fn wait(&mut self) {
        let ms = (10u64 << self.0.min(7)).min(1000);
        self.0 = self.0.saturating_add(1);
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// Creates a directory (and its parents) and sets it to 0700.
pub(crate) fn mkdir_private(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

pub(crate) enum LockError {
    Held(Option<u32>),
    Io(io::Error),
}

/// An exclusive `flock` held while the value lives.
///
/// A `flock` belongs to the open file description, and every child process gets a copy of
/// the descriptor table when it is made. A `std::process::Command` started on another thread
/// (with `fork` or `posix_spawn`) therefore holds this lock from the moment it is made until
/// `exec` closes the descriptor (close-on-exec), which can outlast [`LockFile::release`]: a
/// herdd that starts again at once, in the same process, found the lock still held with no
/// pid in the file (`Locked { pid: None }`). On macOS the file is opened close-on-fork as
/// well (`O_CLOFORK`, which `posix_spawn` honours too), so no child ever gets the lock. Linux
/// has no close-on-fork flag; there the moment remains.
pub(crate) struct LockFile {
    file: File,
}

/// `O_CLOFORK` in macOS's `<sys/fcntl.h>` (the `libc` crate does not list it): the
/// descriptor is close-on-fork from the moment it is opened. 0 where the system has none.
#[cfg(target_vendor = "apple")]
const O_CLOFORK: i32 = 0x0800_0000;
#[cfg(not(target_vendor = "apple"))]
const O_CLOFORK: i32 = 0;

fn try_flock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl LockFile {
    /// Takes the lock and writes this process's pid into the file.
    pub(crate) fn take(path: &Path) -> Result<LockFile, LockError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(O_CLOFORK)
            .open(path)
            .map_err(LockError::Io)?;
        match try_flock(&file) {
            Ok(true) => {}
            Ok(false) => {
                let mut s = String::new();
                let _ = file.read_to_string(&mut s);
                return Err(LockError::Held(s.trim().parse().ok()));
            }
            Err(e) => return Err(LockError::Io(e)),
        }
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
        Ok(LockFile { file })
    }

    /// Takes the lock without writing anything; None when another process holds it.
    pub(crate) fn try_take(path: &Path) -> io::Result<Option<LockFile>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(O_CLOFORK)
            .open(path)?;
        if try_flock(&file)? {
            Ok(Some(LockFile { file }))
        } else {
            Ok(None)
        }
    }

    /// Releases the lock: empties the pid and closes the file.
    pub(crate) fn release(self) {
        let _ = self.file.set_len(0);
        drop(self.file);
    }
}

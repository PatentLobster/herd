//! The name rules, and the only code that opens or changes files inside the store.
//!
//! Every store access walks from an open handle on the root with `openat`, one name at a time,
//! each with `O_NOFOLLOW`. No path string is joined to the root and
//! resolved, so a symbolic link below the root is a refusal wherever it points, and swapping a
//! folder for a link between two steps gains nothing.

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// v1's slug rule: lower case, every run of other characters becomes `-`, trimmed, cut at
/// 60, empty becomes `untitled`.
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out.truncate(60);
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

/// The create rule: `[a-z0-9][a-z0-9-]{0,59}`. For `new` and `add`.
pub fn is_create_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 60
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The read rule for a category or a slug: `[A-Za-z0-9_][A-Za-z0-9_.-]{0,254}`.
pub fn is_read_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 255
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(c))
}

/// The rule for every path part below an artifact folder: not `.` or `..`, no leading dot, no
/// `/`, `\`, NUL or other control character, at most 255 bytes.
pub fn is_part_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 255
        && b[0] != b'.'
        && b.iter().all(|c| *c != b'/' && *c != b'\\' && *c >= 0x20 && *c != 0x7f)
}

/// Why a store path was not opened.
#[derive(Debug)]
pub enum Refusal {
    NotFound,
    /// A symbolic link is in the way.
    Symlink,
    /// Neither a regular file nor a folder (or not the kind that was asked for).
    NotRegular,
    /// A name that fails the rule for path parts.
    BadName,
    Io(io::Error),
}

impl Refusal {
    pub fn is_not_found(&self) -> bool {
        matches!(self, Refusal::NotFound)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

/// What `fstat` or `fstatat` said, without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub kind: Kind,
    pub size: u64,
    pub mtime_ns: i128,
    pub ino: u64,
    /// Names this file has; above one for a hard link.
    pub nlink: u64,
}

// `ino_t` and `off_t` differ between systems; the casts are no-ops on some.
#[allow(clippy::unnecessary_cast)]
fn to_stat(st: &libc::stat) -> Stat {
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => Kind::File,
        libc::S_IFDIR => Kind::Dir,
        libc::S_IFLNK => Kind::Symlink,
        _ => Kind::Other,
    };
    Stat {
        kind,
        size: st.st_size.max(0) as u64,
        mtime_ns: i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec),
        ino: st.st_ino as u64,
        nlink: st.st_nlink as u64,
    }
}

fn cname(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in a name"))
}

/// What `open_beneath` should find at the end of the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    File,
    Dir,
    /// A regular file or a folder; the server decides what to do with each.
    Any,
}

pub enum Opened {
    File(File),
    Dir(Dir),
}

/// An open folder. Everything below it is reached through this handle.
#[derive(Debug)]
pub struct Dir {
    fd: OwnedFd,
}

impl Dir {
    /// Open a folder by path. Links in the path are followed: this is for the store root (which
    /// is resolved once at start) and the state folder, never for anything below them.
    pub fn open_path(path: &Path) -> io::Result<Dir> {
        Self::open_path_flags(path, 0)
    }

    /// Open a folder by path and refuse when the last part is a symbolic link.
    pub fn open_path_nofollow(path: &Path) -> io::Result<Dir> {
        Self::open_path_flags(path, libc::O_NOFOLLOW)
    }

    fn open_path_flags(path: &Path, extra: libc::c_int) -> io::Result<Dir> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in a path"))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | extra;
        // SAFETY: `c` is a valid C string; the result is checked before use.
        let fd = unsafe { libc::open(c.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by `open` and is owned by nobody else.
        Ok(Dir { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }

    fn openat(&self, name: &str, flags: libc::c_int, mode: libc::c_uint) -> io::Result<OwnedFd> {
        let c = cname(name)?;
        // SAFETY: valid descriptor and C string; the result is checked before use.
        let fd = unsafe { libc::openat(self.fd.as_raw_fd(), c.as_ptr(), flags | libc::O_CLOEXEC, mode) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by `openat` and is owned by nobody else.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Why opening `name` failed, as a refusal. Only used to word the answer.
    fn refusal(&self, name: &str, err: io::Error) -> Refusal {
        match self.stat(name) {
            Ok(None) => Refusal::NotFound,
            Ok(Some(st)) if st.kind == Kind::Symlink => Refusal::Symlink,
            _ => match err.raw_os_error() {
                Some(libc::ENOENT) => Refusal::NotFound,
                Some(libc::ELOOP) | Some(libc::EMLINK) => Refusal::Symlink,
                Some(libc::ENOTDIR) => Refusal::NotRegular,
                _ => Refusal::Io(err),
            },
        }
    }

    /// The folder `name` directly inside this one. A symbolic link is refused.
    pub fn open_dir(&self, name: &str) -> Result<Dir, Refusal> {
        if !is_plain_name(name) {
            return Err(Refusal::BadName);
        }
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
        match self.openat(name, flags, 0) {
            Ok(fd) => Ok(Dir { fd }),
            Err(e) => Err(self.refusal(name, e)),
        }
    }

    /// The regular file `name` directly inside this one. A link, a folder, a pipe or a device is
    /// refused.
    pub fn open_file(&self, name: &str) -> Result<File, Refusal> {
        match self.open_any(name)? {
            Opened::File(f) => Ok(f),
            Opened::Dir(_) => Err(Refusal::NotRegular),
        }
    }

    /// A regular file or a folder named `name`, whichever is there.
    pub fn open_any(&self, name: &str) -> Result<Opened, Refusal> {
        if !is_plain_name(name) {
            return Err(Refusal::BadName);
        }
        // O_NONBLOCK: opening a pipe someone planted must not hang the caller.
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let fd = match self.openat(name, flags, 0) {
            Ok(fd) => fd,
            Err(e) => return Err(self.refusal(name, e)),
        };
        match fstat(&fd).map_err(Refusal::Io)?.kind {
            Kind::File => Ok(Opened::File(File::from(fd))),
            Kind::Dir => Ok(Opened::Dir(Dir { fd })),
            _ => Err(Refusal::NotRegular),
        }
    }

    /// `fstatat` without following a link. `None` when nothing has that name.
    pub fn stat(&self, name: &str) -> io::Result<Option<Stat>> {
        let c = cname(name)?;
        // SAFETY: an all-zero `stat` is a valid value to be overwritten.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid descriptor, C string and out pointer.
        let r = unsafe { libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if r == 0 {
            return Ok(Some(to_stat(&st)));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(err)
        }
    }

    /// Names in this folder, sorted, without `.` and `..`. Names that are not UTF-8 are left
    /// out: no request and no command can name them.
    pub fn names(&self) -> io::Result<Vec<String>> {
        // A fresh descriptor, because `fdopendir` takes ownership and moves the read position.
        let fd = self.openat(".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        // SAFETY: `fd` is a valid folder descriptor; on success the stream owns it.
        let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(fd);
        let mut out = Vec::new();
        loop {
            // SAFETY: `stream` is a valid open stream.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `d_name` is a NUL-terminated string inside the entry `readdir` returned.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if let Ok(s) = name.to_str() {
                if s != "." && s != ".." {
                    out.push(s.to_string());
                }
            }
        }
        // SAFETY: `stream` is valid and is closed exactly once.
        unsafe { libc::closedir(stream) };
        out.sort();
        Ok(out)
    }

    /// Make the folder `name`. One that is already there is fine; what it is gets checked by the
    /// `open_dir` that follows.
    pub fn mkdir(&self, name: &str) -> io::Result<()> {
        let c = cname(name)?;
        // SAFETY: valid descriptor and C string.
        if unsafe { libc::mkdirat(self.fd.as_raw_fd(), c.as_ptr(), 0o755) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EEXIST) {
            Ok(())
        } else {
            Err(err)
        }
    }

    /// Create the file `name`, which must not exist (`O_EXCL`), for writing.
    pub fn create_new(&self, name: &str) -> io::Result<File> {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        Ok(File::from(self.openat(name, flags, 0o644)?))
    }

    /// Rename `from` in this folder to `to` in `target`. One step inside one file system.
    pub fn rename(&self, from: &str, target: &Dir, to: &str) -> io::Result<()> {
        let (a, b) = (cname(from)?, cname(to)?);
        // SAFETY: valid descriptors and C strings.
        let r = unsafe { libc::renameat(self.fd.as_raw_fd(), a.as_ptr(), target.fd.as_raw_fd(), b.as_ptr()) };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Unlink one file by name. Never a folder: `unlinkat` without `AT_REMOVEDIR` refuses one.
    pub fn unlink_file(&self, name: &str) -> io::Result<()> {
        let c = cname(name)?;
        // SAFETY: valid descriptor and C string.
        if unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn sync(&self) {
        // SAFETY: valid descriptor. A failure to sync a folder is not reported.
        unsafe { libc::fsync(self.fd.as_raw_fd()) };
    }
}

/// A single path part: no separator, not `.` or `..`, no NUL.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.bytes().any(|b| b == b'/' || b == 0)
}

pub fn fstat(fd: &impl AsRawFd) -> io::Result<Stat> {
    // SAFETY: an all-zero `stat` is a valid value to be overwritten.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor and out pointer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0 {
        Ok(to_stat(&st))
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Open `parts` below `root`, one `openat` with `O_NOFOLLOW` per part.
/// Every part must pass the rule for path parts; the caller checks the category and the slug
/// against the read rule before it gets here.
pub fn open_beneath(root: &Dir, parts: &[&str], want: Want) -> Result<Opened, Refusal> {
    let Some((last, folders)) = parts.split_last() else {
        return Err(Refusal::BadName);
    };
    if !parts.iter().all(|p| is_part_name(p)) {
        return Err(Refusal::BadName);
    }
    let mut owned: Option<Dir> = None;
    for name in folders {
        let next = owned.as_ref().unwrap_or(root).open_dir(name)?;
        owned = Some(next);
    }
    let dir = owned.as_ref().unwrap_or(root);
    match want {
        Want::Dir => dir.open_dir(last).map(Opened::Dir),
        Want::File => dir.open_file(last).map(Opened::File),
        Want::Any => dir.open_any(last),
    }
}

/// Lexical clean-up of an absolute path: `.` dropped, `..` removes the part before it.
pub fn normalize(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The parts of `path` below `base`, when it is below it and every part is UTF-8.
pub fn parts_below(path: &Path, base: &Path) -> Option<Vec<String>> {
    let rest = path.strip_prefix(base).ok()?;
    rest.components().map(|c| OsStr::to_str(c.as_os_str()).map(str::to_string)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn n4_slug_rule() {
        assert_eq!(slugify("Widget Review"), "widget-review");
        assert_eq!(slugify("  --A__b..C!!  "), "a-b-c");
        assert_eq!(slugify("!!!"), "untitled");
        assert_eq!(slugify(""), "untitled");
        assert_eq!(slugify("../../etc"), "etc");
        assert_eq!(slugify("Größe"), "gr-e");
        assert_eq!(slugify(&"a".repeat(80)).len(), 60);
        // v1 cuts after trimming, so a cut may end on a dash.
        let cut = slugify(&format!("{}-b", "a".repeat(59)));
        assert_eq!(cut, format!("{}-", "a".repeat(59)));
        assert!(is_create_name(&cut));
    }

    #[test]
    fn create_rule() {
        for ok in ["a", "plans", "x-1", "0day", &"a".repeat(60)] {
            assert!(is_create_name(ok), "{ok}");
        }
        for bad in ["", "-a", "A", "a_b", "a.b", "..", "a/b", "/abs", &"a".repeat(61), "é"] {
            assert!(!is_create_name(bad), "{bad}");
        }
    }

    #[test]
    fn read_rule() {
        for ok in ["a", "Plans", "_x", "v1.2", "A-b_c.d", &"a".repeat(255)] {
            assert!(is_read_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".git", "-a", "a/b", "a b", "a\\b", "a\0b", &"a".repeat(256)] {
            assert!(!is_read_name(bad), "{bad}");
        }
    }

    #[test]
    fn part_rule() {
        for ok in ["index.html", "my file.png", "a..b", "ünï"] {
            assert!(is_part_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".hidden", "a/b", "a\\b", "a\0b", "a\nb", "a\rb", "a\x7fb"] {
            assert!(!is_part_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn normalize_is_lexical() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(normalize(Path::new("/a/../../b")), Path::new("/b"));
        assert_eq!(parts_below(Path::new("/r/a/b"), Path::new("/r")).unwrap(), vec!["a", "b"]);
        assert!(parts_below(Path::new("/x/a"), Path::new("/r")).is_none());
    }
}

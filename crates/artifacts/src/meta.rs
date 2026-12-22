//! `meta.json`: read (v1 files and new ones), change known keys, write atomically under a lock.

use crate::error::{Code, Error, Result};
use crate::paths::{fstat, Dir, Refusal, Stat};
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

pub const FILE: &str = "meta.json";

/// A JSON object whose keys keep their order.
pub type Object = serde_json::Map<String, Value>;

/// Why a `meta.json` was not used.
#[derive(Debug)]
pub enum Unreadable {
    Missing,
    /// A link, a folder, a pipe: not a regular file.
    Refused(Refusal),
    TooLarge(u64),
    NotJson(String),
    NotObject,
    Io(std::io::Error),
}

impl Unreadable {
    pub fn reason(&self) -> String {
        match self {
            Unreadable::Missing => "no meta.json".into(),
            Unreadable::Refused(Refusal::Symlink) => "meta.json is a symbolic link".into(),
            Unreadable::Refused(_) => "meta.json is not a regular file".into(),
            Unreadable::TooLarge(n) => format!("meta.json is {n} bytes, over limits.meta_bytes"),
            Unreadable::NotJson(e) => format!("meta.json is not JSON: {e}"),
            Unreadable::NotObject => "meta.json is not a JSON object".into(),
            Unreadable::Io(e) => format!("meta.json: {e}"),
        }
    }

    /// The error for a command that needs this file.
    pub fn into_error(self, path: &str) -> Error {
        match self {
            Unreadable::Missing => Error::new(Code::NotFound, format!("not an artifact folder: {path} (no meta.json)")),
            Unreadable::Refused(Refusal::Symlink) => {
                Error::new(Code::Symlink, format!("{path}/meta.json is a symbolic link; links are never followed"))
            }
            other => Error::new(Code::Io, format!("{path}: {}", other.reason()))
                .hint("the file was left as it is; repair or remove it by hand"),
        }
    }
}

/// Open and stat `meta.json` in `dir` without reading it.
pub fn open(dir: &Dir) -> std::result::Result<(File, Stat), Unreadable> {
    let file = match dir.open_file(FILE) {
        Ok(f) => f,
        Err(Refusal::NotFound) => return Err(Unreadable::Missing),
        Err(Refusal::Io(e)) => return Err(Unreadable::Io(e)),
        Err(other) => return Err(Unreadable::Refused(other)),
    };
    let stat = fstat(&file).map_err(Unreadable::Io)?;
    Ok((file, stat))
}

/// Parse an open `meta.json` of at most `limit` bytes.
pub fn parse(file: File, stat: &Stat, limit: u64) -> std::result::Result<Object, Unreadable> {
    if stat.size > limit {
        return Err(Unreadable::TooLarge(stat.size));
    }
    let mut text = Vec::new();
    file.take(limit + 1).read_to_end(&mut text).map_err(Unreadable::Io)?;
    if text.len() as u64 > limit {
        return Err(Unreadable::TooLarge(text.len() as u64));
    }
    match serde_json::from_slice::<Value>(&text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(Unreadable::NotObject),
        Err(e) => Err(Unreadable::NotJson(e.to_string())),
    }
}

pub fn read(dir: &Dir, limit: u64) -> std::result::Result<Object, Unreadable> {
    let (file, stat) = open(dir)?;
    parse(file, &stat, limit)
}

/// The bytes v1 wrote: indent 2, non-ASCII kept, one trailing newline.
pub fn render(meta: &Object) -> Vec<u8> {
    let mut out = serde_json::to_vec_pretty(meta).unwrap_or_default();
    out.push(b'\n');
    out
}

/// Write `name` in `dir` through a temporary file in the same folder: create with `O_EXCL`,
/// `fsync`, rename. A link planted at `name` is replaced, never written through.
pub fn write_atomic(dir: &Dir, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let rand = crate::util::hex(&crate::util::random_bytes::<6>()?);
    let tmp = format!(".{name}.{}.{rand}.tmp", std::process::id());
    let mut file = dir.create_new(&tmp)?;
    let done = file.write_all(bytes).and_then(|()| file.sync_all()).and_then(|()| dir.rename(&tmp, dir, name));
    if done.is_err() {
        let _ = dir.unlink_file(&tmp);
    }
    dir.sync();
    done
}

pub fn write(dir: &Dir, meta: &Object) -> std::io::Result<()> {
    write_atomic(dir, FILE, &render(meta))
}

/// An exclusive lock on one artifact, held until dropped.
#[derive(Debug)]
pub struct Lock {
    _file: File,
}

/// Take `STATE/locks/<name>.lock`, waiting at most `wait`; then exit 7 (`locked`).
pub fn lock(state: &Path, name: &str, wait: Duration) -> Result<Lock> {
    let dir = state.join("locks");
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(format!("cannot create {}", dir.display()), &e))?;
    let path = dir.join(format!("{name}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| Error::io(format!("cannot open {}", path.display()), &e))?;
    let start = Instant::now();
    loop {
        // SAFETY: a valid open descriptor; the lock is released when the file is closed.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) && err.kind() != std::io::ErrorKind::Interrupted {
            return Err(Error::io(format!("cannot lock {}", path.display()), &err));
        }
        if start.elapsed() >= wait {
            return Err(Error::new(Code::Locked, format!("another command holds the lock for {name}"))
                .hint("try again in a moment"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A string value of the object, when the key holds one.
pub fn text<'a>(meta: &'a Object, key: &str) -> Option<&'a str> {
    meta.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m8_m9_round_trip_keeps_unknown_keys_order_and_bytes() {
        // What v1 writes: json.dumps(meta, indent=2, ensure_ascii=False) + '\n'.
        let v1 = concat!(
            "{\n",
            "  \"title\": \"Größe “quoted” \\\"x\\\" \\\\ \\n\",\n",
            "  \"description\": \"\",\n",
            "  \"zzz_unknown\": {\n",
            "    \"b\": 1,\n",
            "    \"a\": [\n",
            "      1.50,\n",
            "      12345678901234567890123\n",
            "    ]\n",
            "  },\n",
            "  \"category\": \"reviews\",\n",
            "  \"claude_url\": null,\n",
            "  \"imported\": true,\n",
            "  \"session\": null,\n",
            "  \"sessions\": [],\n",
            "  \"links\": {}\n",
            "}\n"
        );
        let Value::Object(meta) = serde_json::from_str::<Value>(v1).unwrap() else { panic!() };
        assert_eq!(String::from_utf8(render(&meta)).unwrap(), v1);
        let keys: Vec<&String> = meta.keys().collect();
        assert_eq!(keys[2], "zzz_unknown");
        assert_eq!(keys[5], "imported");
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temporary_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Dir::open_path(tmp.path()).unwrap();
        write_atomic(&dir, "meta.json", b"one").unwrap();
        write_atomic(&dir, "meta.json", b"two").unwrap();
        assert_eq!(std::fs::read(tmp.path().join("meta.json")).unwrap(), b"two");
        assert_eq!(dir.names().unwrap(), vec!["meta.json"]);
    }

    #[test]
    fn a_held_lock_is_exit_7_after_the_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let first = lock(tmp.path(), "a__b", Duration::from_millis(50)).unwrap();
        let err = lock(tmp.path(), "a__b", Duration::from_millis(80)).unwrap_err();
        assert_eq!((err.code, err.code.exit()), (Code::Locked, 7));
        drop(first);
        lock(tmp.path(), "a__b", Duration::from_millis(50)).unwrap();
    }
}

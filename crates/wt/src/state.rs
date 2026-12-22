//! The state folder: `log.jsonl`, promoted markers and per-repo locks.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::error::{Code, Error, Result};
use crate::repo::Repo;

/// Seconds since the epoch.
pub fn epoch(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Local time with its zone offset: `2026-01-02T03:04:05+01:00` (v1 wrote no zone).
pub fn local_iso(secs: i64) -> String {
    let t: libc::time_t = secs as libc::time_t;
    // SAFETY: `tm` is plain data and localtime_r fills it from a valid time_t.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    let off = tm.tm_gmtoff;
    let sign = if off < 0 { '-' } else { '+' };
    let off = off.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        sign,
        off / 3600,
        (off % 3600) / 60
    )
}

/// UTC time in a form that is safe inside a ref name: `20260102T030405Z`.
pub fn utc_compact(secs: i64) -> String {
    let t: libc::time_t = secs as libc::time_t;
    // SAFETY: `tm` is plain data and gmtime_r fills it from a valid time_t.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        tm
    };
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// The promoted marker of a repo: which branch `wt promote` put into the parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promoted {
    pub branch: String,
    pub worktree: Option<String>,
    /// The default branch the parent was on. v1 files have it; it may be missing.
    pub main: Option<String>,
    /// The stash commit `--carry` brought along, if any.
    pub stash: Option<String>,
}

/// What the marker file of a repo says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    None,
    Mine(Promoted),
    /// The file names another repo path with the same folder name.
    Other(String),
    /// The file exists and cannot be read as a marker.
    Corrupt,
}

#[derive(Debug, Clone)]
pub struct State {
    pub dir: PathBuf,
    pub actor: String,
}

/// Held while a mutating command works on one repo. Released when dropped.
#[derive(Debug)]
pub struct RepoLock {
    _file: File,
}

fn fnv1a(text: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl State {
    pub fn new(dir: &Path, actor: &str) -> State {
        State {
            dir: dir.to_path_buf(),
            actor: actor.to_string(),
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("log.jsonl")
    }

    /// Append one event. v1 fields stay (`at`, `event`, then the event's own fields); `v` and
    /// `actor` are new.
    pub fn log(&self, event: &str, fields: &[(&str, Value)]) -> Result<()> {
        let mut m = Map::new();
        m.insert(
            "at".into(),
            Value::String(local_iso(epoch(SystemTime::now()))),
        );
        m.insert("event".into(), Value::String(event.to_string()));
        for (k, v) in fields {
            m.insert((*k).to_string(), v.clone());
        }
        m.insert("actor".into(), Value::String(self.actor.clone()));
        m.insert("v".into(), Value::from(2));
        let line = format!("{}\n", Value::Object(m));
        let io = |e: std::io::Error| {
            Error::new(
                Code::Failed,
                format!("cannot write {}: {e}", self.log_path().display()),
            )
        };
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .map_err(io)?;
        f.write_all(line.as_bytes()).map_err(io)
    }

    pub fn marker_path(&self, repo: &Repo) -> PathBuf {
        self.dir.join(format!("promoted-{}.json", repo.name))
    }

    /// Read the marker file and say whose it is.
    pub fn marker(&self, repo: &Repo) -> Marker {
        let text = match std::fs::read_to_string(self.marker_path(repo)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Marker::None,
            Err(_) => return Marker::Corrupt,
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            return Marker::Corrupt;
        };
        if let Some(p) = v.get("repo_path").and_then(Value::as_str) {
            if crate::paths::canon(Path::new(p)) != crate::paths::canon(&repo.path) {
                return Marker::Other(p.to_string());
            }
        }
        let Some(branch) = v.get("branch").and_then(Value::as_str) else {
            return Marker::Corrupt;
        };
        let text_of = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        Marker::Mine(Promoted {
            branch: branch.to_string(),
            worktree: text_of("worktree"),
            main: text_of("main"),
            stash: text_of("stash"),
        })
    }

    /// The marker `promoted-<repo folder name>.json`, when it exists and belongs to this repo.
    /// A marker that names another repo path or cannot be read is ignored.
    pub fn promoted(&self, repo: &Repo) -> Option<Promoted> {
        match self.marker(repo) {
            Marker::Mine(p) => Some(p),
            _ => None,
        }
    }

    fn io_error(&self, what: &str, path: &Path, e: std::io::Error) -> Error {
        Error::new(
            Code::Failed,
            format!("cannot {what} {}: {e}", path.display()),
        )
    }

    /// Write the marker: the v1 fields (`branch`, `worktree`, `main`, `at`) plus `repo_path`
    /// and `stash`.
    pub fn write_marker(&self, repo: &Repo, p: &Promoted) -> Result<()> {
        let path = self.marker_path(repo);
        std::fs::create_dir_all(&self.dir).map_err(|e| self.io_error("create", &self.dir, e))?;
        let v = serde_json::json!({
            "branch": p.branch,
            "worktree": p.worktree,
            "main": p.main,
            "at": local_iso(epoch(SystemTime::now())),
            "repo_path": repo.path,
            "stash": p.stash,
        });
        let text = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
        std::fs::write(&path, format!("{text}\n")).map_err(|e| self.io_error("write", &path, e))
    }

    /// Delete one file that `wt` itself keeps in the state folder (a marker, a scratch index).
    /// This is the only place where `wt` deletes a file, and it refuses any path that is not a
    /// plain file directly inside the state folder or its `tmp` folder.
    pub fn remove_own_file(&self, path: &Path) -> Result<()> {
        let parent_ok = path
            .parent()
            .map(|d| d == self.dir || d == self.dir.join("tmp"))
            .unwrap_or(false);
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(self.io_error("read", path, e)),
        };
        if !parent_ok || !meta.file_type().is_file() {
            return Err(Error::new(
                Code::OutsideRoots,
                format!("{} is not a state file of wt", path.display()),
            ));
        }
        std::fs::remove_file(path).map_err(|e| self.io_error("delete", path, e))
    }

    pub fn remove_marker(&self, repo: &Repo) -> Result<()> {
        self.remove_own_file(&self.marker_path(repo))
    }

    /// A scratch file path under `<state>/tmp`. The folder is created.
    pub fn scratch(&self, name: &str) -> Result<PathBuf> {
        let dir = self.dir.join("tmp");
        std::fs::create_dir_all(&dir).map_err(|e| self.io_error("create", &dir, e))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        Ok(dir.join(format!("{name}-{}-{nanos}", std::process::id())))
    }

    /// Take the advisory lock of one repo, waiting up to `wait`. Busy after that is a conflict
    /// (exit 7).
    pub fn lock_repo(&self, repo: &Repo, wait: Duration) -> Result<RepoLock> {
        let dir = self.dir.join("locks");
        let io = |e: std::io::Error| {
            Error::new(
                Code::Failed,
                format!("cannot use the lock folder {}: {e}", dir.display()),
            )
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        let safe: String = repo
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!(
            "{safe}-{:016x}.lock",
            fnv1a(&repo.path.to_string_lossy())
        ));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(io)?;
        let started = Instant::now();
        loop {
            // SAFETY: flock on a file descriptor this function owns.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(RepoLock { _file: file });
            }
            if started.elapsed() >= wait {
                return Err(Error::new(
                    Code::Conflict,
                    format!(
                        "another wt is working on {}; try again in a moment",
                        repo.name
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(path: &str) -> Repo {
        Repo::at(PathBuf::from(path))
    }

    #[test]
    fn local_iso_has_a_zone_offset() {
        let s = local_iso(1_700_000_000);
        assert_eq!(s.len(), 25, "{s}");
        assert_eq!(&s[10..11], "T");
        let sign = &s[19..20];
        assert!(sign == "+" || sign == "-", "{s}");
        assert_eq!(&s[22..23], ":");
    }

    #[test]
    fn log_appends_ordered_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let st = State::new(&tmp.path().join("state"), "tester");
        st.log(
            "new",
            &[
                ("repo", "example-repo".into()),
                ("path", "/w/x".into()),
                ("branch", "feature/ACME-1".into()),
            ],
        )
        .unwrap();
        st.log(
            "main",
            &[
                ("repo", "example-repo".into()),
                ("was", "feature/ACME-1".into()),
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(st.log_path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("{\"at\":\""), "{}", lines[0]);
        let v: Value = serde_json::from_str(lines[0]).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["at", "event", "repo", "path", "branch", "actor", "v"]
        );
        assert_eq!(v["event"], "new");
        assert_eq!(v["actor"], "tester");
        assert_eq!(v["v"], 2);
    }

    #[test]
    fn promoted_marker_is_read_and_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let st = State::new(tmp.path(), "t");
        let r = repo("/home/user/src/example-repo");
        assert_eq!(st.promoted(&r), None);
        // v1 form: no repo_path
        std::fs::write(
            tmp.path().join("promoted-example-repo.json"),
            r#"{"branch": "feature/ACME-1", "worktree": "/w/x", "main": "main", "at": "2026-01-01T00:00:00"}"#,
        )
        .unwrap();
        let p = st.promoted(&r).unwrap();
        assert_eq!(p.branch, "feature/ACME-1");
        assert_eq!(p.worktree.as_deref(), Some("/w/x"));
        assert_eq!(p.main.as_deref(), Some("main"));
        // a marker for another repo of the same folder name is ignored
        std::fs::write(
            tmp.path().join("promoted-example-repo.json"),
            r#"{"branch": "b", "worktree": null, "repo_path": "/elsewhere/example-repo"}"#,
        )
        .unwrap();
        assert_eq!(st.promoted(&r), None);
        assert_eq!(
            st.marker(&r),
            Marker::Other("/elsewhere/example-repo".to_string())
        );
        // corrupt
        std::fs::write(tmp.path().join("promoted-example-repo.json"), "{").unwrap();
        assert_eq!(st.promoted(&r), None);
        assert_eq!(st.marker(&r), Marker::Corrupt);
    }

    #[test]
    fn the_marker_round_trips_with_the_repo_path() {
        let tmp = tempfile::tempdir().unwrap();
        let st = State::new(&tmp.path().join("state"), "t");
        let r = repo("/home/user/src/example-repo");
        let p = Promoted {
            branch: "feature/ACME-1".into(),
            worktree: Some("/w/x".into()),
            main: Some("main".into()),
            stash: None,
        };
        st.write_marker(&r, &p).unwrap();
        assert_eq!(st.marker(&r), Marker::Mine(p));
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(st.marker_path(&r)).unwrap()).unwrap();
        assert_eq!(v["repo_path"], "/home/user/src/example-repo");
        assert!(v["at"].as_str().unwrap().len() == 25);
        st.remove_marker(&r).unwrap();
        assert_eq!(st.marker(&r), Marker::None);
        st.remove_marker(&r).unwrap(); // gone already: fine
    }

    #[test]
    fn only_own_state_files_can_be_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let st = State::new(&tmp.path().join("state"), "t");
        std::fs::create_dir_all(st.dir.join("sub")).unwrap();
        let outside = tmp.path().join("precious.txt");
        std::fs::write(&outside, "x").unwrap();
        assert_eq!(
            st.remove_own_file(&outside).unwrap_err().code,
            Code::OutsideRoots
        );
        assert!(outside.exists());
        // a folder inside the state folder is not a file
        assert_eq!(
            st.remove_own_file(&st.dir.join("sub")).unwrap_err().code,
            Code::OutsideRoots
        );
        // deeper than the state folder and its tmp folder
        std::fs::write(st.dir.join("sub/f"), "x").unwrap();
        assert!(st.remove_own_file(&st.dir.join("sub/f")).is_err());
        let scratch = st.scratch("idx").unwrap();
        std::fs::write(&scratch, "x").unwrap();
        st.remove_own_file(&scratch).unwrap();
        assert!(!scratch.exists());
    }

    #[test]
    fn utc_compact_is_ref_safe() {
        assert_eq!(utc_compact(0), "19700101T000000Z");
        assert_eq!(utc_compact(1_700_000_000), "20231114T221320Z");
    }

    #[test]
    fn a_second_lock_on_the_same_repo_is_a_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let st = State::new(tmp.path(), "t");
        let r = repo("/home/user/src/example-repo");
        let held = st.lock_repo(&r, Duration::from_millis(10)).unwrap();
        let err = st.lock_repo(&r, Duration::from_millis(60)).unwrap_err();
        assert_eq!(err.code, Code::Conflict);
        // another repo is not affected
        st.lock_repo(&repo("/home/user/src/other"), Duration::from_millis(10))
            .unwrap();
        drop(held);
        st.lock_repo(&r, Duration::from_millis(10)).unwrap();
    }
}

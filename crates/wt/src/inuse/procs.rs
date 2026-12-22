//! The process table: command lines (`ps`), working directories and open files (`lsof`, or
//! `/proc` where there is one), ancestry and liveness.
//!
//! Every probe is started with `/` as its working directory. A child inherits the folder `wt`
//! was started in; when that is a worktree, the probe itself would show up as a process whose
//! working directory is inside it. The callers also drop `wt`'s own children from what the
//! probes report (`descends`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::exec;
use crate::inuse::{Proc, ProcPath};

const LIMIT: Duration = Duration::from_secs(20);

/// `ps -axo pid=,ppid=,tpgid=,command=` parsed; command lines lower-cased. `tpgid` is the
/// foreground process group of the process's terminal (0 or -1 without one): a process whose
/// pid it is leads its terminal (`fg`).
pub fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut number = || -> Option<i32> {
                let (n, r) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                rest = r.trim_start();
                n.parse().ok()
            };
            let (pid, ppid, tpgid) = (number()?, number()?, number()?);
            Some(Proc {
                pid,
                ppid,
                fg: pid == tpgid,
                command: rest.to_lowercase(),
            })
        })
        .collect()
}

/// What `lsof` (or `/proc`) reported: the paths, and the parent of every process it listed.
/// The parents are what lets the caller drop `wt`'s own children, which are started after the
/// `ps` table was read and so are not in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathTable {
    pub entries: Vec<ProcPath>,
    pub parents: HashMap<i32, i32>,
}

/// `lsof -F pcRn` parsed: one entry per `n` line that is an absolute path. Paths lower-cased.
pub fn parse_lsof(text: &str) -> Vec<ProcPath> {
    parse_lsof_table(text).entries
}

/// As `parse_lsof`, plus the parent process id of each process (the `R` field).
pub fn parse_lsof_table(text: &str) -> PathTable {
    let mut out = Vec::new();
    let mut parents = HashMap::new();
    let mut pid: Option<i32> = None;
    let mut comm = String::new();
    for line in text.lines() {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => {
                pid = value.parse().ok();
                comm.clear();
            }
            'R' => {
                if let (Some(pid), Ok(ppid)) = (pid, value.parse::<i32>()) {
                    parents.insert(pid, ppid);
                }
            }
            'c' => comm = value.to_string(),
            'n' => {
                if let (Some(pid), true) = (pid, value.starts_with('/')) {
                    out.push(ProcPath {
                        pid,
                        comm: comm.clone(),
                        path: value.trim_end_matches('/').to_lowercase(),
                    });
                }
            }
            _ => {}
        }
    }
    PathTable {
        entries: out,
        parents,
    }
}

/// `pid` is `root` or one of its descendants, by the given parent links (at most 40 steps).
pub fn descends(parents: &HashMap<i32, i32>, pid: i32, root: i32) -> bool {
    let mut cur = pid;
    for _ in 0..40 {
        if cur == root {
            return true;
        }
        match parents.get(&cur) {
            Some(p) if *p > 1 && *p != cur => cur = *p,
            _ => return false,
        }
    }
    false
}

/// The parent of every process in a `ps` table.
pub fn parent_links(table: &[Proc]) -> HashMap<i32, i32> {
    table.iter().map(|p| (p.pid, p.ppid)).collect()
}

/// `pid` and up to 40 of its parents, from one read of the process table.
pub fn ancestry(table: &[Proc], pid: i32) -> HashSet<i32> {
    let mut set = HashSet::new();
    let mut cur = pid;
    for _ in 0..40 {
        set.insert(cur);
        match table.iter().find(|p| p.pid == cur) {
            Some(p) if p.ppid > 1 => cur = p.ppid,
            _ => break,
        }
    }
    set
}

/// A process exists: signal 0 can be sent, or permission is denied.
pub fn alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks for existence.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    // In `/`, not in the folder `wt` was started in: see the module comment.
    let out = exec::run(Command::new(program).args(args).current_dir("/"), LIMIT);
    if let Some(e) = out.spawn_error {
        return Err(format!("{program}: {e}"));
    }
    if out.timed_out {
        return Err(format!("{program}: timed out"));
    }
    // lsof exits 1 when it could not look into some process; its output is still good.
    if out.stdout.is_empty() {
        return Err(format!("{program}: no output"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn ps_table() -> Result<Vec<Proc>, String> {
    run("ps", &["-axo", "pid=,ppid=,tpgid=,command="]).map(|t| parse_ps(&t))
}

/// The `/proc` of this machine, when it has one with per-process folders (Linux).
fn proc_root() -> Option<&'static Path> {
    let root = Path::new("/proc");
    root.join("self/cwd")
        .symlink_metadata()
        .is_ok()
        .then_some(root)
}

/// What a `/proc/<pid>/...` link points at, as an entry path. A folder that was deleted reads
/// as `<path> (deleted)`; the mark is taken off, so a process that still sits in a removed
/// folder is seen at the folder's old place.
fn link_path(link: &Path) -> Option<String> {
    let target = std::fs::read_link(link).ok()?;
    let text = target.to_string_lossy();
    let text = text.strip_suffix(" (deleted)").unwrap_or(&text);
    text.starts_with('/')
        .then(|| text.trim_end_matches('/').to_lowercase())
}

/// The working directory (and, with `files`, every open file) of every process, read from a
/// `/proc` tree: `<pid>/cwd`, `<pid>/fd/*`, the name from `<pid>/comm` and the parent from
/// `<pid>/stat`. A process whose links cannot be read (another user's) is left out, which is
/// also what `lsof` does. Errors only when the tree itself cannot be listed.
pub fn read_proc_tree(root: &Path, files: bool) -> Result<PathTable, String> {
    let rd = std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut table = PathTable::default();
    for entry in rd.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        // `pid (comm) state ppid ...`; the name may hold spaces and brackets, so the fields
        // are counted from the last `)`.
        if let Some(ppid) = std::fs::read_to_string(dir.join("stat"))
            .ok()
            .and_then(|s| {
                s.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<i32>().ok())
            })
        {
            table.parents.insert(pid, ppid);
        }
        let comm = std::fs::read_to_string(dir.join("comm"))
            .map(|c| c.trim().to_string())
            .unwrap_or_default();
        if let Some(path) = link_path(&dir.join("cwd")) {
            table.entries.push(ProcPath {
                pid,
                comm: comm.clone(),
                path,
            });
        }
        if files {
            let Ok(fds) = std::fs::read_dir(dir.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Some(path) = link_path(&fd.path()) {
                    table.entries.push(ProcPath {
                        pid,
                        comm: comm.clone(),
                        path,
                    });
                }
            }
        }
    }
    Ok(table)
}

/// The working directory of every process: from `/proc` where there is one, else from `lsof`.
pub fn cwd_table() -> Result<PathTable, String> {
    if let Some(root) = proc_root() {
        return read_proc_tree(root, false);
    }
    run("lsof", &["-n", "-P", "-a", "-d", "cwd", "-F", "pcRn"]).map(|t| parse_lsof_table(&t))
}

/// Every open file of every process. `-n -P` skip host and port name lookups, which otherwise
/// make this call take seconds.
pub fn files_table() -> Result<PathTable, String> {
    if let Some(root) = proc_root() {
        return read_proc_tree(root, true);
    }
    run("lsof", &["-n", "-P", "-F", "pcRn"]).map(|t| parse_lsof_table(&t))
}

/// `proc` when the working directories come from `/proc`, else `lsof`.
pub fn path_source() -> &'static str {
    if proc_root().is_some() {
        "/proc"
    } else {
        "lsof"
    }
}

/// Epoch seconds of `ps -o lstart=` text in UTC, such as `Sat Dec 19 14:18:26 2026` (the day
/// may be padded with a space).
pub fn parse_lstart(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, mon, day, time, year] = parts.as_slice() else {
        return None;
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS.iter().position(|x| x == mon)? + 1;
    let d: u32 = day.parse().ok()?;
    let y: i32 = year.parse().ok()?;
    let iso = format!("{y:04}-{m:02}-{d:02}T{time}Z");
    crate::inuse::sessions::parse_time(&iso)
}

/// When process `pid` started, in epoch seconds, from `ps` in UTC. None when it can't be read.
pub fn start_epoch(pid: i32) -> Option<i64> {
    if pid <= 0 {
        return None;
    }
    let out = exec::run(
        Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .current_dir("/"),
        LIMIT,
    );
    if !out.ok() {
        return None;
    }
    parse_lstart(String::from_utf8_lossy(&out.stdout).trim())
}

/// File names of every running executable.
pub fn comm_names() -> Result<HashSet<String>, String> {
    let text = run("ps", &["-axo", "comm="])?;
    Ok(text
        .lines()
        .filter_map(|l| l.trim().rsplit('/').next().map(str::to_string))
        .filter(|n| !n.is_empty())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_lines() {
        let t = parse_ps("    1     0     0 /sbin/launchd\n  420   1  -1 /usr/bin/Some App --flag /Path/X\n 9 3 9 -zsh\nbad line\n");
        assert_eq!(t.len(), 3);
        assert_eq!(
            t[1],
            Proc {
                pid: 420,
                ppid: 1,
                fg: false,
                command: "/usr/bin/some app --flag /path/x".into()
            }
        );
        assert_eq!(t[2].command, "-zsh");
        assert!(t[2].fg, "9 leads its terminal");
        assert!(!t[0].fg);
    }

    #[test]
    fn lsof_records() {
        let t = parse_lsof("p153\ncXProtect\nfcwd\nn/\np200\ncnode\nfcwd\nn/Home/User/Work\nf12\nn/Home/User/Work/a.log\nnpipe\n");
        assert_eq!(t.len(), 3);
        assert_eq!(
            t[0],
            ProcPath {
                pid: 153,
                comm: "XProtect".into(),
                path: "".into()
            }
        );
        assert_eq!(
            t[1],
            ProcPath {
                pid: 200,
                comm: "node".into(),
                path: "/home/user/work".into()
            }
        );
        assert_eq!(t[2].path, "/home/user/work/a.log");
    }

    #[test]
    fn lsof_parents_and_descendants() {
        let t = parse_lsof_table(
            "p200\nR150\ncwt\nfcwd\nn/w/app/x\np201\nR200\nclsof\nfcwd\nn/w/app/x\np202\nR201\nclsof\nfcwd\nn/\np300\nR1\nczsh\nfcwd\nn/w/app/x\n",
        );
        assert_eq!(t.entries.len(), 4);
        assert_eq!(t.parents[&201], 200);
        // 201 is a child of 200 and 202 a grandchild; 300 is somebody else; 150 is the parent.
        assert!(descends(&t.parents, 200, 200));
        assert!(descends(&t.parents, 201, 200));
        assert!(descends(&t.parents, 202, 200));
        assert!(!descends(&t.parents, 300, 200));
        assert!(!descends(&t.parents, 150, 200));
        assert!(!descends(&t.parents, 999, 200));
        // a loop in the links ends
        let looped = HashMap::from([(5, 6), (6, 5)]);
        assert!(!descends(&looped, 5, 9));
    }

    #[test]
    fn the_probes_do_not_run_in_the_callers_folder() {
        // Whatever folder the test runs in, the probe's own working directory is `/`, so it
        // can never be reported inside a worktree.
        let own = std::process::id() as i32;
        let t = cwd_table().unwrap();
        let children: Vec<&ProcPath> = t
            .entries
            .iter()
            .filter(|e| e.pid != own && descends(&t.parents, e.pid, own))
            .collect();
        for c in children {
            // Other tests of this binary start helpers in temporary folders at the same time;
            // only the probe itself is checked.
            if c.comm == "lsof" {
                assert_eq!(c.path, "", "the probe ran in {:?}", c.path);
            }
        }
    }

    #[test]
    fn a_proc_tree_is_read_without_lsof() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mk = |pid: &str, comm: &str, stat: &str, cwd: Option<&str>| {
            let d = root.join(pid);
            std::fs::create_dir_all(d.join("fd")).unwrap();
            std::fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(d.join("stat"), stat).unwrap();
            if let Some(c) = cwd {
                std::os::unix::fs::symlink(c, d.join("cwd")).unwrap();
            }
        };
        mk(
            "10",
            "node",
            "10 (node) S 1 10 10 0",
            Some("/Home/User/Work"),
        );
        // a name with a space and a bracket; a folder that was deleted
        mk(
            "11",
            "my (odd) app",
            "11 (my (odd) app) R 10 11 11 0",
            Some("/home/user/gone (deleted)"),
        );
        // another user's process: no readable links
        mk("12", "root-thing", "12 (root-thing) S 1 12 12 0", None);
        std::os::unix::fs::symlink("/home/user/work/a.log", root.join("10/fd/3")).unwrap();
        std::os::unix::fs::symlink("pipe:[77]", root.join("10/fd/4")).unwrap();
        std::fs::create_dir_all(root.join("self")).unwrap();
        std::fs::write(root.join("uptime"), "1 1\n").unwrap();

        let mut t = read_proc_tree(root, false).unwrap();
        t.entries.sort_by_key(|e| e.pid);
        assert_eq!(
            t.entries,
            vec![
                ProcPath {
                    pid: 10,
                    comm: "node".into(),
                    path: "/home/user/work".into()
                },
                ProcPath {
                    pid: 11,
                    comm: "my (odd) app".into(),
                    path: "/home/user/gone".into()
                },
            ]
        );
        assert_eq!(t.parents, HashMap::from([(10, 1), (11, 10), (12, 1)]));
        let with_files = read_proc_tree(root, true).unwrap();
        assert!(with_files
            .entries
            .iter()
            .any(|e| e.pid == 10 && e.path == "/home/user/work/a.log"));
        assert!(!with_files.entries.iter().any(|e| e.path.contains("pipe")));
        assert!(read_proc_tree(&root.join("nope"), false).is_err());
    }

    #[test]
    fn ancestry_walks_up_and_stops() {
        let table = vec![
            Proc {
                pid: 50,
                ppid: 40,
                fg: false,
                command: String::new(),
            },
            Proc {
                pid: 40,
                ppid: 30,
                fg: false,
                command: String::new(),
            },
            Proc {
                pid: 30,
                ppid: 1,
                fg: false,
                command: String::new(),
            },
            Proc {
                pid: 60,
                ppid: 1,
                fg: false,
                command: String::new(),
            },
        ];
        let a = ancestry(&table, 50);
        assert_eq!(a, HashSet::from([50, 40, 30]));
        assert_eq!(ancestry(&table, 999), HashSet::from([999]));
    }

    #[test]
    fn lstart_text() {
        assert_eq!(parse_lstart("Thu Jan  1 00:01:00 1970"), Some(60));
        assert_eq!(
            parse_lstart("Sun Sep  9 01:46:40 2001"),
            Some(1_000_000_000)
        );
        assert_eq!(parse_lstart("nonsense"), None);
        let own = std::process::id() as i32;
        let started = start_epoch(own).unwrap();
        let now = crate::state::epoch(std::time::SystemTime::now());
        assert!(started <= now && now - started < 3600, "{started} {now}");
    }

    #[test]
    fn liveness() {
        assert!(alive(std::process::id() as i32));
        assert!(!alive(0));
        assert!(!alive(-5));
        // A child that has exited and been reaped is gone.
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        child.wait().unwrap();
        assert!(!alive(pid));
    }

    #[test]
    fn the_real_process_table_contains_this_process() {
        let table = ps_table().unwrap();
        let own = std::process::id() as i32;
        assert!(table.iter().any(|p| p.pid == own));
        assert!(ancestry(&table, own).len() >= 2);
    }
}

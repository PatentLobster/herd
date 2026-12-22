//! A stable port per worktree, for dev servers. It comes from the repo's folder name and the
//! worktree's folder name, so it is the same across runs and machines.
//!
//! Two worktrees can hash to the same port. So `wt` records each port it hands out in
//! `<state>/ports.json`, keyed by the worktree's path, and a worktree it has not recorded yet
//! whose port is already recorded for another worktree that still exists gets the next free one
//! (wrapping round within the range). Once recorded, a worktree's port never moves. Worktrees
//! recorded together (the first `wt ls`, or `wt port` in a repo whose worktrees `git` made) are
//! taken in name order, so the one whose `<repo>/<folder>` sorts first keeps the hashed port.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The variable dev servers should read the port from.
pub const ENV: &str = "WT_PORT";
/// The lowest port handed out.
pub const FIRST: u16 = 20000;
/// How many ports there are: `FIRST` to `FIRST + COUNT - 1`.
pub const COUNT: u16 = 10000;

/// FNV-1a, 64 bits.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The port for `<repo>/<folder>`.
pub fn for_key(key: &str) -> u16 {
    FIRST + (fnv1a64(key.as_bytes()) % u64::from(COUNT)) as u16
}

/// `<repo>/<folder name of the worktree>`: `<repo>/<slug>` for a worktree in the usual place.
pub fn key(repo: &str, worktree: &Path) -> String {
    let folder = worktree
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{repo}/{folder}")
}

/// The port of the worktree at `worktree` of the repo named `repo`.
pub fn of(repo: &str, worktree: &Path) -> u16 {
    for_key(&key(repo, worktree))
}

/// The record of handed-out ports, in the state folder.
pub const FILE: &str = "ports.json";

/// A port as `wt` hands it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    pub port: u16,
    /// The port the names hash to; `port` differs when another worktree had it first.
    pub hashed: u16,
    /// Set when this call moved the worktree off its hashed port: who holds that one.
    pub moved_now: Option<PathBuf>,
}

/// One worktree to give a port: its repo's name and its path.
pub type Wanted = (String, PathBuf);

/// The next port in the range after `p`, wrapping round.
fn after(p: u16) -> u16 {
    if p >= FIRST + COUNT - 1 {
        FIRST
    } else {
        p + 1
    }
}

/// The recorded ports: path to port.
fn read_record(file: &Path) -> BTreeMap<String, u16> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return BTreeMap::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    v.get("ports")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(path, e)| {
                    let p = e.get("port").and_then(Value::as_u64)?;
                    let p = u16::try_from(p).ok()?;
                    (FIRST..FIRST + COUNT)
                        .contains(&p)
                        .then(|| (path.clone(), p))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Ports for `wanted`, as pure work on `record` (path to port). Recorded worktrees keep their
/// port; the others are taken in `<repo>/<folder>` order, each getting its hashed port or the
/// next one no other recorded worktree has. Returns one [`Given`] per `wanted`, in its order.
pub fn assign(record: &mut BTreeMap<String, u16>, wanted: &[Wanted]) -> Vec<Given> {
    let keyed: Vec<(String, String)> = wanted
        .iter()
        .map(|(repo, path)| (key(repo, path), path.to_string_lossy().into_owned()))
        .collect();
    let mut order: Vec<usize> = (0..wanted.len()).collect();
    order.sort_by(|&a, &b| keyed[a].cmp(&keyed[b]));
    let mut out: Vec<Option<Given>> = vec![None; wanted.len()];
    for i in order {
        let (k, path) = &keyed[i];
        let hashed = for_key(k);
        if let Some(&port) = record.get(path) {
            out[i] = Some(Given {
                port,
                hashed,
                moved_now: None,
            });
            continue;
        }
        let holder = |p: u16, record: &BTreeMap<String, u16>| {
            record
                .iter()
                .find(|(q, &rp)| rp == p && q.as_str() != path)
                .map(|(q, _)| PathBuf::from(q))
        };
        let mut port = hashed;
        let mut tries = 0;
        while holder(port, record).is_some() && tries < COUNT {
            port = after(port);
            tries += 1;
        }
        let moved_now = (port != hashed).then(|| holder(hashed, record)).flatten();
        record.insert(path.clone(), port);
        out[i] = Some(Given {
            port,
            hashed,
            moved_now,
        });
    }
    out.into_iter()
        .map(|g| g.expect("every one given"))
        .collect()
}

/// Hold `<state>/locks/ports.lock` while the record is read and written.
fn lock(state: &Path) -> std::io::Result<std::fs::File> {
    let dir = state.join("locks");
    std::fs::create_dir_all(&dir)?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("ports.lock"))?;
    let started = Instant::now();
    loop {
        // SAFETY: flock on a file descriptor this function owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        if started.elapsed() >= Duration::from_secs(5) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "another wt holds the ports lock",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ports for `wanted`, recorded in `<state>/ports.json`. Paths are made canonical first; an
/// entry whose worktree folder is gone is dropped, which frees its port. `Err` says why the
/// record could not be used: the caller then falls back to the hashed ports.
pub fn give(state: &Path, wanted: &[Wanted]) -> Result<Vec<Given>, String> {
    let wanted: Vec<Wanted> = wanted
        .iter()
        .map(|(r, p)| (r.clone(), crate::paths::canon(p)))
        .collect();
    let file = state.join(FILE);
    let _lock = lock(state).map_err(|e| format!("cannot lock the port record: {e}"))?;
    let before = read_record(&file);
    let mut record: BTreeMap<String, u16> = before
        .iter()
        .filter(|(p, _)| Path::new(p).is_dir())
        .map(|(p, n)| (p.clone(), *n))
        .collect();
    let given = assign(&mut record, &wanted);
    if record != before {
        let ports: serde_json::Map<String, Value> = record
            .iter()
            .map(|(p, n)| (p.clone(), json!({ "port": n })))
            .collect();
        let mut text =
            serde_json::to_string_pretty(&json!({ "ports": ports })).map_err(|e| e.to_string())?;
        text.push('\n');
        let tmp = state.join(format!(".{FILE}.{}.tmp", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &file)
        };
        if let Err(e) = write() {
            let _ = crate::state::State::new(state, "").remove_own_file(&tmp);
            return Err(format!("cannot write {}: {e}", file.display()));
        }
    }
    Ok(given)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_known_answers() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn the_port_is_fixed_for_a_worktree_and_stays_in_range() {
        assert_eq!(
            for_key("app/feature-ACME-123"),
            for_key("app/feature-ACME-123")
        );
        assert_eq!(
            of("app", Path::new("/w/app/feature-ACME-123")),
            for_key("app/feature-ACME-123")
        );
        // The folder name counts, not where the worktrees root is.
        assert_eq!(
            of("app", Path::new("/w/app/x")),
            of("app", Path::new("/elsewhere/app/x"))
        );
        assert_ne!(for_key("app/x"), for_key("app/y"));
        assert_ne!(for_key("app/x"), for_key("other/x"));
        for i in 0..2000 {
            let p = for_key(&format!("repo/branch-{i}"));
            assert!((FIRST..FIRST + COUNT).contains(&p), "{p}");
        }
    }

    #[test]
    fn a_taken_port_moves_the_newcomer_to_the_next_free_one_and_the_record_keeps_it() {
        // Two names on one port, found by trying.
        let mut seen = BTreeMap::new();
        let (a, b) = (0..)
            .find_map(|i| {
                let n = format!("c{i}");
                seen.insert(for_key(&format!("app/{n}")), n.clone())
                    .map(|first| (first, n))
            })
            .unwrap();
        let h = for_key(&format!("app/{a}"));
        let (pa, pb) = (
            PathBuf::from(format!("/w/app/{a}")),
            PathBuf::from(format!("/w/app/{b}")),
        );
        let want = |p: &PathBuf| ("app".to_string(), p.clone());
        // Asked together, in either order: name order decides.
        for wanted in [vec![want(&pa), want(&pb)], vec![want(&pb), want(&pa)]] {
            let mut record = BTreeMap::new();
            let g = assign(&mut record, &wanted);
            let of = |p: &PathBuf| g[wanted.iter().position(|w| &w.1 == p).unwrap()].clone();
            assert_eq!(
                of(&pa),
                Given {
                    port: h,
                    hashed: h,
                    moved_now: None
                }
            );
            assert_eq!(
                of(&pb),
                Given {
                    port: after(h),
                    hashed: h,
                    moved_now: Some(pa.clone())
                }
            );
        }
        // Recorded first, the later name keeps the hashed port; the earlier one moves.
        let mut record = BTreeMap::new();
        assign(&mut record, &[want(&pb)]);
        let g = assign(&mut record, &[want(&pa), want(&pb)]);
        assert_eq!((g[0].port, g[1].port), (after(h), h));
        // Asked again, nothing moves and nothing is said.
        let g = assign(&mut record, &[want(&pa)]);
        assert_eq!(
            g[0],
            Given {
                port: after(h),
                hashed: h,
                moved_now: None
            }
        );
        // The next free one skips every taken port and wraps round.
        assert_eq!(after(FIRST + COUNT - 1), FIRST);
        let mut record: BTreeMap<String, u16> =
            [("/x".to_string(), h), ("/y".to_string(), after(h))].into();
        let g = assign(&mut record, &[want(&pa)]);
        assert_eq!(g[0].port, after(after(h)));
    }

    #[test]
    fn known_ports() {
        // Pinned, so a change to the formula shows up here: every worktree's port would move.
        assert_eq!(for_key("app/feature-ACME-123"), 27659);
        assert_eq!(for_key("example-repo/main-fix"), 27730);
        assert_eq!(for_key("app/x"), 24963);
    }
}
